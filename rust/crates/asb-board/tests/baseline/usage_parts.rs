//! Pure oracle and logic tests for P14 usage parts (`logic/usage/{parts, round, chart}.rs`).

use std::collections::HashMap;
#[cfg(unix)]
use std::path::Path;

use asb_board::logic::activity_text::{Buckets, format_cost, format_tokens};
#[cfg(unix)]
use asb_board::logic::py;
#[cfg(unix)]
use asb_board::logic::row::BadReply;
use asb_board::logic::usage::Metric;
use asb_board::logic::usage::chart::{
    ChartSeries, ChartState, ChartTextSize, ChartViewport, ChartWeight, header_prefix,
};
#[cfg(unix)]
use asb_board::logic::usage::chart::{CurrentSegmentPlan, SeriesPathPlan};
use asb_board::logic::usage::number::Number;
#[cfg(unix)]
use asb_board::logic::usage::parts::{
    BarSegment, BarState, KeyChild, facts_text_for, key_lines_allocate, key_lines_measure_horizontal,
    key_lines_measure_vertical, plain_facts, row_allocate, row_for_width, row_measure_horizontal, row_measure_vertical,
    split_facts,
};
use asb_board::logic::usage::parts::{RowWidthsInput, row_widths};
#[cfg(unix)]
use asb_board::logic::usage::round::{NavKey, PANGO_SCALE, RingArc, RingState, TextMetrics};
#[cfg(unix)]
use asb_core::js;
#[cfg(unix)]
use gtk::glib;
#[cfg(unix)]
use serde_json::{Value, json};

#[cfg(unix)]
fn in_zone(zone: &str, test: &str, check: impl FnOnce()) {
    const MARKER: &str = "ASB_USAGE_PARTS_PROCESS";
    if std::env::var(MARKER).ok().as_deref() == Some(zone) {
        check();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([&format!("usage_parts::{test}"), "--exact", "--nocapture", "--test-threads=1"])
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
    let hex = value.as_str().unwrap();
    f64::from_bits(u64::from_str_radix(hex, 16).unwrap())
}

/// An `int` as it is, and the bits of a `float`.
#[cfg(unix)]
fn number(value: &Value) -> Number {
    value.as_i64().map_or_else(|| Number::Float(from_bits(value)), |whole| Number::Int(whole.into()))
}

#[cfg(unix)]
#[derive(Clone, Copy)]
struct Metrics {
    base_char_width: i32,
    wide_char_width: i32,
    space_width: i32,
    bold_bonus: i32,
    semibold_bonus: i32,
    mono_width: i32,
    base_height: i32,
    baseline_ratio: f64,
}

#[cfg(unix)]
impl Metrics {
    fn from_json(value: &Value) -> Self {
        Self {
            base_char_width: value["baseCharWidth"].as_i64().unwrap() as i32,
            wide_char_width: value["wideCharWidth"].as_i64().unwrap() as i32,
            space_width: value["spaceWidth"].as_i64().unwrap() as i32,
            bold_bonus: value["boldBonus"].as_i64().unwrap() as i32,
            semibold_bonus: value["semiboldBonus"].as_i64().unwrap() as i32,
            mono_width: value["monoWidth"].as_i64().unwrap() as i32,
            base_height: value["baseHeight"].as_i64().unwrap() as i32,
            baseline_ratio: value["baselineRatio"].as_f64().unwrap(),
        }
    }

    fn measure(
        &self,
        text: &str,
        size_px: f64,
        weight: i32,
        mono: bool,
        wrap_width_px: i32,
        max_lines: i32,
    ) -> TextMetrics {
        let scale = if size_px > 0.0 { size_px / 11.0 } else { 1.0 };
        let line_h = ((f64::from(self.base_height) * scale).ceil() as i32).max(1);
        let baseline = py::round_half_even(f64::from(line_h) * self.baseline_ratio * PANGO_SCALE) as i32;
        let bonus = if weight >= 700 {
            self.bold_bonus
        } else if weight >= 600 {
            self.semibold_bonus
        } else {
            0
        };
        let char_w = |ch: char| -> i32 {
            if mono {
                (py::round_half_even(f64::from(self.mono_width + bonus) * scale) as i32).max(1)
            } else if ch == ' ' || ch == '\u{00a0}' {
                (py::round_half_even(f64::from(self.space_width) * scale) as i32).max(1)
            } else if u32::from(ch) > 0x2000 {
                (py::round_half_even(f64::from(self.wide_char_width + bonus) * scale) as i32).max(1)
            } else {
                (py::round_half_even(f64::from(self.base_char_width + bonus) * scale) as i32).max(1)
            }
        };
        let raw_line_width = |line: &str| -> i32 { line.chars().map(char_w).sum() };

        let lines: Vec<&str> = if text.is_empty() { vec![""] } else { text.split('\n').collect() };
        let mut lines_w: Vec<i32> = if wrap_width_px >= 0 {
            let limit = wrap_width_px.max(1);
            let mut wrapped = Vec::new();
            for line in lines {
                let width = raw_line_width(line);
                if width <= limit {
                    wrapped.push(width);
                } else {
                    let count = ((f64::from(width) / f64::from(limit)).ceil() as usize).max(1);
                    for _ in 0..count {
                        wrapped.push(width.min(limit));
                    }
                }
            }
            wrapped
        } else {
            lines.into_iter().map(raw_line_width).collect()
        };

        if max_lines < 0 {
            lines_w.truncate((-max_lines) as usize);
        }
        let width = lines_w.iter().copied().max().unwrap_or(0);
        let height = line_h * lines_w.len().max(1) as i32;
        TextMetrics { width, height, baseline }
    }
}

#[cfg(unix)]
fn load_oracle() -> Value {
    let file = std::env::var("ASB_BOARD_USAGE_PARTS")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-usage-parts.json").into());
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[cfg(unix)]
fn parse_key(name: &str) -> NavKey {
    match name {
        "Left" | "KP_Left" => NavKey::Left,
        "Right" | "KP_Right" => NavKey::Right,
        "Home" | "KP_Home" => NavKey::Home,
        "End" | "KP_End" => NavKey::End,
        other => panic!("unexpected key {other}"),
    }
}

#[cfg(unix)]
fn pack_path(text: Option<String>) -> Value {
    match text {
        None => Value::Null,
        Some(text) if text.len() <= 200 => Value::String(text),
        Some(text) => {
            let digest = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, text.as_bytes()).unwrap();
            Value::String(format!("sha256:{digest}"))
        }
    }
}

#[cfg(unix)]
fn format_series_paths(plan: &SeriesPathPlan) -> (Option<String>, Option<String>) {
    if let Some((x, y)) = plan.single_point {
        return (None, Some(format!("O {} {} {}", fbits(x), fbits(y), fbits(3.0))));
    }
    let Some((sx, sy)) = plan.solid_start else {
        return (Some(String::new()), None);
    };
    let mut line_ops = vec![format!("M {} {}", fbits(sx), fbits(sy))];
    for seg in &plan.solid_segments {
        line_ops.push(format!(
            "C {} {} {} {} {} {}",
            fbits(seg[1].0),
            fbits(seg[1].1),
            fbits(seg[2].0),
            fbits(seg[2].1),
            fbits(seg[3].0),
            fbits(seg[3].1)
        ));
    }
    let line = line_ops.join(";");
    let area = plan.has_area.then(|| {
        let mut area_ops = line_ops;
        area_ops.push(format!("L {} {}", fbits(plan.area_end_x), fbits(plan.area_bottom)));
        area_ops.push(format!("L {} {}", fbits(plan.area_start_x), fbits(plan.area_bottom)));
        area_ops.push("Z".into());
        area_ops.join(";")
    });
    (Some(line), area)
}

#[cfg(unix)]
fn format_current_plan(cur: &CurrentSegmentPlan) -> (String, String, Option<String>) {
    let seg = cur.dash_segment;
    let dash = format!(
        "M {} {};C {} {} {} {} {} {}",
        fbits(seg[0].0),
        fbits(seg[0].1),
        fbits(seg[1].0),
        fbits(seg[1].1),
        fbits(seg[2].0),
        fbits(seg[2].1),
        fbits(seg[3].0),
        fbits(seg[3].1)
    );
    let ring = format!("O {} {} {}", fbits(cur.end_point.0), fbits(cur.end_point.1), fbits(cur.ring_radius));
    let casing = cur
        .casing_radius
        .map(|radius| format!("O {} {} {}", fbits(cur.end_point.0), fbits(cur.end_point.1), fbits(radius)));
    (dash, ring, casing)
}

#[test]
#[cfg(unix)]
fn oracle_bars_facts_keys_rows() {
    let data = load_oracle();
    let metrics = Metrics::from_json(&data["metrics"]);

    // 1. Bars
    let bars = data["bars"].as_array().unwrap();
    assert!(!bars.is_empty());
    for (index, case) in bars.iter().enumerate() {
        let has_track = case["track"].as_bool().unwrap();
        let least = from_bits(&case["least"]);
        let width = case["width"].as_i64().unwrap() as f64;
        let height = case["height"].as_i64().unwrap() as f64;
        let fraction = from_bits(&case["fraction"]);
        let segments: Vec<BarSegment> = case["segments"]
            .as_array()
            .unwrap()
            .iter()
            .map(|seg| BarSegment {
                value: number(&seg[0]),
                color: seg[1].as_str().unwrap().into(),
                tip: seg[2].as_str().map(str::to_owned),
            })
            .collect();
        let mut bar = BarState::new(least);
        bar.set_segments(segments, fraction);
        assert_eq!(bar.has_any_tip(), case["hasTooltip"].as_bool().unwrap(), "bar/{index} tooltip");
        assert_eq!(fbits(bar.filled(width)), case["filled"].as_str().unwrap(), "bar/{index} filled");
        for hit in case["hits"].as_array().unwrap() {
            let x = from_bits(&hit[0]);
            let want = hit[1].as_u64().map(|idx| idx as usize);
            assert_eq!(bar.segment_at(width, x), want, "bar/{index} hit {x}");
        }
        let layout = bar.layout(width, has_track);
        let mut ops: Vec<Value> = Vec::new();
        if let Some(track) = layout.track {
            ops.push(json!(["clip", fbits(track.x), fbits(0.0), fbits(track.width), fbits(height), fbits(2.0)]));
            ops.push(json!(["color", "#333333@1", fbits(track.x), fbits(0.0), fbits(track.width), fbits(height)]));
            ops.push(json!(["pop"]));
        }
        if layout.clipped {
            ops.push(json!(["clip", fbits(0.0), fbits(0.0), fbits(width), fbits(height), fbits(2.0)]));
        }
        for (rect, seg) in layout.segments.iter().zip(&bar.segments) {
            ops.push(json!(["clip", fbits(rect.x), fbits(0.0), fbits(rect.width), fbits(height), fbits(2.0)]));
            ops.push(json!([
                "color",
                format!("{}@1", seg.color),
                fbits(rect.x),
                fbits(0.0),
                fbits(rect.width),
                fbits(height)
            ]));
            ops.push(json!(["pop"]));
        }
        if layout.clipped {
            ops.push(json!(["pop"]));
        }
        assert_eq!(Value::Array(ops), case["ops"], "bar/{index} ops");
    }

    // 2. Facts
    let facts_cases = data["facts"].as_array().unwrap();
    assert!(!facts_cases.is_empty());
    for (index, case) in facts_cases.iter().enumerate() {
        let raw = case["raw"].as_str().unwrap();
        let init_w = case["initWidth"].as_i64().unwrap() as i32;
        let base_min = case["baseMin"].as_i64().unwrap() as i32;
        let facts = split_facts(raw);
        let width_of = |text: &str| f64::from(metrics.measure(text, 11.0, 400, false, -1, 0).width);
        assert_eq!(plain_facts(&facts), case["plain"].as_str().unwrap(), "facts/{index} plain");
        let init_for = if init_w > 0 { f64::from(init_w) } else { -1.0 };
        assert_eq!(
            facts_text_for(&facts, init_for, width_of),
            case["baseLabel"].as_str().unwrap(),
            "facts/{index} base"
        );
        for entry in case["texts"].as_array().unwrap() {
            let w = entry[0].as_i64().unwrap() as f64;
            assert_eq!(facts_text_for(&facts, w, width_of), entry[1].as_str().unwrap(), "facts/{index} text {w}");
        }
        let natural_h = base_min.max(width_of(&facts_text_for(&facts, -1.0, width_of)) as i32);
        assert_eq!(json!([base_min, natural_h, -1, -1]), case["measureH"], "facts/{index} measureH");
        for entry in case["measureV"].as_array().unwrap() {
            let w = entry[0].as_i64().unwrap() as i32;
            let text = facts_text_for(&facts, f64::from(w), width_of);
            let h = metrics.measure(&text, 11.0, 400, false, w, 0).height;
            assert_eq!(json!([h, h, -1, -1]), entry[1], "facts/{index} measureV {w}");
        }
    }

    // 3. Key lines
    let key_cases = data["keyLines"].as_array().unwrap();
    assert!(!key_cases.is_empty());
    for (index, case) in key_cases.iter().enumerate() {
        let col = case["col"].as_i64().unwrap() as i32;
        let row = case["row"].as_i64().unwrap() as i32;
        let children: Vec<KeyChild> = case["children"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter(|(_, spec)| spec[0].as_bool().unwrap())
            .map(|(idx, spec)| KeyChild {
                index: idx,
                min_width: spec[1].as_i64().unwrap() as i32,
                natural_width: spec[2].as_i64().unwrap() as i32,
                natural_height: spec[3].as_i64().unwrap() as i32,
            })
            .collect();
        let (min_h, nat_h) = key_lines_measure_horizontal(&children, col);
        assert_eq!(json!([min_h, nat_h, -1, -1]), case["measureH"], "keys/{index} measureH");
        for entry in case["measureV"].as_array().unwrap() {
            let w = entry[0].as_i64().unwrap() as i32;
            let (min_v, nat_v) = key_lines_measure_vertical(&children, w, col, row);
            assert_eq!(json!([min_v, nat_v, -1, -1]), entry[1], "keys/{index} measureV {w}");
        }
        let alloc_w = case["allocWidth"].as_i64().unwrap() as i32;
        let allocs: Vec<Value> = key_lines_allocate(&children, alloc_w, col, row)
            .into_iter()
            .map(|p| json!([p.index, p.x, p.y, p.width, p.height]))
            .collect();
        assert_eq!(Value::Array(allocs), case["allocs"], "keys/{index} allocs");
    }

    // 4. Rows
    let row_cases = data["rows"].as_array().unwrap();
    assert!(!row_cases.is_empty());
    for (index, case) in row_cases.iter().enumerate() {
        let has_state = case["hasState"].as_bool().unwrap();
        let input = RowWidthsInput {
            small: case["small"].as_bool().unwrap(),
            scale: from_bits(&case["scale"]),
            slot_natural: case["slotW"].as_f64().unwrap(),
            value_width: case["valueW"].as_f64().unwrap(),
            share_zeros_width: case["zerosW"].as_f64().unwrap(),
            share_natural: case["shareW"].as_f64().unwrap(),
        };
        let test_w = case["testW"].as_i64().unwrap() as i32;
        let parts = row_widths(&input, f64::from(test_w));
        let want_w = &case["widths"];
        for (name, span) in [
            ("slot", parts.slot),
            ("name", parts.name),
            ("bar", parts.bar),
            ("value", parts.value),
            ("share", parts.share),
            ("state", parts.state),
        ] {
            assert_eq!(json!([fbits(span.x), fbits(span.width)]), want_w[name], "row/{index} width {name}");
        }
        let name_min = case["nameMin"].as_f64().unwrap();
        let name_nat = case["nameNat"].as_f64().unwrap();
        let state_nat = has_state.then(|| case["stateNat"].as_f64().unwrap());
        let (mh_min, mh_nat) = row_measure_horizontal(&input, name_min, name_nat, state_nat);
        assert_eq!(json!([mh_min, mh_nat, -1, -1]), case["measureH"], "row/{index} measureH");

        let state_wrap = case["stateWrap"].as_i64().unwrap();
        let state_h_base = case["stateH"].as_f64().unwrap();
        let measure_state = |for_w: i32| -> f64 {
            if !has_state {
                return 0.0;
            }
            let sn = state_nat.unwrap();
            if for_w >= 0 && state_wrap > 0 && f64::from(for_w) < sn {
                let lines = (sn / f64::from(for_w.max(1))).ceil().max(1.0);
                state_h_base * lines
            } else {
                state_h_base
            }
        };
        let name_h = case["nameH"].as_f64().unwrap();
        let others = [
            case["slotH"].as_f64().unwrap(),
            case["barH"].as_f64().unwrap(),
            case["valH"].as_f64().unwrap(),
            case["shareH"].as_f64().unwrap(),
        ];
        let parts_neg = row_widths(&input, f64::from(mh_nat));
        let mv_neg = row_measure_vertical(name_h, measure_state(row_for_width(parts_neg.state.width)), others);
        assert_eq!(json!([mv_neg.0, mv_neg.1, -1, -1]), case["measureVNeg"], "row/{index} measureVNeg");
        let mv_at = row_measure_vertical(name_h, measure_state(row_for_width(parts.state.width)), others);
        assert_eq!(json!([mv_at.0, mv_at.1, -1, -1]), case["measureVAt"], "row/{index} measureVAt");

        let alloc_h = case["allocH"].as_i64().unwrap() as i32;
        let state_h_at = has_state.then(|| measure_state(row_for_width(parts.state.width)));
        let alloc = row_allocate(&parts, alloc_h, name_h, state_h_at, others[0], others[1], others[2], others[3]);
        let to_json = |a: asb_board::logic::usage::parts::RowChildAllocation| json!([a.x, a.y, a.width, a.height]);
        assert_eq!(
            json!({
                "slot": to_json(alloc.slot),
                "name": to_json(alloc.name),
                "state": alloc.state.map(to_json),
                "bar": to_json(alloc.bar),
                "value": to_json(alloc.value),
                "share": to_json(alloc.share),
            }),
            case["allocs"],
            "row/{index} allocs"
        );
    }
}

#[test]
#[cfg(unix)]
fn oracle_rings() {
    let data = load_oracle();
    let metrics = Metrics::from_json(&data["metrics"]);
    let rings = data["rings"].as_array().unwrap();
    assert!(!rings.is_empty());

    let parse_arcs = |value: &Value| -> Vec<RingArc> {
        value
            .as_array()
            .unwrap()
            .iter()
            .map(|a| RingArc {
                id: a[0].as_str().unwrap().into(),
                label: a[1].as_str().unwrap().into(),
                value: from_bits(&a[2]),
                value_text: a[3].as_str().unwrap().into(),
                r0: from_bits(&a[4]),
                r1: from_bits(&a[5]),
                a0: from_bits(&a[6]),
                a1: from_bits(&a[7]),
                color: a[8].as_str().unwrap().into(),
                tip: a[9].as_str().unwrap().into(),
                share: a[10].as_str().unwrap().into(),
            })
            .collect()
    };

    let check_state = |tag: &str, ring: &RingState, plays: usize, resets: usize, want: &Value| {
        let mh = ring.measure(true, -1);
        let mv = ring.measure(false, 280);
        let (c_val, c_sub) = ring.center();
        let plan = ring.center_plan(
            |text, size, width_px| {
                if width_px >= 0 {
                    let full = metrics.measure(text, size, 400, false, -1, 0);
                    TextMetrics { width: full.width.min(width_px), ..full }
                } else {
                    metrics.measure(text, size, 400, false, -1, 0)
                }
            },
            |text, size| metrics.measure(text, size, 400, false, -1, 0).width,
            |text, size, width_px| metrics.measure(text, size, 400, false, width_px, -2).height,
            |text, size| metrics.measure(text, size, 600, true, -1, 0),
        );
        let mut layouts = vec![
            json!([plan.value_text, fbits(plan.value_size), -1, fbits(plan.value_x), fbits(plan.value_y), "#ffffff@1"]),
            json!([
                plan.label_text,
                fbits(plan.label_size),
                plan.label_width_px * 1024,
                fbits(plan.label_x),
                fbits(plan.label_y),
                "#9a9996@1"
            ]),
        ];
        if let Some(note) = plan.note {
            layouts.push(json!([
                note.text,
                fbits(note.size),
                note.width_px * 1024,
                fbits(note.x),
                fbits(note.y),
                "#9a9996@1"
            ]));
        }
        let got = json!({
            "size": fbits(ring.size),
            "origin": fbits(ring.origin),
            "limit": fbits(ring.limit),
            "fill": ring.fill,
            "hover": ring.hover,
            "raised": fbits(ring.raised),
            "label": ring.accessible_label(),
            "focusRadius": fbits(ring.focus_radius()),
            "measureH": [mh.0, mh.1, -1, -1],
            "measureV": [mv.0, mv.1, -1, -1],
            "center": [c_val, c_sub],
            "layouts": layouts,
            "plays": plays,
            "resets": resets,
        });
        assert_eq!(got, *want, "{tag}");
    };

    for (index, case) in rings.iter().enumerate() {
        let init = &case["init"];
        let mut ring = RingState::default();
        let mut has_focus = false;
        let mut plays = 0usize;
        let mut resets = 0usize;
        let apply_change =
            |change: asb_board::logic::usage::round::HoverChange, plays: &mut usize, resets: &mut usize| {
                if change.changed {
                    *resets += 1;
                    if change.play {
                        *plays += 1;
                    }
                }
            };

        ring.text_scale = from_bits(&init["scale"]);
        let fill = init["fill"].as_bool().unwrap();
        let limit = from_bits(&init["limit"]);
        if fill {
            ring.set_fill(limit);
        } else {
            ring.set_size(320.0);
        }
        ring.size_allocate(init["allocW"].as_i64().unwrap() as i32, init["allocH"].as_i64().unwrap() as i32);
        let arcs = parse_arcs(&init["arcs"]);
        let change = ring.set_arcs(
            arcs,
            init["totalText"].as_str().unwrap().into(),
            init["subText"].as_str().unwrap().into(),
            init["noteText"].as_str().unwrap().into(),
            has_focus,
        );
        apply_change(change, &mut plays, &mut resets);
        check_state(&format!("ring/{index}/init"), &ring, plays, resets, &init["state"]);

        for (step_idx, step) in case["steps"].as_array().unwrap().iter().enumerate() {
            let tag = format!("ring/{index}/step/{step_idx}");
            match step[0].as_str().unwrap() {
                "motion" => {
                    let change = ring.pointer_motion(from_bits(&step[1]), from_bits(&step[2]));
                    apply_change(change, &mut plays, &mut resets);
                    check_state(&tag, &ring, plays, resets, &step[3]);
                }
                "leave" => {
                    let change = ring.pointer_leave();
                    apply_change(change, &mut plays, &mut resets);
                    check_state(&tag, &ring, plays, resets, &step[1]);
                }
                "key" => {
                    let result = ring.key_step(parse_key(step[1].as_str().unwrap()));
                    assert_eq!(result.is_some(), step[2].as_bool().unwrap(), "{tag} handled");
                    if let Some(change) = result {
                        apply_change(change, &mut plays, &mut resets);
                    }
                    check_state(&tag, &ring, plays, resets, &step[3]);
                }
                "focus" => {
                    has_focus = step[1].as_bool().unwrap();
                    check_state(&tag, &ring, plays, resets, &step[2]);
                }
                "focus_leave" => {
                    has_focus = false;
                    let change = ring.focus_leave();
                    apply_change(change, &mut plays, &mut resets);
                    check_state(&tag, &ring, plays, resets, &step[1]);
                }
                "advance" => {
                    ring.raised = from_bits(&step[1]);
                    check_state(&tag, &ring, plays, resets, &step[2]);
                }
                "resize" => {
                    ring.size_allocate(step[1].as_i64().unwrap() as i32, step[2].as_i64().unwrap() as i32);
                    check_state(&tag, &ring, plays, resets, &step[3]);
                }
                "mode" => {
                    let fill = step[1].as_bool().unwrap();
                    ring.text_scale = from_bits(&step[2]);
                    let limit = from_bits(&step[3]);
                    if fill {
                        ring.set_fill(limit);
                    } else {
                        ring.set_size(320.0);
                    }
                    ring.size_allocate(step[4].as_i64().unwrap() as i32, step[5].as_i64().unwrap() as i32);
                    check_state(&tag, &ring, plays, resets, &step[6]);
                }
                "arcs" => {
                    let arcs = parse_arcs(&step[1]);
                    let note = step[2].as_str().unwrap().to_owned();
                    let total = ring.total_text.clone();
                    let sub = ring.sub_text.clone();
                    let change = ring.set_arcs(arcs, total, sub, note, has_focus);
                    apply_change(change, &mut plays, &mut resets);
                    check_state(&tag, &ring, plays, resets, &step[3]);
                }
                "tooltip" => {
                    let tip = ring.tooltip_at(from_bits(&step[1]), from_bits(&step[2]), step[3].as_bool().unwrap());
                    assert_eq!(tip.is_some(), step[4].as_bool().unwrap(), "{tag} ok");
                    assert_eq!(tip, step[5].as_str(), "{tag} text");
                }
                other => panic!("unexpected ring step {other}"),
            }
        }
    }
}

#[test]
#[cfg(unix)]
fn oracle_charts() {
    in_zone("America/New_York", "oracle_charts", || {
        let data = load_oracle();
        let metrics = Metrics::from_json(&data["metrics"]);
        let charts = data["charts"].as_array().unwrap();
        assert!(!charts.is_empty());

        let mut measure = |text: &str, size_px: f64, weight: ChartWeight, mono: bool| -> ChartTextSize {
            let w = match weight {
                ChartWeight::Normal => 400,
                ChartWeight::Semibold => 600,
                ChartWeight::Bold => 700,
            };
            let m = metrics.measure(text, size_px, w, mono, -1, 0);
            ChartTextSize { width: m.width, height: m.height }
        };

        let parse_series = |value: &Value| -> Vec<ChartSeries> {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|s| ChartSeries {
                    id: s[0].as_str().unwrap().into(),
                    label: s[1].as_str().unwrap().into(),
                    color: s[2].as_str().unwrap().into(),
                })
                .collect()
        };
        let parse_bars = |value: &Value| -> Vec<HashMap<String, Number>> {
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_object().unwrap().iter().map(|(k, v)| (k.clone(), number(v))).collect())
                .collect()
        };
        let parse_buckets = |value: &Value| -> Buckets {
            Buckets {
                unit: value["unit"].as_str().unwrap().into(),
                starts_ms: value["startsMs"].as_array().unwrap().iter().map(from_bits).collect(),
                first_ms: (!value["firstMs"].is_null()).then(|| from_bits(&value["firstMs"])),
                now_ms: (!value["nowMs"].is_null()).then(|| from_bits(&value["nowMs"])),
            }
        };
        let parse_metric =
            |value: &Value| -> Metric { if value.as_str().unwrap() == "cost" { Metric::Cost } else { Metric::Tokens } };
        let fmt_for = |metric: Metric| -> fn(f64) -> Result<String, BadReply> {
            match metric {
                Metric::Cost => |v| Ok(format_cost(Some(v))),
                Metric::Tokens => format_tokens,
            }
        };

        let check_state = |tag: &str,
                           chart: &mut ChartState,
                           viewport: ChartViewport,
                           measure: &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
                           want: &Value| {
            chart.ensure_paths(viewport.width, "#3584e4", measure).unwrap();
            let centers: Vec<String> = chart.centers(viewport.width).into_iter().map(fbits).collect();
            let (keys, ends, tops) = chart.end_label_tops(viewport.width, false, measure).unwrap();
            let (fkeys, fends, ftops) = chart.end_label_tops(viewport.width, true, measure).unwrap();
            let end_labels: Vec<Value> = chart
                .end_labels(viewport.width, measure)
                .unwrap()
                .into_iter()
                .map(|l| json!([l.key, l.text, fbits(l.left), fbits(l.top), l.width, fbits(l.height)]))
                .collect();
            let key_entries: Vec<Value> = chart
                .key_entries(viewport.width, measure)
                .unwrap()
                .into_iter()
                .map(|e| json!([e.key, e.name, e.value, fbits(e.left), fbits(e.top), fbits(e.width)]))
                .collect();
            let header_place = chart
                .header_place(viewport.width, measure)
                .unwrap()
                .map(|hp| json!([hp.lines, fbits(hp.left), fbits(hp.top)]));
            let tip = chart.tip.as_ref().map(|t| {
                json!([
                    t.index,
                    t.title,
                    t.rows.iter().map(|(l, v)| json!([l, v])).collect::<Vec<_>>(),
                    fbits(t.total),
                    t.total_text,
                    t.bounds.map(fbits),
                    t.colors,
                ])
            });
            let mut full_labels = Vec::new();
            if !chart.bars.is_empty() {
                let mut indices = vec![0, chart.bars.len() / 2, chart.bars.len() - 1];
                indices.sort_unstable();
                indices.dedup();
                for idx in indices {
                    full_labels.push(json!([idx, chart.full_label(idx).unwrap()]));
                }
            }
            let drawn =
                [[10.0, 5.0, 50.0, 20.0], [chart.left, chart.bottom + 6.0, chart.left + 30.0, chart.bottom + 20.0]];
            let rbox = chart.ring_box(viewport.width, &drawn).map(fbits);
            let hf = chart.height_for(viewport.width, measure).unwrap();
            let mv_h = hf as i32;
            let want_mv: Vec<i32> =
                want["measureV"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap().trunc() as i32).collect();
            assert_eq!(vec![mv_h, mv_h, -1, -1], want_mv, "{tag} measureV");

            let mut got = json!({
                "narrow": chart.narrow,
                "left": fbits(chart.left),
                "right": fbits(chart.right),
                "top": fbits(chart.top),
                "bottom": fbits(chart.bottom),
                "height": fbits(chart.height),
                "heightFor": fbits(hf),
                "measureV": want["measureV"],
                "step": fbits(chart.step),
                "axis": chart.axis,
                "order": chart.order,
                "progress": fbits(chart.progress),
                "hover": chart.hover,
                "label": chart.accessible_label,
                "labelStep": chart.label_step(),
                "dotted": chart.dotted_ends(viewport.width, measure).unwrap(),
                "centers": centers,
                "endTops": [keys, ends.into_iter().map(fbits).collect::<Vec<_>>(), tops.into_iter().map(fbits).collect::<Vec<_>>()],
                "finalEndTops": [fkeys, fends.into_iter().map(fbits).collect::<Vec<_>>(), ftops.into_iter().map(fbits).collect::<Vec<_>>()],
                "endLabels": end_labels,
                "keyEntries": key_entries,
                "headerPlace": header_place,
                "tip": tip,
                "fullLabels": full_labels,
                "ringBox": rbox,
                "pathBuilds": chart.path_builds,
            });
            if want.get("paths").is_some() {
                let paths: Vec<Value> = chart
                    .cached_paths
                    .paths
                    .iter()
                    .map(|p| {
                        let (line, area) = format_series_paths(p);
                        json!([p.key, format!("{}@1", p.color), pack_path(line), pack_path(area)])
                    })
                    .collect();
                let current: Vec<Value> = chart
                    .cached_paths
                    .current
                    .iter()
                    .map(|c| {
                        let (dash, ring, casing) = format_current_plan(c);
                        json!([
                            c.key,
                            format!("{}@1", c.color),
                            pack_path(Some(dash)),
                            pack_path(Some(ring)),
                            pack_path(casing)
                        ])
                    })
                    .collect();
                let first_rings: Vec<Value> = chart
                    .cached_paths
                    .first_rings
                    .iter()
                    .map(|r| {
                        let ring = format!("O {} {} {}", fbits(r.point.0), fbits(r.point.1), fbits(3.0));
                        json!([r.key, format!("{}@1", r.color), pack_path(Some(ring))])
                    })
                    .collect();
                let dots = if chart.cached_paths.dots.is_empty() {
                    Value::Null
                } else {
                    let ops: Vec<String> = chart
                        .cached_paths
                        .dots
                        .iter()
                        .map(|&(x, y)| format!("O {} {} {}", fbits(x), fbits(y), fbits(3.0)))
                        .collect();
                    pack_path(Some(ops.join(";")))
                };
                let obj = got.as_object_mut().unwrap();
                obj.insert("paths".into(), Value::Array(paths));
                obj.insert("current".into(), Value::Array(current));
                obj.insert("firstRings".into(), Value::Array(first_rings));
                obj.insert("dots".into(), dots);
            }
            assert_eq!(got, *want, "{tag}");
        };

        for (index, case) in charts.iter().enumerate() {
            let init = &case["init"];
            let mut chart = ChartState::default();
            let mut viewport = ChartViewport {
                width: init["width"].as_i64().unwrap() as i32,
                height: init["height"].as_i64().unwrap() as i32,
                scale_factor: init["scaleFactor"].as_i64().unwrap() as i32,
            };
            let mut metric = parse_metric(&init["metric"]);
            let mut fmt = fmt_for(metric);
            let mut has_focus = false;

            chart
                .set_text_scale(1.0, ChartViewport { width: 0, height: 0, scale_factor: 1 }, &fmt, &mut measure)
                .unwrap();
            chart.set_text_scale(from_bits(&init["scale"]), viewport, &fmt, &mut measure).unwrap();
            chart.size_allocate(viewport, &fmt, &mut measure).unwrap();
            chart
                .set_data(
                    parse_series(&init["series"]),
                    parse_bars(&init["bars"]),
                    parse_buckets(&init["buckets"]),
                    metric,
                    false,
                    has_focus,
                    viewport,
                    &fmt,
                    &mut measure,
                )
                .unwrap();
            check_state(&format!("chart/{index}/init"), &mut chart, viewport, &mut measure, &init["state"]);

            for (step_idx, step) in case["steps"].as_array().unwrap().iter().enumerate() {
                let tag = format!("chart/{index}/step/{step_idx}");
                match step[0].as_str().unwrap() {
                    "data" => {
                        let anim = step[1].as_bool().unwrap();
                        metric = parse_metric(&step[2]);
                        fmt = fmt_for(metric);
                        chart
                            .set_data(
                                parse_series(&step[3]),
                                parse_bars(&step[4]),
                                parse_buckets(&step[5]),
                                metric,
                                anim,
                                has_focus,
                                viewport,
                                &fmt,
                                &mut measure,
                            )
                            .unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[6]);
                    }
                    "advance" => {
                        chart.advance(from_bits(&step[1]));
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[2]);
                    }
                    "pointer" => {
                        chart
                            .pointer_motion(from_bits(&step[1]), from_bits(&step[2]), viewport, &fmt, &mut measure)
                            .unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[3]);
                    }
                    "leave" => {
                        chart.pointer_leave(viewport, &fmt, &mut measure).unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[1]);
                    }
                    "key" => {
                        let handled =
                            chart.key_step(parse_key(step[1].as_str().unwrap()), viewport, &fmt, &mut measure).unwrap();
                        assert_eq!(handled.is_some(), step[2].as_bool().unwrap(), "{tag} handled");
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[3]);
                    }
                    "focus" => {
                        has_focus = step[1].as_bool().unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[2]);
                    }
                    "focus_leave" => {
                        has_focus = false;
                        chart.focus_leave(viewport, &fmt, &mut measure).unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[1]);
                    }
                    "width" => {
                        viewport.width = step[1].as_i64().unwrap() as i32;
                        chart.size_allocate(viewport, &fmt, &mut measure).unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[2]);
                    }
                    "scale" => {
                        chart.set_text_scale(from_bits(&step[1]), viewport, &fmt, &mut measure).unwrap();
                        chart.size_allocate(viewport, &fmt, &mut measure).unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[2]);
                    }
                    "now" => {
                        let new_now = (!step[1].is_null()).then(|| from_bits(&step[1]));
                        chart.set_now(new_now, viewport, &fmt, &mut measure).unwrap();
                        check_state(&tag, &mut chart, viewport, &mut measure, &step[2]);
                    }
                    other => panic!("unexpected chart step {other}"),
                }
            }
        }
    });
}

/// Port of `UsageLogicChecks.test_month_bucket_labels_and_tooltip_titles_are_english` (chart `full_label` half, `asb_native_logic_test.py:1049`).
#[test]
#[cfg(unix)]
fn month_bucket_labels_and_tooltip_titles_are_english() {
    in_zone("UTC", "month_bucket_labels_and_tooltip_titles_are_english", || {
        let utc = |year: i64, month: i64| js::utc_ms(year, month - 1, 1, 0, 0, 0, 0) as f64;
        let starts = vec![utc(2026, 11), utc(2026, 12), utc(2027, 1), utc(2027, 2)];
        let mut chart = ChartState {
            buckets: Buckets { unit: "month".into(), starts_ms: starts, first_ms: None, now_ms: None },
            ..Default::default()
        };
        let titles: Vec<String> = (0..4).map(|idx| chart.full_label(idx).unwrap()).collect();
        assert_eq!(titles, ["November 2026", "December 2026", "January 2027", "February 2027"]);

        let fixture_path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/activity/usage-sample.json");
        let sample = py::json_loads(&std::fs::read_to_string(fixture_path).unwrap()).unwrap();
        let all_buckets = Buckets::of_reply(sample["all"]["buckets"].as_object().unwrap());
        chart.buckets = all_buckets;
        assert_eq!(chart.full_label(3).unwrap(), "October 2026");
    });
}

/// Port of `UsageLogicChecks.test_week_labels_titles_and_a_partial_first_bucket` (chart `full_label` half, `asb_native_logic_test.py:1063`).
#[test]
#[cfg(unix)]
fn week_labels_titles_and_a_partial_first_bucket() {
    in_zone("UTC", "week_labels_titles_and_a_partial_first_bucket", || {
        let utc = |y: i64, m: i64, d: i64, h: i64| js::utc_ms(y, m - 1, d, h, 0, 0, 0) as f64;
        let mut chart = ChartState {
            buckets: Buckets {
                unit: "week".into(),
                starts_ms: vec![utc(2026, 7, 13, 0), utc(2026, 7, 20, 0), utc(2026, 7, 27, 0)],
                first_ms: Some(utc(2026, 7, 13, 9)),
                now_ms: None,
            },
            ..Default::default()
        };
        let titles: Vec<String> = (0..3).map(|idx| chart.full_label(idx).unwrap()).collect();
        assert_eq!(titles, ["Week of Jul 13", "Week of Jul 20", "Week of Jul 27"]);

        chart.buckets.first_ms = Some(utc(2026, 7, 16, 9));
        assert_eq!(chart.full_label(0).unwrap(), "From Jul 16");

        chart.buckets = Buckets {
            unit: "month".into(),
            starts_ms: vec![utc(2024, 7, 1, 0), utc(2024, 8, 1, 0)],
            first_ms: Some(utc(2024, 7, 16, 9)),
            now_ms: None,
        };
        assert_eq!(chart.full_label(0).unwrap(), "From Jul 16, 2024");
    });
}

/// Direct checks for `UsageRowLayout` inventory numbers (BUS-094, BUS-095, BUS-097, BUS-098, BUS-099) and `UsageChart` step boundaries (BUS-175).
#[test]
fn inventory_boundary_checks() {
    let base = RowWidthsInput {
        small: false,
        scale: 1.0,
        slot_natural: 16.0,
        value_width: 60.0,
        share_zeros_width: 42.0,
        share_natural: 36.0,
    };
    let p = row_widths(&base, 1000.0);
    assert_eq!(
        (
            p.slot.x,
            p.name.x,
            p.name.width,
            p.bar.x,
            p.bar.width,
            p.value.x,
            p.share.x,
            p.share.width,
            p.state.x,
            p.state.width
        ),
        (0.0, 22.0, 622.0, 658.0, 200.0, 874.0, 958.0, 42.0, 22.0, 836.0)
    );
    let p524 = row_widths(&base, 524.0);
    assert_eq!((p524.name.width, p524.bar.width, p524.state.width), (146.0, 200.0, 360.0));
    let p340 = row_widths(&base, 340.0);
    assert_eq!((p340.name.width, p340.bar.width), (72.0, 90.0));
    let p250 = row_widths(&base, 250.0);
    assert_eq!(
        (p250.name.width, p250.bar.x, p250.bar.width, p250.value.x, p250.share.x),
        (72.0, 108.0, 24.0, 140.0, 208.0)
    );
    let p200 = row_widths(&base, 200.0);
    assert_eq!((p200.name.width, p200.value.x, p200.share.x), (22.0, 90.0, 158.0));

    let small = RowWidthsInput { small: true, ..base };
    let p332 = row_widths(&small, 332.0);
    assert_eq!((p332.bar.x, p332.bar.width, p332.value.x, p332.share.x), (102.0, 88.0, 206.0, 290.0));

    let mut chart = ChartState::default();
    for (unit, counts, want) in [
        ("day", [7, 8, 31, 32], [1, 5, 5, 15]),
        ("week", [8, 9, 52, 53], [1, 4, 4, 8]),
        ("month", [12, 13, 36, 37], [1, 3, 3, 12]),
    ] {
        chart.buckets.unit = unit.into();
        for (count, expected) in counts.into_iter().zip(want) {
            chart.bars = vec![HashMap::new(); count];
            assert_eq!(chart.label_step(), expected, "{unit}/{count}");
        }
    }
    chart.buckets.unit = "hour".into();
    chart.bars = vec![HashMap::new(); 24];
    assert_eq!(chart.label_step(), 3);
}

/// Bad inputs (`header_prefix`, `full_label`, `tip_box`, `usage_axis`, fallible formatter) return `BadReply` and never panic.
#[test]
fn chart_errors_and_partial_state_stay_safe() {
    assert_eq!(header_prefix("decade").unwrap_err().to_string(), "KeyError: 'decade'");

    let mut measure = |text: &str, _size: f64, _weight: ChartWeight, _mono: bool| ChartTextSize {
        width: (text.chars().count() as i32) * 7,
        height: 14,
    };
    let viewport = ChartViewport { width: 800, height: 220, scale_factor: 1 };
    let cost_fmt = |v: f64| Ok(format_cost(Some(v)));
    let tokens_fmt = format_tokens;

    let mut chart = ChartState::default();
    chart.set_text_scale(1.0, viewport, &cost_fmt, &mut measure).unwrap();
    let series_a = vec![ChartSeries { id: "a".into(), label: "A".into(), color: "#d97757".into() }];
    let bars_a = vec![
        HashMap::from([("a".into(), Number::Float(10.0))]),
        HashMap::from([("a".into(), Number::Float(20.0))]),
        HashMap::from([("a".into(), Number::Float(30.0))]),
    ];
    let buckets_a = Buckets {
        unit: "day".into(),
        starts_ms: vec![1_783_900_800_000.0, 1_783_987_200_000.0, 1_784_073_600_000.0],
        first_ms: None,
        now_ms: None,
    };
    chart
        .set_data(series_a, bars_a, buckets_a.clone(), Metric::Cost, false, false, viewport, &cost_fmt, &mut measure)
        .unwrap();
    chart.set_hover(Some(2), viewport, &cost_fmt, &mut measure).unwrap();
    assert_eq!(chart.hover, Some(2));
    assert_eq!(chart.full_label(5).unwrap_err().to_string(), "IndexError: list index out of range");
    assert_eq!(
        chart.tip_box(5, viewport, &cost_fmt, &mut measure).unwrap_err().to_string(),
        "IndexError: list index out of range"
    );

    // Save state that must stay old when `usage_axis` fails mid-`set_data` (matching Python).
    let old_step = chart.step;
    let old_axis = chart.axis.clone();
    let old_targets = chart.targets.clone();
    let old_starts = chart.starts.clone();
    let old_order = chart.order.clone();

    let series_b = vec![ChartSeries { id: "b".into(), label: "B".into(), color: "#4f8fe0".into() }];
    let bad_bars = vec![HashMap::from([("b".into(), Number::Float(f64::INFINITY))])];
    let bad_buckets =
        Buckets { unit: "day".into(), starts_ms: vec![1_783_900_800_000.0], first_ms: None, now_ms: None };
    let err = chart
        .set_data(
            series_b.clone(),
            bad_bars,
            bad_buckets.clone(),
            Metric::Tokens,
            false,
            true,
            viewport,
            &tokens_fmt,
            &mut measure,
        )
        .unwrap_err()
        .to_string();
    assert!(err.contains("OverflowError") || err.contains("ValueError"), "unexpected error: {err}");

    // Partial state matches Python: series, bars, buckets, sums updated; step, axis, targets, starts, order, hover stay old.
    assert_eq!(chart.series, series_b);
    assert_eq!(chart.bars.len(), 1);
    assert_eq!(chart.buckets, bad_buckets);
    assert_eq!(chart.sums.len(), 1);
    assert!(chart.sums[0].float().is_infinite());
    assert_eq!(chart.step, old_step);
    assert_eq!(chart.axis, old_axis);
    assert_eq!(chart.targets, old_targets);
    assert_eq!(chart.starts, old_starts);
    assert_eq!(chart.order, old_order);
    assert_eq!(chart.hover, Some(2));

    // Next draw geometry, hover, and a second valid set_data stay safe and never panic.
    chart.ensure_paths(viewport.width, "#3584e4", &mut measure).unwrap();
    assert_eq!(
        chart.tip_box(2, viewport, &tokens_fmt, &mut measure).unwrap_err().to_string(),
        "IndexError: list index out of range"
    );
    assert!(chart.tip_box(0, viewport, &tokens_fmt, &mut measure).is_err());
    chart.set_hover(None, viewport, &tokens_fmt, &mut measure).unwrap();

    // Unknown unit in header returns KeyError instead of silent empty prefix.
    chart.buckets.unit = "decade".into();
    assert_eq!(chart.header().unwrap_err().to_string(), "KeyError: 'decade'");

    // Fallible formatter error in measure_insets propagates cleanly.
    let failing_fmt = |_: f64| format_tokens(f64::INFINITY);
    let good_bars = vec![
        HashMap::from([("b".into(), Number::Float(5.0))]),
        HashMap::from([("b".into(), Number::Float(15.0))]),
        HashMap::from([("b".into(), Number::Float(25.0))]),
    ];
    let fmt_err = chart
        .set_data(
            series_b.clone(),
            good_bars.clone(),
            buckets_a.clone(),
            Metric::Cost,
            false,
            false,
            viewport,
            &failing_fmt,
            &mut measure,
        )
        .unwrap_err()
        .to_string();
    assert!(fmt_err.contains("OverflowError") || fmt_err.contains("ValueError"), "unexpected error: {fmt_err}");

    // Full recovery on valid set_data.
    chart
        .set_data(series_b, good_bars, buckets_a, Metric::Cost, false, false, viewport, &cost_fmt, &mut measure)
        .unwrap();
    assert_eq!(chart.progress, 1.0);
    assert_eq!(chart.order, ["b"]);
    chart.ensure_paths(viewport.width, "#3584e4", &mut measure).unwrap();
}
