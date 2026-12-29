//! Pure oracle and unit tests for P11 round table rules (`logic/messages/round_table.rs` + `table.rs` + `labels.rs`).

#[cfg(unix)]
use std::collections::{HashMap, HashSet};

#[cfg(unix)]
use asb_board::logic::activity_css::activity_window_style;
#[cfg(unix)]
use asb_board::logic::colors::ThemeColors;
#[cfg(unix)]
use asb_board::logic::messages::labels::{Emphasis, LabelTable, LabelText, PinTexts, SeatLabel, place_labels};
#[cfg(unix)]
use asb_board::logic::messages::round_table::{
    ArrivalRing, ChordTone, Flight, KeyItemKind, KeyPlan, MachineLabelItem, ProxyKey, TableHover, TableStep, TextRole,
    chord_accessible_name, chord_focus_label, chord_proxy_bounds, chord_tone, chord_tooltip, chosen_seats,
    compute_frame, enqueue_flights, highlight_state, hit_test, hover_dims, layout_geometry_with_overflow, layout_key,
    lit_items, machine_labels, mixed_chord_stroke_points, open_lit, pin_tooltip, plate_crossings, reader_layout,
    ring_pins, seat_accessible_label, seat_base_accessible_label, seat_chords, seat_label_texts, seat_tip, seat_title,
    seated_chord_keys, step_focus, thread_counts, thread_hover, tick_flights_and_rings,
};
#[cfg(unix)]
use asb_board::logic::messages::table::{Chord, Rect, TableGeometry, table_chords};
#[cfg(unix)]
use asb_board::logic::messages::threads::Thread;
#[cfg(unix)]
use asb_board::logic::messages::{
    MESSAGE_SEATS, Message, MessagesReply, PairKey, SeatCounts, Status, message_app, messages_view,
};
#[cfg(unix)]
use asb_board::logic::py;
#[cfg(unix)]
use serde_json::{Value, json};

#[cfg(unix)]
fn in_zone(zone: &str, test: &str, check: impl FnOnce()) {
    const MARKER: &str = "ASB_ACTIVITY_WINDOW_ORACLE";
    if std::env::var(MARKER).ok().as_deref() == Some(zone) {
        check();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("activity_window::{test}"), "--exact", "--nocapture", "--test-threads=1"])
        .env("TZ", zone)
        .env(MARKER, zone)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout) + String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success() && text.contains("1 passed"), "{zone}\n{text}");
}

#[cfg(unix)]
fn fbits(value: f64) -> String {
    format!("{:016x}", value.to_bits())
}

#[cfg(unix)]
fn from_bits(value: &Value) -> f64 {
    f64::from_bits(u64::from_str_radix(value.as_str().unwrap(), 16).unwrap())
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct Metrics {
    base_char_width: i32,
    wide_char_width: i32,
    space_width: i32,
    semibold_bonus: i32,
    base_height: i32,
    ink_left: i32,
    ink_top: i32,
    ink_right_trim: i32,
    ink_bottom_trim: i32,
}

#[cfg(unix)]
impl Metrics {
    fn from_json(value: &Value) -> Self {
        Self {
            base_char_width: value["baseCharWidth"].as_i64().unwrap() as i32,
            wide_char_width: value["wideCharWidth"].as_i64().unwrap() as i32,
            space_width: value["spaceWidth"].as_i64().unwrap() as i32,
            semibold_bonus: value["semiboldBonus"].as_i64().unwrap() as i32,
            base_height: value["baseHeight"].as_i64().unwrap() as i32,
            ink_left: value["inkLeft"].as_i64().unwrap() as i32,
            ink_top: value["inkTop"].as_i64().unwrap() as i32,
            ink_right_trim: value["inkRightTrim"].as_i64().unwrap() as i32,
            ink_bottom_trim: value["inkBottomTrim"].as_i64().unwrap() as i32,
        }
    }

    fn measure(&self, text: &str, size_px: f64, semibold: bool) -> LabelText {
        let scale = if size_px > 0.0 { size_px / 11.0 } else { 1.0 };
        let line_h = ((f64::from(self.base_height) * scale).ceil() as i32).max(1);
        let bonus = if semibold { self.semibold_bonus } else { 0 };
        let char_w = |ch: char| -> i32 {
            if ch == ' ' || ch == '\u{00a0}' {
                (py::round_half_even(f64::from(self.space_width) * scale) as i32).max(1)
            } else if u32::from(ch) > 0x2000 {
                (py::round_half_even(f64::from(self.wide_char_width + bonus) * scale) as i32).max(1)
            } else {
                (py::round_half_even(f64::from(self.base_char_width + bonus) * scale) as i32).max(1)
            }
        };
        let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.split('\n').collect() };
        let w = lines.iter().map(|line| line.chars().map(char_w).sum::<i32>()).max().unwrap_or(0);
        let h = line_h * lines.len().max(1) as i32;
        let ink_w = (w - self.ink_right_trim).max(0);
        let ink_h = (h - self.ink_bottom_trim).max(1);
        LabelText {
            width: f64::from(w),
            height: f64::from(h),
            ink: Rect {
                left: f64::from(self.ink_left),
                top: f64::from(self.ink_top),
                right: f64::from(self.ink_left + ink_w),
                bottom: f64::from(self.ink_top + ink_h),
            },
        }
    }
}

#[cfg(unix)]
fn parse_thread(value: &Value) -> Option<Thread> {
    let arr = value.as_array()?;
    match arr[0].as_str().unwrap() {
        "all" => Some(Thread::All),
        "status" => Some(Thread::Status(Status::of(arr[1].as_str().unwrap()))),
        "time" => Some(Thread::Time(from_bits(&arr[1]), from_bits(&arr[2]))),
        "pair" => Some(Thread::Pair((arr[1][0].as_str().unwrap().into(), arr[1][1].as_str().unwrap().into()))),
        "session" => Some(Thread::Session(arr[1].as_str().unwrap().into())),
        other => panic!("unexpected thread {other}"),
    }
}

#[cfg(unix)]
fn encode_thread(thread: Option<&Thread>) -> Value {
    match thread {
        None => Value::Null,
        Some(Thread::All) => json!(["all"]),
        Some(Thread::Status(s)) => json!(["status", s.id()]),
        Some(Thread::Time(a, b)) => json!(["time", fbits(*a), fbits(*b)]),
        Some(Thread::Pair((a, b))) => json!(["pair", [a, b]]),
        Some(Thread::Session(s)) => json!(["session", s]),
    }
}

#[cfg(unix)]
fn parse_hover(value: &Value) -> TableHover {
    let pair = |v: &Value| v.as_array().map(|a| (a[0].as_str().unwrap().into(), a[1].as_str().unwrap().into()));
    TableHover {
        seat: value["seat"].as_str().map(str::to_owned),
        chord: pair(&value["chord"]),
        focus: value["focus"].as_str().map(str::to_owned),
        chord_focus: pair(&value["chord_focus"]),
        row: pair(&value["row"]),
    }
}

#[cfg(unix)]
fn parse_flights(value: &Value) -> Vec<Flight> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|f| Flight {
            key: (f[0][0].as_str().unwrap().into(), f[0][1].as_str().unwrap().into()),
            from: f[1].as_str().unwrap().into(),
            to: f[2].as_str().unwrap().into(),
            end: from_bits(&f[3]),
            start_us: f[4].as_i64().unwrap(),
            ringed: f[5].as_bool().unwrap(),
        })
        .collect()
}

#[cfg(unix)]
fn parse_step(name: &str) -> TableStep {
    match name {
        "next" => TableStep::Next,
        "previous" => TableStep::Previous,
        "first" => TableStep::First,
        "last" => TableStep::Last,
        "down" => TableStep::Down,
        "up" => TableStep::Up,
        other => panic!("unexpected step {other}"),
    }
}

#[cfg(unix)]
fn tone_name(tone: ChordTone) -> &'static str {
    match tone {
        ChordTone::Rest => "rest",
        ChordTone::Lit => "lit",
        ChordTone::Dim => "dim",
        ChordTone::Hover => "hover",
        ChordTone::Top => "top",
    }
}

#[cfg(unix)]
fn key_kind_name(kind: KeyItemKind) -> &'static str {
    match kind {
        KeyItemKind::Scale => "scale",
        KeyItemKind::Chords => "chords",
        KeyItemKind::Bad => "bad",
        KeyItemKind::Mixed => "mixed",
        KeyItemKind::Offline => "offline",
    }
}

#[test]
#[cfg(unix)]
fn oracle_round_table() {
    in_zone("America/New_York", "oracle_round_table", || {
        let file = std::env::var("ASB_BOARD_ACTIVITY_WINDOW").unwrap_or_else(|_| {
            concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-activity-window.json").into()
        });
        let data: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
        let metrics = Metrics::from_json(&data["metrics"]);
        let views = data["views"].as_array().unwrap();
        assert!(!views.is_empty());

        for (case_idx, case) in views.iter().enumerate() {
            let tag = format!("view/{case_idx}");
            let reply = MessagesReply::read(case["reply"].as_object().unwrap()).unwrap();
            let selected: Vec<String> =
                case["selected"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().into()).collect();
            let view = messages_view(&reply, &selected, MESSAGE_SEATS);

            let width = case["width"].as_f64().unwrap();
            let height = case["height"].as_f64().unwrap();
            let narrow = case["narrow"].as_bool().unwrap();
            let scale = from_bits(&case["scale"]);
            let reader_visible = case["readerVisible"].as_bool().unwrap();
            let reader_height = case["readerHeight"].as_f64().unwrap();
            let thread = parse_thread(&case["thread"]);
            let hover = parse_hover(&case["hover"]);
            let flights = parse_flights(&case["flights"]);
            let now_us = case["nowUs"].as_i64().unwrap();

            let seated = &view.seated;
            let chord_keys = seated_chord_keys(&view, seated);
            let machine_offline: HashMap<String, bool> =
                view.machines.iter().map(|m| (m.id.clone(), m.is_offline())).collect();

            let mut measure_mach = |text: &str, size_px: f64, semibold: bool| -> (f64, f64) {
                let m = metrics.measure(text, size_px, semibold);
                (m.width, m.height)
            };
            let geometry = layout_geometry_with_overflow(
                width,
                height,
                narrow,
                0.0,
                seated,
                &view.seats,
                &view.machines,
                scale,
                &mut measure_mach,
            );
            let chords = table_chords(&geometry, &view.seats, &view.pairs, scale);
            let mach_items =
                machine_labels(&geometry, &view.machines, &geometry.machines, scale, true, &mut measure_mach);

            // Check geometry
            let want_init = &case["init"];
            let got_geom = json!({
                "W": fbits(geometry.width),
                "H": fbits(geometry.height),
                "KH": fbits(geometry.key_height),
                "S": fbits(geometry.size),
                "cx": fbits(geometry.cx),
                "cy": fbits(geometry.cy),
                "Ro": fbits(geometry.outer),
                "Ri": fbits(geometry.inner),
                "Rp": fbits(geometry.seat_radius),
                "Rc": fbits(geometry.disc_radius),
                "ids": geometry.ids,
                "mach": geometry.machines.iter().map(|(m, a)| json!([m, fbits(a.start), fbits(a.end), fbits(a.middle)])).collect::<Vec<_>>(),
                "seat": geometry.ids.iter().zip(&geometry.angles).map(|(s, a)| json!([s, fbits(*a)])).collect::<Vec<_>>(),
                "slot": fbits(geometry.slot),
            });
            assert_eq!(got_geom, want_init["geometry"], "{tag} geometry");

            // Check chords
            let got_chords: Vec<Value> = chords
                .iter()
                .zip(&chord_keys)
                .map(|(c, key)| {
                    let b = chord_proxy_bounds(c);
                    let stroke = if c.fails.is_empty() {
                        Value::Null
                    } else {
                        match mixed_chord_stroke_points(c, c.width, scale) {
                            Some(pts) => json!(pts.into_iter().map(|p| [fbits(p.0), fbits(p.1)]).collect::<Vec<_>>()),
                            None => Value::Null,
                        }
                    };
                    json!({
                        "key": [key.0, key.1],
                        "points": c.points.map(|p| [fbits(p.0), fbits(p.1)]),
                        "bad": c.bad,
                        "width": fbits(c.width),
                        "fails": c.fails.iter().map(|pts| pts.iter().map(|p| [fbits(p.0), fbits(p.1)]).collect::<Vec<_>>()).collect::<Vec<_>>(),
                        "trim": [fbits(c.trim.0), fbits(c.trim.1)],
                        "endWidth": fbits(c.end_width),
                        "ends": c.ends,
                        "bounds": [b.0, b.1, b.2, b.3],
                        "mixedStroke": stroke,
                    })
                })
                .collect();
            assert_eq!(Value::Array(got_chords), want_init["chords"], "{tag} chords");

            // Check machineItems
            let got_mach_items: Vec<Value> = mach_items
                .iter()
                .map(|(mid, entries)| {
                    json!([
                        mid,
                        entries
                            .iter()
                            .map(|it| json!([
                                it.text,
                                fbits(it.x),
                                fbits(it.y),
                                fbits(it.w),
                                fbits(it.h),
                                if it.role == TextRole::Text { "text" } else { "dim" }
                            ]))
                            .collect::<Vec<_>>()
                    ])
                })
                .collect();
            assert_eq!(Value::Array(got_mach_items), want_init["machineItems"], "{tag} machineItems");

            // Pin texts and PinTexts structs for place_labels
            let mut pin_texts: Vec<PinTexts> = Vec::with_capacity(seated.len());
            let mut pin_tips: Vec<(String, String)> = Vec::with_capacity(seated.len());
            let mut got_pin_texts = serde_json::Map::new();
            for seat_id in seated {
                let seat = &view.seats[seat_id];
                let title = seat_title(&view, seat_id);
                let st = seat_label_texts(title);
                got_pin_texts.insert(seat_id.clone(), json!({ "names": st.names, "whole": st.whole, "late": st.late }));
                let texts: Vec<LabelText> =
                    st.names.iter().map(|name| metrics.measure(name, 12.0 * scale, false)).collect();
                pin_texts.push(PinTexts { texts, whole: st.whole, late: st.late });
                pin_tips.push((title.into(), seat_tip(title, &seat.labels)));
            }
            assert_eq!(Value::Object(got_pin_texts), want_init["pinTexts"], "{tag} pinTexts");

            // Run layout_key + place_labels
            let messages_arr: Vec<(usize, f64)> = seated
                .iter()
                .map(|sid| {
                    let c = view.counts.get(sid).copied().unwrap_or_default();
                    (c.sent + c.received, view.activity.get(sid).copied().unwrap_or(0.0))
                })
                .collect();

            type MachineItems = Vec<(String, [MachineLabelItem; 2])>;
            let place_in = |(geometry, chords, mach_items): (&TableGeometry, &[Chord], &MachineItems),
                            hover: &TableHover,
                            thread: Option<&Thread>,
                            previous: &[Option<(usize, usize)>]|
             -> (asb_board::logic::messages::labels::LabelPlaces, Option<KeyPlan>) {
                let lit_counts = thread_counts(thread, &view, &reply.messages, &chord_keys);
                let mut measure_key = |text: &str, size_px: f64| -> (f64, f64) {
                    let m = metrics.measure(text, size_px, false);
                    (m.width, m.height)
                };
                let mut key_plan = layout_key(
                    geometry,
                    &view,
                    chords,
                    &chord_keys,
                    thread,
                    lit_counts.as_ref(),
                    &machine_offline,
                    mach_items,
                    scale,
                    &mut measure_key,
                )
                .unwrap();

                let mut obstacles: Vec<Rect> = Vec::new();
                for (_, entries) in mach_items {
                    for it in entries {
                        obstacles.push(Rect {
                            left: it.x - 1.0,
                            top: it.y,
                            right: it.x + it.w + 1.0,
                            bottom: it.y + it.h,
                        });
                    }
                }
                if let Some(kp) = &key_plan
                    && kp.shown
                {
                    obstacles.push(kp.bounds);
                }

                let open = open_lit(thread, &chord_keys, lit_counts.as_ref());
                let seat_index = |id: &str| seated.iter().position(|s| s == id);
                let chord_index = |key: &PairKey| chord_keys.iter().position(|k| k == key);
                let chosen_ids = chosen_seats(hover, thread, seated);
                let emphasis = Emphasis {
                    chosen: chosen_ids.iter().filter_map(|id| seat_index(id)).collect(),
                    open_chords: open.0.iter().filter_map(chord_index).collect(),
                    open_seats: open.1.iter().filter_map(|id| seat_index(id)).collect(),
                    focus: hover.focus.as_deref().and_then(seat_index),
                    chord_focus: hover.chord_focus.as_ref().and_then(chord_index),
                };
                let table = LabelTable {
                    geometry,
                    scale,
                    pins: &pin_texts,
                    chords,
                    obstacles: &obstacles,
                    messages: &messages_arr,
                };
                let placed = place_labels(&table, &emphasis, previous);
                if let Some(kp) = &mut key_plan
                    && kp.shown
                    && placed.covers(&kp.bounds)
                {
                    kp.shown = false;
                    kp.description = None;
                }
                (placed, key_plan)
            };

            let run_place = |hover: &TableHover, thread: Option<&Thread>, previous: &[Option<(usize, usize)>]| {
                place_in((&geometry, &chords, &mach_items), hover, thread, previous)
            };

            let (placed_init, key_plan) = run_place(&hover, thread.as_ref(), &[]);
            let labels = &placed_init.labels;

            // Check labels
            let encode_labels = |labels: &[Option<SeatLabel>], thread: Option<&Thread>| -> Value {
                let mut map = serde_json::Map::new();
                for (i, sid) in seated.iter().enumerate() {
                    let (title, tip) = &pin_tips[i];
                    let (shown, area, text, place, ring) = match labels[i] {
                        Some(l) => (true, l.area, l.text, l.place, l.ring),
                        None => (false, Rect::default(), 0, 0, 0.0),
                    };
                    let tip_out = pin_tooltip(shown, text, thread.is_some(), title, tip);
                    map.insert(
                        sid.clone(),
                        json!({
                            "shown": shown,
                            "box": [fbits(area.left), fbits(area.top), fbits(area.right), fbits(area.bottom)],
                            "text": text,
                            "place": place,
                            "ring": fbits(ring),
                            "tip": tip_out,
                        }),
                    );
                }
                Value::Object(map)
            };
            assert_eq!(encode_labels(labels, thread.as_ref()), want_init["labels"], "{tag} labels");

            // Check key
            let encode_key = |key: Option<&KeyPlan>| match key {
                None => Value::Null,
                Some(k) => json!({
                    "shown": k.shown,
                    "box": [fbits(k.bounds.left), fbits(k.bounds.top), fbits(k.bounds.right), fbits(k.bounds.bottom)],
                    "middle": fbits(k.middle),
                    "widths": [fbits(k.widths.0), fbits(k.widths.1)],
                    "accent": k.accent,
                    "desc": k.description,
                    "items": k.items.iter().map(|it| json!({
                        "kind": key_kind_name(it.kind),
                        "x": fbits(it.x),
                        "text": it.text,
                        "tx": fbits(it.tx),
                        "w": fbits(it.w),
                        "h": fbits(it.h),
                        "groups": it.groups.iter().map(|g| json!({
                            "x": fbits(g.x),
                            "width": fbits(g.width),
                            "text": g.text,
                            "tx": fbits(g.tx),
                            "h": fbits(g.h),
                        })).collect::<Vec<_>>()
                    })).collect::<Vec<_>>()
                }),
            };
            assert_eq!(encode_key(key_plan.as_ref()), want_init["key"], "{tag} key");

            // Check reader layout
            let (r_top, r_extra) = reader_layout(
                &geometry,
                narrow,
                !geometry.has_disc(),
                reader_visible,
                &mach_items,
                labels,
                key_plan.as_ref(),
                reader_height,
                0,
                0,
                scale,
            );
            assert_eq!(r_top, want_init["readerTop"].as_i64().unwrap() as i32, "{tag} readerTop");
            assert_eq!(r_extra, want_init["readerExtra"].as_i64().unwrap() as i32, "{tag} readerExtra");

            // The reader made the table taller, and then it hides.
            let mut grown = (height + f64::from(r_extra), r_top, r_extra);
            let mut grown_labels = labels.clone();
            for (want, is_shown) in want_init["grown"].as_array().into_iter().flatten().zip([true, false]) {
                let (height, top, extra) = grown;
                let geometry = layout_geometry_with_overflow(
                    width,
                    height,
                    narrow,
                    f64::from(extra),
                    seated,
                    &view.seats,
                    &view.machines,
                    scale,
                    &mut measure_mach,
                );
                let chords = table_chords(&geometry, &view.seats, &view.pairs, scale);
                let items =
                    machine_labels(&geometry, &view.machines, &geometry.machines, scale, true, &mut measure_mach);
                let previous: Vec<_> =
                    grown_labels.iter().map(|label| label.map(|label| (label.text, label.place))).collect();
                let (placed, key) = place_in((&geometry, &chords, &items), &hover, thread.as_ref(), &previous);
                let (top, extra) = reader_layout(
                    &geometry,
                    narrow,
                    !geometry.has_disc(),
                    is_shown,
                    &items,
                    &placed.labels,
                    key.as_ref(),
                    reader_height,
                    top,
                    extra,
                    scale,
                );
                let got = json!({
                    "KH": fbits(geometry.key_height),
                    "S": fbits(geometry.size),
                    "cy": fbits(geometry.cy),
                    "seat": geometry.ids.iter().zip(&geometry.angles).map(|(s, a)| json!([s, fbits(*a)])).collect::<Vec<_>>(),
                    "labels": encode_labels(&placed.labels, thread.as_ref()),
                    "key": encode_key(key.as_ref()),
                    "readerTop": top,
                    "readerExtra": extra,
                });
                assert_eq!(got, *want, "{tag} grown, reader shown: {is_shown}");
                grown = (height, top, extra);
                grown_labels = placed.labels;
            }

            // Check proxies (names + tooltips)
            let lit_counts = thread_counts(thread.as_ref(), &view, &reply.messages, &chord_keys);
            let mut got_proxies = Vec::new();
            for (i, sid) in seated.iter().enumerate() {
                let seat = &view.seats[sid];
                let m_name = seat
                    .machine_id
                    .as_deref()
                    .and_then(|mid| view.machines.iter().find(|m| m.id == mid))
                    .map_or("", |m| m.name.as_str());
                let counts = view.counts.get(sid).copied().unwrap_or(SeatCounts::default());
                let base = seat_base_accessible_label(seat_title(&view, sid), message_app(Some(seat)), m_name, counts);
                let name = seat_accessible_label(&base, i, seated.len());
                let (shown, text_idx) = match labels[i] {
                    Some(l) => (true, l.text),
                    None => (false, 0),
                };
                let tip = pin_tooltip(shown, text_idx, thread.is_some(), &pin_tips[i].0, &pin_tips[i].1);
                got_proxies.push(json!([["pin", sid], name, tip]));
            }
            for key in &chord_keys {
                let pair = view.pair(key).unwrap();
                let name = chord_accessible_name(&view, pair);
                let lit_c = lit_counts.as_ref().and_then(|m| m.get(key).copied());
                let tip = chord_tooltip(&view, pair, thread.as_ref(), lit_c).unwrap();
                got_proxies.push(json!([["chord", [key.0, key.1]], name, tip]));
            }
            assert_eq!(Value::Array(got_proxies), want_init["proxies"], "{tag} proxies");

            // Helper to check state, lit, tones, plateCrossings
            let encode_state = |hover: &TableHover, thread: Option<&Thread>, labels: &[Option<SeatLabel>]| -> Value {
                let lit_counts = thread_counts(thread, &view, &reply.messages, &chord_keys);
                let st = highlight_state(hover, thread, &flights, now_us);
                let open = open_lit(thread, &chord_keys, lit_counts.as_ref());
                let rp = ring_pins(thread, &chord_keys, lit_counts.as_ref());
                let th = thread_hover(&st, thread, &open.0);
                let lit = lit_items(&st, &chord_keys, &open);
                let tones: Vec<Value> = chord_keys
                    .iter()
                    .map(|k| json!([[k.0, k.1], tone_name(chord_tone(k, &st, hover, thread, &open, &lit.0))]))
                    .collect();
                let hot: HashSet<PairKey> = chord_keys
                    .iter()
                    .filter(|k| {
                        matches!(
                            chord_tone(k, &st, hover, thread, &open, &lit.0),
                            ChordTone::Hover | ChordTone::Lit | ChordTone::Top
                        )
                    })
                    .cloned()
                    .collect();
                let pc = plate_crossings(seated, labels, &pin_texts, &chords, &chord_keys, &hot, scale);

                let sort_pairs = |set: &HashSet<PairKey>| -> Vec<[String; 2]> {
                    let mut v: Vec<[String; 2]> = set.iter().map(|(a, b)| [a.clone(), b.clone()]).collect();
                    v.sort();
                    v
                };
                let sort_strings = |set: &HashSet<String>| -> Vec<String> {
                    let mut v: Vec<String> = set.iter().cloned().collect();
                    v.sort();
                    v
                };
                let map_pairs = |m: &HashMap<String, Vec<PairKey>>| -> Value {
                    let mut out = serde_json::Map::new();
                    for (s, ks) in m {
                        out.insert(s.clone(), json!(ks.iter().map(|(a, b)| [a, b]).collect::<Vec<_>>()));
                    }
                    Value::Object(out)
                };
                json!({
                    "state": {
                        "chord": st.chord.as_ref().map(|(a, b)| [a, b]),
                        "seat": st.seat,
                        "thread": encode_thread(st.thread.as_ref()),
                        "flying": sort_pairs(&st.flying),
                        "pin": st.pin,
                    },
                    "openLit": [sort_pairs(&open.0), sort_strings(&open.1)],
                    "ringPins": sort_strings(&rp),
                    "threadHover": match th {
                        None => Value::Null,
                        Some(asb_board::logic::messages::round_table::ThreadHover::Lit((a, b))) => json!(["lit", [a, b]]),
                        Some(asb_board::logic::messages::round_table::ThreadHover::Other((a, b))) => json!(["other", [a, b]]),
                    },
                    "lit": [sort_pairs(&lit.0), sort_strings(&lit.1)],
                    "hoverDimsPtr": hover_dims(&st, hover, thread, &open, true),
                    "hoverDimsFocus": hover_dims(&st, hover, thread, &open, false),
                    "tones": tones,
                    "chosen": chosen_seats(hover, thread, seated),
                    "plateCrossings": {
                        "litOver": map_pairs(&pc.lit_over),
                        "restOver": map_pairs(&pc.rest_over),
                        "over": map_pairs(&pc.over),
                    },
                })
            };
            assert_eq!(encode_state(&hover, thread.as_ref(), labels), want_init["state"], "{tag} state");

            // Check hit_test
            let got_hits: Vec<Value> = want_init["hits"]
                .as_array()
                .unwrap()
                .iter()
                .map(|h| {
                    let hx = from_bits(&h[0]);
                    let hy = from_bits(&h[1]);
                    let (hs, hc) = hit_test(&geometry, labels, &placed_init.order, &chords, &chord_keys, hx, hy);
                    json!([h[0], h[1], hs, hc.map(|(a, b)| [a, b])])
                })
                .collect();
            assert_eq!(Value::Array(got_hits), want_init["hits"], "{tag} hits");

            // Check seat_chords
            let got_sc: Vec<Value> = seated
                .iter()
                .take(3)
                .map(|sid| {
                    let sc = seat_chords(sid, seated, &chords, &chord_keys);
                    json!([sid, sc.into_iter().map(|(a, b)| [a, b]).collect::<Vec<_>>()])
                })
                .collect();
            assert_eq!(Value::Array(got_sc), want_init["seatChords"], "{tag} seatChords");

            // Check step_focus
            let encode_pk = |pk: Option<ProxyKey>| -> Value {
                match pk {
                    None => Value::Null,
                    Some(ProxyKey::Pin(s)) => json!(["pin", s]),
                    Some(ProxyKey::Chord((a, b))) => json!(["chord", [a, b]]),
                }
            };
            for fs in want_init["focusSteps"].as_array().unwrap() {
                let key = match fs[0][0].as_str().unwrap() {
                    "pin" => ProxyKey::Pin(fs[0][1].as_str().unwrap().into()),
                    "chord" => {
                        ProxyKey::Chord((fs[0][1][0].as_str().unwrap().into(), fs[0][1][1].as_str().unwrap().into()))
                    }
                    other => panic!("{other}"),
                };
                let cfrom = fs[1].as_str();
                let step = parse_step(fs[2].as_str().unwrap());
                let res = step_focus(&key, step, seated, &chords, &chord_keys, cfrom);
                assert_eq!(encode_pk(res.target), fs[3], "{tag} focusStep target {fs}");
                assert_eq!(res.chord_from.as_deref(), fs[4].as_str(), "{tag} focusStep chord_from {fs}");
            }

            // Check chord_focus_label
            for cfl in want_init["chordFocusLabels"].as_array().unwrap() {
                let ck: PairKey = (cfl[0][0].as_str().unwrap().into(), cfl[0][1].as_str().unwrap().into());
                let cfrom = cfl[1].as_str();
                let plain = chord_accessible_name(&view, view.pair(&ck).unwrap());
                let sc = cfrom.map(|s| seat_chords(s, seated, &chords, &chord_keys)).unwrap_or_default();
                assert_eq!(
                    chord_focus_label(&plain, &ck, cfrom, &sc),
                    cfl[2].as_str().unwrap(),
                    "{tag} chordFocusLabel"
                );
            }

            // Check preserve step sequence
            let (mut cur_placed, _) = run_place(&hover, thread.as_ref(), &[]);
            for (step_idx, pstep) in case["preserveSteps"].as_array().unwrap().iter().enumerate() {
                let p_thread = parse_thread(&pstep["thread"]);
                let p_hover = parse_hover(&pstep["hover"]);
                let prev_arg: Vec<Option<(usize, usize)>> =
                    cur_placed.labels.iter().map(|l| l.map(|l| (l.text, l.place))).collect();
                let (next_placed, next_key) = run_place(&p_hover, p_thread.as_ref(), &prev_arg);
                assert_eq!(
                    encode_labels(&next_placed.labels, p_thread.as_ref()),
                    pstep["labels"],
                    "{tag} preserve/{step_idx} labels"
                );
                assert_eq!(
                    next_key.as_ref().map(|k| k.shown),
                    pstep["keyShown"].as_bool(),
                    "{tag} preserve/{step_idx} keyShown"
                );
                assert_eq!(
                    next_key.as_ref().and_then(|k| k.description.as_deref()),
                    pstep["keyDesc"].as_str(),
                    "{tag} preserve/{step_idx} keyDesc"
                );
                assert_eq!(
                    encode_state(&p_hover, p_thread.as_ref(), &next_placed.labels),
                    pstep["state"],
                    "{tag} preserve/{step_idx} state"
                );
                cur_placed = next_placed;
            }

            // Check frame() at every time limit
            if let Some(fc) = case["frameCase"].as_object() {
                let reply2 = MessagesReply::read(fc["reply2"].as_object().unwrap()).unwrap();
                let view2 = messages_view(&reply2, &[], MESSAGE_SEATS);
                let geom2 = layout_geometry_with_overflow(
                    width,
                    height,
                    narrow,
                    0.0,
                    &view2.seated,
                    &view2.seats,
                    &view2.machines,
                    scale,
                    &mut measure_mach,
                );
                let move_start = fc["moveStartUs"].as_i64().unwrap();
                for f in fc["frames"].as_array().unwrap() {
                    let now = f["nowUs"].as_i64().unwrap();
                    let plan = compute_frame(&geom2, Some(move_start), Some(&geometry), !chords.is_empty(), now);
                    let got_f = json!({
                        "nowUs": now,
                        "seats": plan.seats.iter().map(|(s, a)| json!([s, fbits(*a)])).collect::<Vec<_>>(),
                        "arcs": plan.arcs.iter().map(|(m, a)| json!([m, fbits(a.start), fbits(a.end), fbits(a.middle)])).collect::<Vec<_>>(),
                        "usePrevChords": plan.use_previous_chords,
                        "chordFade": fbits(plan.chord_fade),
                        "leaving": plan.leaving.iter().map(|(s, a)| json!([s, fbits(*a)])).collect::<Vec<_>>(),
                        "enter": geom2.ids.iter().filter_map(|id| plan.enter.get(id).map(|a| json!([id, fbits(*a)]))).collect::<Vec<_>>(),
                    });
                    assert_eq!(got_f, *f, "{tag} frame/{now}");
                }
            }

            // Check fly() + tick() at every time limit
            if let Some(flc) = case["flightCase"].as_object() {
                let active_ck = if let Some(fc) = case["frameCase"].as_object() {
                    let reply2 = MessagesReply::read(fc["reply2"].as_object().unwrap()).unwrap();
                    let view2 = messages_view(&reply2, &[], MESSAGE_SEATS);
                    seated_chord_keys(&view2, &view2.seated)
                } else {
                    chord_keys.clone()
                };
                let records =
                    Message::read_all(&serde_json::Map::from_iter([("messages".into(), flc["records"].clone())]))
                        .unwrap();
                let mut cur_flights: Vec<Flight> = Vec::new();
                let mut cur_rings: Vec<ArrivalRing> = Vec::new();
                let mut send_until: HashMap<String, i64> = HashMap::new();
                enqueue_flights(
                    &mut cur_flights,
                    &mut send_until,
                    &records,
                    &active_ck,
                    flc["startUs"].as_i64().unwrap(),
                );
                for tick in flc["ticks"].as_array().unwrap() {
                    let now = tick["nowUs"].as_i64().unwrap();
                    let keep = tick_flights_and_rings(&mut cur_flights, &mut cur_rings, &send_until, now);
                    let mut su: Vec<(String, i64)> = send_until.iter().map(|(k, &v)| (k.clone(), v)).collect();
                    su.sort();
                    let got_t = json!({
                        "nowUs": now,
                        "keep": keep,
                        "flights": cur_flights.iter().map(|f| json!([[f.key.0, f.key.1], f.from, f.to, fbits(f.end), f.start_us, f.ringed])).collect::<Vec<_>>(),
                        "rings": cur_rings.iter().map(|r| json!([r.seat, r.start_us])).collect::<Vec<_>>(),
                        "sendUntil": su,
                    });
                    assert_eq!(got_t, *tick, "{tag} flightTick/{now}");
                }
            }
        }
    });
}

/// Byte-for-byte CSS oracle for 200 random palettes and text scales (`ActivityWindow.set_palette`).
#[test]
#[cfg(unix)]
fn oracle_activity_window_css() {
    let file = std::env::var("ASB_BOARD_ACTIVITY_WINDOW")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-activity-window.json").into());
    let data: Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    let cases = data["cssCases"].as_array().unwrap();
    assert!(cases.len() >= 200);
    for (index, case) in cases.iter().enumerate() {
        let c = &case["colors"];
        let colors = ThemeColors {
            background: c["background"].as_str().unwrap().into(),
            text: c["text"].as_str().unwrap().into(),
            accent: c["accent"].as_str().unwrap().into(),
            muted: c["muted"].as_str().unwrap().into(),
            divider: c["divider"].as_str().unwrap().into(),
        };
        let is_custom = case["custom"].as_bool().unwrap();
        let scope = case["scope"].as_str().unwrap();
        let scale = from_bits(&case["scale"]);
        let extra = case["extra"].as_str().unwrap();
        let style = activity_window_style(&colors, is_custom, scope, scale, extra);
        assert_eq!(style.palette.divider, case["divider"].as_str().unwrap(), "css/{index} divider");
        assert_eq!(style.icon_px, case["icon"].as_i64().unwrap() as i32, "css/{index} icon");
        assert_eq!(style.toolbar_spacing, case["spacing"].as_i64().unwrap() as i32, "css/{index} spacing");
        assert_eq!(style.css, case["css"].as_str().unwrap(), "css/{index} bytes");
    }
}
