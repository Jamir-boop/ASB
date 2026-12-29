//! Each result of `fixtures/make-board-activity.py`.

use std::collections::{BTreeSet, HashSet};

use asb_board::logic::activity_text::{ActivityPalette, activity_palette};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::curve::{self, Point};
use asb_board::logic::messages::labels::{
    Emphasis, LabelPlaces, LabelTable, LabelText, PIN_RING, PinTexts, label_place, pin_circles, place_labels,
    seat_label_offset, seat_label_text,
};
use asb_board::logic::messages::table::{
    Rect, TableGeometry, offline_dashes, segment_inside, status_chord_width, table_chords, table_geometry,
};
use asb_board::logic::messages::threads::{
    Thread, message_block, message_reason_tip, message_status_label, message_status_word, message_thread,
};
use asb_board::logic::messages::{
    MESSAGE_SEATS, Message, MessagesReply, MessagesView, Pair, Status, buckets, message_app, message_arrivals,
    message_reply_key, messages_view, status_colors, unlisted_tip,
};
use asb_board::logic::row::{BadReply, Row};
use asb_board::logic::usage::number::{self, Number};
use asb_board::logic::usage::{self, Amount, Metric, UsageReply, UsageView, ValueCell};
use asb_board::logic::{backup, colors, py};
use serde_json::{Value, json};

use super::{in_own_process, row};

/// `NOW` of the generator
const NOW: f64 = 1_793_554_200_000.0;

/// Two results are equal: a number has the same value, also in its last digit.
fn check(path: &str, got: &Value, want: &Value) {
    let is_equal = match (got, want) {
        (Value::Array(got), Value::Array(want)) => {
            assert_eq!(got.len(), want.len(), "{path}: the length of {got:?} and {want:?}");
            got.iter()
                .zip(want)
                .enumerate()
                .for_each(|(index, (got, want))| check(&format!("{path}/{index}"), got, want));
            true
        }
        (Value::Object(got), Value::Object(want)) => {
            let names = |row: &Row| row.keys().cloned().collect::<BTreeSet<_>>();
            assert_eq!(names(got), names(want), "{path}");
            got.iter().for_each(|(key, got)| check(&format!("{path}/{key}"), got, &want[key]));
            true
        }
        (Value::Number(got), Value::Number(want)) => got.as_f64() == want.as_f64(),
        _ => got == want,
    };
    assert!(is_equal, "{path}: {got} is not {want}");
}

fn oracle(name: &str) -> Vec<Value> {
    let file = std::env::var("ASB_BOARD_ACTIVITY")
        .unwrap_or_else(|_| concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-activity.json").into());
    let all = py::json_loads(&std::fs::read_to_string(file).unwrap()).unwrap();
    all[name].as_array().unwrap().clone()
}

/// Runs a check for each case in a process with the time zone of the file.
fn cases(test: &str, names: &[&str], run: impl Fn(&str, &Value)) {
    if in_own_process(&format!("activity::oracle::{test}"), &[("TZ", "America/New_York")]).is_err() {
        return;
    }
    for name in names {
        let cases = oracle(name);
        assert!(!cases.is_empty());
        cases.iter().enumerate().for_each(|(index, case)| run(&format!("{name}/{index}"), case));
    }
}

fn number(value: &Value) -> f64 {
    py::float_of(value).unwrap()
}

fn numbers(value: &Value) -> Vec<f64> {
    value.as_array().unwrap().iter().map(number).collect()
}

fn point(value: &Value) -> Point {
    (number(&value[0]), number(&value[1]))
}

fn points(value: &Value) -> Vec<Point> {
    value.as_array().unwrap().iter().map(point).collect()
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().unwrap().iter().map(|item| text(item).into()).collect()
}

fn count(value: &Value) -> usize {
    value.as_u64().unwrap() as usize
}

fn rect(value: &Value) -> Rect {
    let [left, top, right, bottom] = numbers(value)[..] else { panic!("{value}") };
    Rect { left, top, right, bottom }
}

/// The last item of a case is the result.
fn check_last(path: &str, case: &Value, got: Value) {
    check(path, &got, case.as_array().unwrap().last().unwrap());
}

#[test]
fn numbers_and_curves() {
    let names = [
        "hypot",
        "sum",
        "sums",
        "ratios",
        "curves",
        "easing",
        "smooth",
        "inside",
        "labelOffset",
        "labelText",
        "chordWidth",
    ];
    cases("numbers_and_curves", &names, |path, case| match path.split('/').next().unwrap() {
        "hypot" => check_last(path, case, json!(curve::hypot(&numbers(&case[0])))),
        "sum" => check_last(path, case, json!(curve::sum(numbers(&case[0])))),
        "sums" => {
            let got = number::sum(case[0].as_array().unwrap().iter().map(|item| Number::of(item).unwrap()));
            check_last(path, case, value(got));
            assert_eq!(matches!(got, Number::Int(_)), py::is_int(&case[1]), "{path}");
        }
        "ratios" => {
            let [a, b] = [0, 1].map(|index| Number::of(&case[index]).unwrap());
            check_last(path, case, json!(a.ratio(b)));
        }
        "curves" => {
            let [start, control, end] = points(&case[0])[..] else { panic!("{case}") };
            let table = curve::curve_table(start, control, end);
            check(path, &json!(table.length()), &case[1]);
            for item in case[2].as_array().unwrap() {
                check_last(path, item, json!(curve::curve_point(&table, number(&item[0]))));
            }
            for item in case[3].as_array().unwrap() {
                let (x, y) = point(&item[0]);
                check_last(path, item, json!(curve::curve_distance(&table, x, y)));
            }
        }
        "easing" => {
            let x = number(&case[0]);
            check(path, &json!([x, curve::ease_flight(x), curve::ease_bars(x)]), case);
        }
        "smooth" => {
            let line = points(&case[0]);
            check(path, &json!([line, curve::monotone_tangents(&line), curve::smooth_curve(&line)]), case);
        }
        "inside" => check_last(path, case, json!(segment_inside(point(&case[0]), point(&case[1]), &rect(&case[2])))),
        "labelOffset" => {
            let [angle, half, scale, _] = numbers(case)[..] else { panic!("{case}") };
            check_last(path, case, json!(seat_label_offset(angle, half, scale)));
        }
        "labelText" => check_last(path, case, json!(seat_label_text(text(&case[0])))),
        _ => check_last(path, case, json!(status_chord_width(count(&case[0]), count(&case[1])))),
    });
}

fn palette(value: &Value) -> ActivityPalette {
    let color = |key: &str| text(&value[key]).to_owned();
    let theme = ThemeColors {
        background: color("win"),
        text: color("text"),
        accent: color("accent"),
        muted: color("dim"),
        divider: color("win"),
    };
    ActivityPalette { warn: color("warn"), bad: color("bad"), ..activity_palette(&theme) }
}

#[test]
fn colors() {
    cases("colors", &["oklab", "oklch", "marks", "statusColors", "ramp"], |path, case| {
        match path.split('/').next().unwrap() {
            "oklab" => check_last(path, case, json!(colors::oklab(text(&case[0])))),
            "oklch" => {
                check_last(
                    path,
                    case,
                    json!(colors::oklch_color(number(&case[0]), number(&case[1]), number(&case[2]))),
                );
            }
            "marks" => {
                let (win, ink, hue, fills) = (text(&case[0]), text(&case[1]), text(&case[2]), texts(&case[3]));
                let fills: Vec<&str> = fills.iter().map(String::as_str).collect();
                let got = json!([
                    win,
                    ink,
                    hue,
                    fills,
                    status_colors::chord_gray(win, ink, &fills),
                    status_colors::dim_mark(win, hue, &fills),
                    status_colors::offline_band_color(win, hue),
                    status_colors::offline_ring_color(win, ink, hue)
                ]);
                check(path, &got, case);
            }
            "statusColors" => {
                let (looks, surface, hue) = (palette(&case[0]), text(&case[1]), text(&case[2]));
                let each = |color: &dyn Fn(Status) -> String| json!(Status::ALL.map(color));
                check(path, &each(&|status| status_colors::message_status_color(&looks, status)), &case[3]);
                check(path, &each(&|status| status_colors::message_status_text_color(&looks, status)), &case[4]);
                check(path, &each(&|status| status_colors::status_text_on(&looks, status, surface)), &case[5]);
                check(path, &json!(status_colors::message_block_surface(&looks, hue)), &case[6]);
            }
            _ => check_last(path, case, json!(usage::usage_token_ramp(text(&case[0]), text(&case[1])))),
        }
    });
}

fn pair_value(pair: &Pair) -> Value {
    let (sums, bad) =
        ((pair.total, pair.forward, pair.back), (pair.not_sent, pair.not_sent_forward, pair.not_sent_back));
    json!([pair.key.0, pair.key.1, sums.0, sums.1, sums.2, bad.0, bad.1, bad.2, pair.by_status, pair.last_ms])
}

fn view_value(view: &MessagesView) -> Value {
    let pairs = |pairs: &[Pair]| pairs.iter().map(pair_value).collect::<Vec<_>>();
    let seats: Row = view
        .seats
        .iter()
        .map(|(id, seat)| {
            (id.clone(), json!([seat.title, seat.labels, message_app(Some(seat)), unlisted_tip(&seat.labels)]))
        })
        .collect();
    let counts: Row = view.counts.iter().map(|(id, count)| (id.clone(), json!([count.sent, count.received]))).collect();
    json!({
        "busiest": pairs(&view.busiest),
        "total": view.total,
        "by": view.by_status,
        "seats": seats,
        "circle": view.circle,
        "counts": counts,
        "pairs": pairs(&view.pairs),
        "apps": view.apps,
        "matrix": view.matrix,
        "appPairs": view.app_pairs,
        "machineRows": view.machine_rows.iter().map(|row| json!([row.ids, row.label, row.count])).collect::<Vec<_>>(),
        "activity": view.activity,
        "seated": view.seated,
        "active": view.active,
        "recent": view.recent.iter().map(|record| &record.id).collect::<Vec<_>>(),
    })
}

fn thread(kind: &Value, key: &Value) -> Thread {
    match text(kind) {
        "all" => Thread::All,
        "status" => Thread::Status(Status::of(text(key))),
        "session" => Thread::Session(text(key).into()),
        "pair" => Thread::Pair((text(&key[0]).into(), text(&key[1]).into())),
        _ => Thread::Time(number(&key[0]), number(&key[1])),
    }
}

#[test]
fn messages() {
    cases("messages", &["messages"], |path, case| {
        // The case has the time of `now` for the threads and the buckets.
        let reply = MessagesReply::read(row(&case["reply"])).unwrap();
        let view = messages_view(&reply, &texts(&case["selected"]), count(&case["limit"]));
        check(path, &view_value(&view), &case["view"]);
        let Some(threads) = case["threads"].as_array() else { return };
        for item in threads {
            let thread = thread(&item[0], &item[1]);
            let header = message_thread(&reply.messages, &view.seats, &thread, Some(NOW)).unwrap();
            let blocks = item[5].as_array().unwrap().iter().map(|block| {
                let record = &reply.messages[count(&block[0])];
                let (is_left, name) = message_block(&thread, record, &view.seats);
                json!([block[0], is_left, name, message_status_word(&thread, record, &view.seats, &view.machines)])
            });
            let got = json!([item[0], item[1], header.route, header.counts, header.total, blocks.collect::<Vec<_>>()]);
            check(&format!("{path}/threads"), &got, item);
        }
        let shown = buckets::message_buckets(&reply);
        let last = shown.len() - 1;
        let shown = shown.into_iter().enumerate().map(|(index, bucket)| {
            let (unit, partial) = (reply.unit.as_str(), index == last);
            json!([
                bucket.start_ms,
                bucket.count,
                bucket.not_sent,
                buckets::message_bucket_tip(bucket, unit, partial).unwrap(),
                buckets::message_bucket_readout(bucket, unit, partial).unwrap(),
                buckets::message_bucket_name(bucket.start_ms, unit, NOW).unwrap()
            ])
        });
        check(&format!("{path}/buckets"), &json!(shown.collect::<Vec<_>>()), &case["buckets"]);
        check(&format!("{path}/end"), &json!(buckets::message_bucket_end(&reply).unwrap()), &case["end"]);
        check(&format!("{path}/partial"), &json!(buckets::message_bucket_partial(&reply).unwrap()), &case["partial"]);
        let statuses = reply.messages.iter().take(8).map(|record| {
            json!([message_status_label(record, &view.seats, &view.machines), message_reason_tip(&record.reason)])
        });
        check(&format!("{path}/statuses"), &json!(statuses.collect::<Vec<_>>()), &case["statuses"]);
        let mut later = reply.clone();
        later.messages.drain(..later.messages.len().min(3));
        later.messages.extend(
            Message::read_all(row(&json!({ "messages": case["laterMessages"] })))
                .unwrap()
                .into_iter()
                .filter(|record| record.id.starts_with("new")),
        );
        let arrivals: Vec<&String> = message_arrivals(Some(&reply), &later).iter().map(|record| &record.id).collect();
        check(&format!("{path}/arrivals"), &json!(arrivals), &case["arrivals"]);
    });
}

#[test]
fn far_messages() {
    cases("far_messages", &["farMessages"], |path, case| {
        let view = messages_view(&MessagesReply::read(row(&case[0])).unwrap(), &[], MESSAGE_SEATS);
        check(path, &json!([case[0], view.activity, view.seated, view.active]), case);
    });
}

#[test]
fn message_texts_and_bad_replies() {
    let names = ["brokenMessages", "bucketEnds", "timeNames", "brokenUsage"];
    cases("message_texts_and_bad_replies", &names, |path, case| match path.split('/').next().unwrap() {
        "brokenMessages" => check_error(path, MessagesReply::read(row(&case[0])).map(drop), &case[1]),
        "brokenUsage" => {
            let machines_on = ["m".to_owned()].into();
            let view = UsageReply::read(row(&case[0]))
                .and_then(|reply| usage::usage_view(&reply, &machines_on, Metric::Cost).map(drop));
            check_error(path, view, &case[1]);
        }
        "bucketEnds" => {
            let reply = MessagesReply {
                unit: text(&case[0]).into(),
                starts: vec![number(&case[1])],
                ..MessagesReply::default()
            };
            check_last(path, case, json!(buckets::message_bucket_end(&reply).unwrap()));
        }
        _ => {
            let times = (number(&case[0]), number(&case[1]));
            let got = buckets::message_time_name(times, case[2].as_f64(), case[3].as_bool().unwrap()).unwrap();
            check_last(path, case, json!(got));
        }
    });
}

/// `null` is a `TypeError` of the baseline: its text has the types of Python.
fn check_error(path: &str, got: Result<(), impl std::fmt::Display>, want: &Value) {
    let got = got.unwrap_err().to_string();
    assert!(want.as_str().is_none_or(|want| want == got), "{path}: {got} is not {want}");
}

#[test]
fn reply_keys() {
    if in_own_process("activity::oracle::reply_keys", &[("TZ", "America/New_York")]).is_err() {
        return;
    }
    let case = oracle("replyKeys");
    let base = row(&case[0]);
    for item in case[1].as_array().unwrap() {
        let mut changed = base.clone();
        changed.extend(row(&item[0]).clone());
        assert_eq!(
            json!(message_reply_key(base).unwrap() == message_reply_key(&changed).unwrap()),
            item[1],
            "{}",
            item[0]
        );
    }
}

fn pins(value: &Value) -> Vec<PinTexts> {
    let text = |size: &Value| {
        let (width, height) = point(size);
        LabelText { width, height, ink: Rect { left: 1.0, top: 3.0, right: width - 1.0, bottom: height - 3.0 } }
    };
    let pin = |pin: &Value| PinTexts {
        texts: pin[0].as_array().unwrap().iter().map(text).collect(),
        whole: count(&pin[1]),
        late: count(&pin[2]),
    };
    value.as_array().unwrap().iter().map(pin).collect()
}

fn geometry_value(geometry: &TableGeometry) -> Value {
    let TableGeometry { size, cx, cy, outer, inner, seat_radius, disc_radius, slot, .. } = geometry;
    json!([size, cx, cy, outer, inner, seat_radius, disc_radius, slot])
}

fn indexes(value: &Value) -> Vec<usize> {
    value.as_array().unwrap().iter().map(count).collect()
}

fn check_labels(path: &str, table: &LabelTable, case: &Value, previous: &LabelPlaces) -> LabelPlaces {
    let mut obstacles = table.obstacles.to_vec();
    let key = case["key"].as_array().map(|_| rect(&case["key"]));
    obstacles.extend(key);
    let table = LabelTable { obstacles: &obstacles, ..*table };
    let set = |key: &str| indexes(&case[key]).into_iter().collect::<HashSet<_>>();
    let emphasis = Emphasis {
        chosen: indexes(&case["chosen"]),
        open_chords: set("openChords"),
        open_seats: set("openSeats"),
        focus: case["focus"].as_u64().map(|seat| seat as usize),
        chord_focus: case["chordFocus"].as_u64().map(|chord| chord as usize),
    };
    let keeps = case["preserve"] == json!(true);
    let previous: Vec<Option<(usize, usize)>> =
        previous.labels.iter().map(|label| label.filter(|_| keeps).map(|label| (label.text, label.place))).collect();
    let places = place_labels(&table, &emphasis, &previous);
    let labels: Vec<Value> =
        places.labels.iter().map(|label| json!(label.map(|label| (label.text, label.place, label.ring)))).collect();
    check(&format!("{path}/labels"), &json!(labels), &case["labels"]);
    check(&format!("{path}/order"), &json!(places.order), &case["order"]);
    let boxes = places.order.iter().filter_map(|seat| places.labels[*seat]).take(3).map(|label| label.area);
    let boxes: Vec<_> = boxes.map(|area| (area.left, area.top, area.right, area.bottom)).collect();
    check(&format!("{path}/boxes"), &json!(boxes), &case["boxes"]);
    check(&format!("{path}/keyShown"), &json!(key.is_some_and(|key| !places.covers(&key))), &case["keyShown"]);
    places
}

#[test]
fn round_tables() {
    cases("round_tables", &["tables"], |path, item| {
        let reply = MessagesReply::read(row(&item["reply"])).unwrap();
        let view = messages_view(&reply, &[], count(&item["count"]));
        assert_eq!(view.seated.len(), count(&item["count"]));
        for (index, case) in item["cases"].as_array().unwrap().iter().enumerate() {
            let path = format!("{path}/cases/{index}");
            let (size, scale) = ((number(&case["width"]), number(&case["height"])), number(&case["scale"]));
            let shrink = number(&case["shrink"]);
            let geometry = table_geometry(size, &view.seated, &view.seats, &view.machines, shrink, scale);
            check(&format!("{path}/geometry"), &geometry_value(&geometry), &case["geometry"]);
            let arcs = geometry.machines.iter().map(|(id, arc)| json!([id, arc.start, arc.end, arc.middle]));
            check(&format!("{path}/arcs"), &json!(arcs.collect::<Vec<_>>()), &case["arcs"]);
            check(&format!("{path}/angles"), &json!(geometry.angles), &case["angles"]);
            let dashes = |(_, arc): &(String, _)| offline_dashes(&geometry, *arc).into_iter().step_by(7).collect();
            let dashes: Vec<Vec<(f64, f64)>> = geometry.machines.iter().map(dashes).collect();
            check(&format!("{path}/dashes"), &json!(dashes), &case["dashes"]);
            let chords = table_chords(&geometry, &view.seats, &view.pairs, scale);
            let chord_values = chords.iter().map(|chord| {
                let fails = chord.fails.iter().map(|points| json!([points.len(), points[0], points.last()]));
                let (length, fails) = (chord.table.length(), fails.collect::<Vec<_>>());
                let (a, b) = chord.seats;
                json!([
                    a,
                    b,
                    chord.points[1],
                    length,
                    chord.bad,
                    chord.width,
                    chord.trim,
                    chord.end_width,
                    chord.ends,
                    fails
                ])
            });
            check(&format!("{path}/chords"), &json!(chord_values.collect::<Vec<_>>()), &case["chords"]);

            let pins = pins(&case["pins"]);
            let obstacles: Vec<Rect> = case["obstacles"].as_array().unwrap().iter().map(rect).collect();
            let messages = |id: &String| (view.counts[id].sent + view.counts[id].received, view.activity[id]);
            let messages: Vec<(usize, f64)> = view.seated.iter().map(messages).collect();
            let table = LabelTable {
                geometry: &geometry,
                scale,
                pins: &pins,
                chords: &chords,
                obstacles: &obstacles,
                messages: &messages,
            };
            let mut places = LabelPlaces::default();
            for (number, pass) in case["passes"].as_array().unwrap().iter().enumerate() {
                places = check_labels(&format!("{path}/passes/{number}"), &table, pass, &places);
            }
        }
    });
}

#[test]
fn the_nine_places_of_a_label_stand_around_its_pin() {
    let (width, height) = (60.0, 16.0);
    let size = LabelText { width, height, ..LabelText::default() };
    let geometry =
        TableGeometry { cx: 300.0, cy: 300.0, seat_radius: 140.0, angles: vec![0.0], ..TableGeometry::default() };
    let circles = pin_circles(&geometry);
    assert_eq!((circles[0].x, circles[0].y, circles[0].radius), (440.0, 300.0, 16.0 + PIN_RING));
    let place = |place| label_place(&geometry, 0.0, &size, place, 1.0, PIN_RING);
    let side = 30.0 * 0.5f64.sqrt();
    let expected = [
        (440.0 - 50.0 - 11.0 - 30.0, 292.0),
        (410.0, 330.0),
        (410.0, 254.0),
        (350.0, 292.0),
        (470.0, 292.0),
        (440.0 + side, 300.0 + side),
        (380.0 - side, 300.0 + side),
        (440.0 + side, 284.0 - side),
        (380.0 - side, 284.0 - side),
    ];
    for (index, (x, y)) in expected.into_iter().enumerate() {
        let got = place(index);
        assert!((got.0 - x).abs() < 1e-9 && (got.1 - y).abs() < 1e-9, "{index}: {got:?}");
    }
}

/// The number in the form of [`py::json_loads`]
fn value(number: Number) -> Value {
    match number {
        Number::Int(whole) => py::json_loads(&whole.to_string()).unwrap(),
        Number::Float(float) => json_float(float),
    }
}

/// `json!` makes `null` of a number that is not finite.
fn json_float(value: f64) -> Value {
    let special = if value.is_nan() {
        "NaN"
    } else if value > 0.0 {
        "Infinity"
    } else {
        "-Infinity"
    };
    if value.is_finite() { json!(value) } else { py::json_loads(special).unwrap() }
}

/// The result, or the `error` of the generator when both have one
fn result_value<T: Into<Value>>(path: &str, got: Result<T, BadReply>, want: &Value) -> Value {
    got.map_or_else(
        |error| {
            assert!(want.is_object(), "{path}: {error} is not {want}");
            check_error(path, Err(error), &want["error"]);
            want.clone()
        },
        Into::into,
    )
}

fn bar_value(bar: impl IntoIterator<Item = (impl ToString, Number)>) -> Value {
    bar.into_iter().map(|(key, number)| (key.to_string(), value(number))).collect::<Row>().into()
}

fn amount_values(amount: &Amount) -> [Value; 4] {
    [value(amount.cost), value(amount.tokens), json!(amount.is_priced), value(amount.unpriced_tokens)]
}

fn row_value(start: Vec<Value>, amount: &Amount, end: Vec<Value>, cell: Value) -> Value {
    Value::Array([start, amount_values(amount).into(), end, vec![cell]].concat())
}

fn usage_value(path: &str, view: &UsageView, reply: &UsageReply, shown: usize, want: &Value) -> Value {
    let metric = view.metric;
    let cell = |kind: &str, index: usize, cell: Result<ValueCell, BadReply>| {
        let want = want[kind][index].as_array().and_then(|row| row.last()).unwrap_or(&Value::Null);
        result_value(&format!("{path}/{kind}/{index}"), cell.map(|(shown, tip)| json!([shown, tip])), want)
    };
    let apps = ["codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode", ""];
    let machines = view.machines.iter().enumerate().map(|(index, row)| {
        let apps = apps.map(|app| value(row.app(app).value(metric)));
        let end = vec![json!(apps), value(row.value), json_float(row.share)];
        let start = vec![json!(row.id), json!(row.hue), json!(row.state)];
        row_value(start, &row.amount, end, cell("machines", index, usage::usage_machine_value(row, view)))
    });
    let app_rows = view.apps.iter().enumerate().map(|(index, row)| {
        let end = vec![value(row.value), json_float(row.share)];
        let cell = cell("apps", index, usage::usage_app_value(&row.amount, metric));
        row_value(vec![json!(row.id), json!(row.label)], &row.amount, end, cell)
    });
    let makers = view.makers.iter().map(|row| {
        json!([
            row.id,
            value(row.cost),
            value(row.tokens),
            row.is_priced,
            row.value.map(value),
            row.share.map(json_float)
        ])
    });
    let models = view.models.iter().map(|row| {
        let numbers = (row.cost.map(value), value(row.tokens), row.value.map(value));
        json!([row.model, row.app, row.machines, numbers.0, numbers.1, numbers.2, row.share.map(json_float)])
    });
    let arcs = usage::usage_round_arcs(view);
    let arcs = arcs.iter().map(|arc| {
        let id = arc.app.map_or(arc.machine.clone(), |app| format!("{}/{app}", arc.machine));
        let (start, end) = (json_float(arc.start), json_float(arc.end));
        json!([id, arc.label, value(arc.value), arc.inner, arc.outer, start, end, arc.color])
    });
    let sessions = usage::usage_sessions(reply, view, metric, shown).unwrap().map(|(rows, other)| {
        let rows = rows.iter().map(|row| {
            json!([
                row.id,
                row.app,
                row.title,
                row.machine,
                value(row.value),
                value(row.cost),
                value(row.tokens),
                row.is_unpriced,
                json_float(row.share)
            ])
        });
        let other = other.map(|row| {
            json!([
                row.label,
                row.tip,
                value(row.value),
                value(row.cost),
                value(row.tokens),
                json_float(row.share),
                row.next
            ])
        });
        json!([rows.collect::<Vec<_>>(), other])
    });
    json!({
        "cost": value(view.cost),
        "tokens": value(view.tokens),
        "total": value(view.total),
        "savings": value(view.savings),
        "unpriced": value(view.unpriced_tokens),
        "unpricedModels": view.unpriced_models,
        "machines": machines.collect::<Vec<_>>(),
        "apps": app_rows.collect::<Vec<_>>(),
        "makers": makers.collect::<Vec<_>>(),
        "models": models.collect::<Vec<_>>(),
        "parts": view.parts.map(value),
        "costParts": view.cost_parts.map(value),
        "bars": view.bars.iter().map(|bar| json!([bar_value(bar.apps.clone()), bar_value(bar.machines.clone())])).collect::<Vec<_>>(),
        "arcs": arcs.collect::<Vec<_>>(),
        "notes": [
            usage::usage_ring_note(view, true, 2, 3),
            usage::usage_ring_note(view, false, 3, 3),
            usage::usage_cost_basis(view),
            result_value(path, usage::usage_unpriced_note(view), &want["notes"][3])
        ],
        "sessions": sessions,
    })
}

#[test]
fn usage_views() {
    cases("usage_views", &["usage", "largeUsage"], |path, case| {
        let reply = UsageReply::read(row(&case["reply"])).unwrap();
        let machines_on: BTreeSet<String> = texts(&case["on"]).into_iter().collect();
        for (index, metric) in [Metric::Cost, Metric::Tokens].into_iter().enumerate() {
            let view = usage::usage_view(&reply, &machines_on, metric).unwrap();
            let (path, want) = (format!("{path}/views/{index}"), &case["views"][index]);
            check(&path, &usage_value(&path, &view, &reply, count(&case["shown"]), want), want);
        }
    });
}

#[test]
fn usage_with_no_session() {
    cases("usage_with_no_session", &["usageRests"], |path, case| {
        let reply = UsageReply::read(row(&case[0])).unwrap();
        let machines_on = ["m0", "m1"].map(str::to_owned).into();
        let rests = [Metric::Cost, Metric::Tokens].map(|metric| {
            let view = usage::usage_view(&reply, &machines_on, metric).unwrap();
            let (_, other) = usage::usage_sessions(&reply, &view, metric, usage::USAGE_SESSION_ROWS).unwrap().unwrap();
            other.map(|row| json!([row.label, value(row.value), value(row.cost), value(row.tokens), row.share]))
        });
        check_last(path, case, json!(rests));
    });
}

#[test]
fn usage_with_a_number_that_is_null() {
    cases("usage_with_a_number_that_is_null", &["nullUsage"], |path, case| {
        let reply = UsageReply::read(row(&case[0])).unwrap();
        let machines_on: BTreeSet<String> = texts(&case[1]).into_iter().collect();
        let metric = if case[2] == "cost" { Metric::Cost } else { Metric::Tokens };
        let view = usage::usage_view(&reply, &machines_on, metric);
        let section = view.clone().map(|view| usage::usage_sessions(&reply, &view, metric, usage::USAGE_SESSION_ROWS));
        check(path, &result_value(path, view.map(|view| value(view.total)), &case[3]), &case[3]);
        let section = section.map_or(Value::Null, |section| {
            let section =
                section.map(|section| section.map(|(rows, other)| json!([rows.len(), other.map(|row| row.tip)])));
            result_value(path, section, &case[4])
        });
        check(path, &section, &case[4]);
    });
}

#[test]
fn usage_texts() {
    let names = ["axis", "endLabels", "facts", "prices", "scans", "toggles"];
    cases("usage_texts", &names, |path, case| match path.split('/').next().unwrap() {
        "axis" => {
            let largest = number(&case[0]);
            for (metric, want) in [(Metric::Cost, &case[1]), (Metric::Tokens, &case[2])] {
                let got = usage::usage_axis(largest, metric).map(|(step, labels)| json!([step, labels]));
                check(path, &result_value(path, got, want), want);
            }
        }
        "endLabels" => {
            let [height, top, bottom] = [1, 2, 3].map(|index| number(&case[index]));
            check_last(path, case, json!(usage::usage_end_label_tops(&numbers(&case[0]), height, top, bottom)));
        }
        "facts" => {
            let facts = texts(&case[0]);
            let facts: Vec<&str> = facts.iter().map(String::as_str).collect();
            let got = usage::facts_lines(&facts, number(&case[1]), |line| py::char_len(line) as f64);
            check_last(path, case, json!(got));
        }
        "prices" => check_last(path, case, json!(usage::usage_prices_text(case[0].as_object()).unwrap())),
        "scans" => check_last(path, case, json!(usage::usage_scan_text(case[0].as_object()))),
        _ => {
            let machines_on = texts(&case[0]).into_iter().collect();
            check_last(path, case, json!(usage::usage_toggle(&machines_on, text(&case[1]))));
        }
    });
}

/// A damaged file can have a time that Python refuses.
#[test]
fn far_times() {
    let check_text = |path: &str, got: Result<String, BadReply>, want: &Value| {
        check(path, &result_value(path, got, want), want);
    };
    cases("far_times", &["farTimes"], |path, case| {
        let ms = &case[0];
        for (index, (state, is_on)) in [("offline", true), ("online", true), ("offline", false)].into_iter().enumerate()
        {
            let machine = json!({ "machineId": "m", "name": "M", "state": state, "lastReportAtMs": ms });
            let reply = json!({ "machines": [machine], "records": [], "buckets": { "startsMs": [] } });
            let machines_on = is_on.then(|| "m".to_owned()).into_iter().collect();
            let view = usage::usage_view(&UsageReply::read(row(&reply)).unwrap(), &machines_on, Metric::Cost);
            let state = view.map(|view| view.machines.first().map_or(String::new(), |machine| machine.state.clone()));
            check_text(&format!("{path}/{state:?}/{is_on}"), state, &case[1][index]);
        }
        let prices = json!({ "status": "cached", "fetchedAtMs": ms });
        check_text(&format!("{path}/prices"), usage::usage_prices_text(prices.as_object()), &case[2]);
        check_text(&format!("{path}/backup"), backup::backup_when(number(ms), NOW), &case[3]);
    });
}

#[test]
fn backups() {
    let names = ["backupStatus", "backupTimes", "backupStates", "sizes"];
    let status = |enabled, is_running, next_at_ms| backup::BackupStatus {
        enabled,
        time: "03:00".into(),
        keep: 5,
        folder: String::new(),
        path: String::new(),
        default_path: String::new(),
        next_at_ms,
        is_running,
        files: Vec::new(),
        last_error: None,
        made: None,
    };
    cases("backups", &names, |path, case| match path.split('/').next().unwrap() {
        "backupStatus" => {
            let status = backup::BackupStatus::read(&case[0]);
            let error = status.as_ref().map_or(String::new(), backup::backup_error_text);
            check(path, &json!([case[0], status.is_some(), error]), case);
        }
        "backupTimes" => {
            let (at, now) = point(case);
            let next = backup::backup_next_text(&status(true, false, Some(at as i128)), now).unwrap();
            let delay = backup::backup_refresh_delay(at, now).unwrap();
            let got =
                json!([at, now, backup::backup_when(at, now).unwrap(), next, delay, backup::usage_export_name(at)]);
            check(path, &got, case);
        }
        "backupStates" => {
            let status =
                status(case[0].as_bool().unwrap(), case[1].as_bool().unwrap(), case[2].as_i64().map(i128::from));
            check_last(path, case, json!(backup::backup_next_text(&status, NOW).unwrap()));
        }
        _ => check_last(path, case, json!(backup::backup_size(py::str_of(&case[0]).parse().unwrap()))),
    });
}
