use std::collections::{BTreeSet, HashMap};

use asb_board::logic::messages::buckets::{Bucket, message_bucket_tip, message_buckets};
use asb_board::logic::messages::labels::{Emphasis, LabelTable, LabelText, PinTexts, place_labels};
use asb_board::logic::messages::round_table::{
    chord_accessible_name, chord_tooltip, layout_geometry_with_overflow, seat_accessible_label,
    seat_base_accessible_label, seat_label_texts, seat_tip, seat_title,
};
use asb_board::logic::messages::table::{Rect, table_chords};
use asb_board::logic::messages::threads::{
    End, MESSAGE_NO_TEXT, MESSAGE_NO_TEXT_TIP, Thread, message_block, message_end_title, message_status_label,
    message_status_word, message_thread,
};
use asb_board::logic::messages::{
    MESSAGE_SEATS, Message, MessagesReply, MessagesView, PairKey, Seat, SeatCounts, Seats, Status, message_arrivals,
    messages_view,
};
use asb_core::js;
use serde_json::{Value, json};

use super::{row, sample};

const HOUR: i64 = 3_600_000;
const PERIODS: [&str; 3] = ["24h", "7d", "30d"];

/// The contract 2.1 reply of the sample data for a period (buckets in UTC).
fn sample_messages(period: &str, extra: &[Value]) -> MessagesReply {
    let sample = sample("messages-sample.json");
    let now = sample["nowMs"].as_i64().unwrap();
    let (count, size) = match period {
        "24h" => (24, HOUR),
        "7d" => (7, 24 * HOUR),
        _ => (30, 24 * HOUR),
    };
    let starts: Vec<i64> = (0..count).map(|index| now / size * size - (count - 1 - index) * size).collect();
    let records = sample["messages"].as_array().unwrap().iter().chain(extra);
    let records: Vec<&Value> = records.filter(|record| record[3].as_f64().unwrap() >= starts[0] as f64).collect();
    let seats = sample["seats"].as_array().unwrap().iter().enumerate();
    let seats =
        seats.filter(|(_, seat)| records.iter().any(|record| record[1] == seat["id"] || record[2] == seat["id"]));
    let seats: Vec<Value> = seats
        .map(|(index, seat)| {
            let mut seat = row(seat).clone();
            seat.insert("order".into(), json!(index));
            Value::Object(seat)
        })
        .collect();
    let messages = records.iter().map(|record| {
        json!({ "id": record[0], "from": record[1], "to": record[2], "atMs": record[3], "status": record[4], "reason": record[5] })
    });
    let reply = json!({
        "period": period,
        "nowMs": now,
        "buckets": { "unit": if period == "24h" { "hour" } else { "day" }, "startsMs": starts },
        "machines": sample["machines"],
        "seats": seats,
        "messages": messages.collect::<Vec<_>>(),
        "truncated": false
    });
    MessagesReply::read(row(&reply))
}

fn view(reply: &MessagesReply) -> MessagesView {
    messages_view(reply, &[], MESSAGE_SEATS)
}

fn seats(reply: &MessagesReply) -> Seats {
    reply.seats.iter().map(|seat| (seat.id.clone(), seat.clone())).collect()
}

fn key(a: &str, b: &str) -> PairKey {
    (a.into(), b.into())
}

#[test]
fn the_ledger_follows_the_consistency_rules() {
    for period in PERIODS {
        let reply = sample_messages(period, &[]);
        let view = view(&reply);
        let records = &reply.messages;
        assert!(!records.is_empty(), "{period}");
        assert_eq!(view.total, records.len());
        assert_eq!(view.by_status.iter().sum::<usize>(), records.len());
        assert_eq!(view.matrix.iter().flatten().sum::<usize>(), records.len());
        assert_eq!(view.machine_rows.iter().map(|row| row.count).sum::<usize>(), records.len());
        for seat in &reply.seats {
            let sent = records.iter().filter(|record| record.from == seat.id).count();
            let received = records.iter().filter(|record| record.to == seat.id).count();
            assert_eq!(view.counts[&seat.id], SeatCounts { sent, received });
        }
        let mut newest = records.clone();
        newest.sort_by(|a, b| a.at_ms.total_cmp(&b.at_ms));
        newest.reverse();
        assert_eq!(view.recent, newest[..6]);
    }
}

#[test]
fn seats_go_to_the_most_recent_sessions() {
    let mut reply = sample_messages("7d", &[]);
    let view = view(&reply);
    let mut newest: HashMap<&str, f64> = HashMap::new();
    for record in &reply.messages {
        for id in [&record.from, &record.to] {
            let at = newest.entry(id).or_default();
            *at = at.max(record.at_ms);
        }
    }
    let machine =
        |seat: &Seat| ["desk", "laptop", "studio"].iter().position(|id| seat.machine_id.as_deref() == Some(id));
    let mut circle: Vec<&Seat> = reply.seats.iter().collect();
    circle.sort_by(|a, b| machine(a).cmp(&machine(b)).then(a.order.total_cmp(&b.order)));
    let circle: Vec<&str> = circle.iter().map(|seat| seat.id.as_str()).collect();
    assert_eq!(view.circle, circle);
    let mut recent: Vec<&str> = circle.iter().copied().filter(|id| newest.contains_key(id)).collect();
    recent.sort_by(|a, b| newest[b].total_cmp(&newest[a]));
    recent.truncate(MESSAGE_SEATS);
    let expected: Vec<&str> = circle.iter().copied().filter(|id| recent.contains(id)).collect();
    assert_eq!(view.seated, expected);
    // A selected seat outside the first ones gets a seat, and the seat count stays.
    let outside = view.circle.iter().find(|id| !view.seated.contains(id)).unwrap();
    let chosen = messages_view(&reply, std::slice::from_ref(outside), MESSAGE_SEATS);
    assert!(chosen.seated.contains(outside));
    assert_eq!(chosen.seated.len(), MESSAGE_SEATS);
    let gone: Vec<&String> = view.seated.iter().filter(|id| !chosen.seated.contains(id)).collect();
    assert_eq!(gone, [recent[MESSAGE_SEATS - 1]]);
    // One selected session more than the seats: all sit.
    assert_eq!(
        messages_view(&reply, &view.circle[..=MESSAGE_SEATS], MESSAGE_SEATS).seated,
        view.circle[..=MESSAGE_SEATS]
    );
    assert_eq!(messages_view(&reply, &[], 8).seated.len(), 8);
    // A seat with no message in the period never sits, also when it is selected.
    let quiet = Seat {
        id: "quiet".into(),
        app: "codex".into(),
        machine_id: Some("desk".into()),
        order: 99.0,
        ..Seat::default()
    };
    reply.seats.push(quiet);
    let view = messages_view(&reply, &["quiet".into()], MESSAGE_SEATS);
    assert!(!view.seated.contains(&"quiet".into()));
    assert_eq!(view.active, 18);
}

#[test]
fn chords_join_seated_pairs() {
    for period in PERIODS {
        let reply = sample_messages(period, &[]);
        let view = view(&reply);
        let sit = |a: &String, b: &String| view.seated.contains(a) && view.seated.contains(b);
        let ends = |a: &String, b: &String| BTreeSet::from([a.clone(), b.clone()]);
        let records = reply.messages.iter().filter(|record| sit(&record.from, &record.to));
        let expected: BTreeSet<_> = records.map(|record| ends(&record.from, &record.to)).collect();
        let chords = view.pairs.iter().filter(|pair| sit(&pair.key.0, &pair.key.1));
        assert_eq!(chords.map(|pair| ends(&pair.key.0, &pair.key.1)).collect::<BTreeSet<_>>(), expected, "{period}");
        let place = |id: &String| view.circle.iter().position(|seat| seat == id).unwrap();
        for pair in &view.pairs {
            let (a, b) = &pair.key;
            let count = |from: &String, to: &String| {
                reply.messages.iter().filter(|record| record.from == *from && record.to == *to).count()
            };
            assert_eq!((pair.forward, pair.back, pair.total), (count(a, b), count(b, a), count(a, b) + count(b, a)));
            assert!(place(a) < place(b));
            assert_eq!(view.pair(&pair.key), Some(pair));
        }
        for record in &reply.messages {
            assert!(view.pair(&view.pair_key(record)).is_some());
        }
    }
}

#[test]
fn the_names_at_the_table_do_not_touch() {
    let reply = sample_messages("30d", &[]);
    let view = view(&reply);
    let size = |text: &str, height: f64| (text.chars().count() as f64 * height / 2.0, height);
    for (width, height) in [(680.0, 620.0), (1200.0, 900.0)] {
        let mut measure = |text: &str, height: f64, _: bool| size(text, height);
        let (seats, machines) = (&view.seats, &view.machines);
        let geometry =
            layout_geometry_with_overflow(width, height, false, 0.0, &view.seated, seats, machines, 1.0, &mut measure);
        let chords = table_chords(&geometry, seats, &view.pairs, 1.0);
        let pins = view.seated.iter().map(|id| {
            let texts = seat_label_texts(seat_title(&view, id));
            let text = |name: &String| {
                let (width, height) = size(name, 12.0);
                LabelText { width, height, ink: Rect { left: 0.0, top: 0.0, right: width, bottom: height } }
            };
            PinTexts { texts: texts.names.iter().map(text).collect(), whole: texts.whole, late: texts.late }
        });
        let (pins, messages): (Vec<_>, _) = (pins.collect(), vec![(1, 0.0); view.seated.len()]);
        let table = LabelTable {
            geometry: &geometry,
            scale: 1.0,
            pins: &pins,
            chords: &chords,
            obstacles: &[],
            messages: &messages,
        };
        let places = place_labels(&table, &Emphasis::default(), &[]);
        let areas: Vec<Rect> = places.labels.iter().flatten().map(|label| label.area).collect();
        assert!(areas.len() * 2 > view.seated.len(), "{} of {}", areas.len(), view.seated.len());
        for (index, area) in areas.iter().enumerate() {
            assert!(area.left >= 0.0 && area.top >= 0.0 && area.right <= width && area.bottom <= height, "{area:?}");
            assert!(areas[..index].iter().all(|other| !area.touches(other)), "{area:?}");
        }
    }
}

#[test]
fn the_other_row_and_column_only_when_needed() {
    let mut reply = sample_messages("7d", &[]);
    assert!(!view(&reply).apps.contains(&""));
    reply.seats.push(Seat {
        id: "unknown:laptop".into(),
        title: "Other sessions".into(),
        machine_id: Some("laptop".into()),
        ..Seat::default()
    });
    reply.messages.push(Message {
        id: "z".into(),
        from: "unknown:laptop".into(),
        to: "docs".into(),
        at_ms: reply.now_ms.unwrap() - 5000.0,
        ..Message::default()
    });
    let view = view(&reply);
    assert_eq!(view.apps, ["codex", "claude", "opencode", ""]);
    assert_eq!(view.matrix[3], [0, 1, 0, 0]);
    assert_eq!(view.matrix.iter().flatten().sum::<usize>(), view.total);
    assert_eq!(view.app_pairs, 8);
}

#[test]
fn thread_headers_count_the_records() {
    let reply = sample_messages("7d", &[]);
    let (seats, records) = (seats(&reply), &reply.messages);
    let header = |thread: &Thread| {
        let header = message_thread(records, &seats, thread, None);
        (header.route, header.counts, header.total)
    };
    let of_pair = Thread::Pair(key("release-plan", "parser-review"));
    let pair: Vec<&Message> =
        records.iter().filter(|record| record.is_between("release-plan", "parser-review")).collect();
    assert_eq!(header(&of_pair), ("release-plan ⇄ parser-review".into(), "→ 75  ← 64".into(), pair.len()));
    let of_session = Thread::Session("parser-review".into());
    let counts = "Outgoing 81 · 1 not sent   Incoming 109";
    assert_eq!(header(&of_session), ("parser-review".into(), counts.into(), 190));
    let gone = message_thread(records, &Seats::new(), &Thread::Session("gone".into()), None);
    assert_eq!((gone.route.as_str(), gone.counts.as_str()), ("This session", "Outgoing 0   Incoming 0"));
    let sent = records.iter().find(|record| record.from == "parser-review").unwrap();
    let received = records.iter().find(|record| record.to == "parser-review").unwrap();
    assert_eq!(message_block(&of_session, sent, &seats), (false, format!("To {}", sent.to)));
    assert_eq!(message_block(&of_session, received, &seats), (true, format!("From {}", received.from)));
    assert_eq!(message_block(&of_pair, pair[0], &seats), (pair[0].from == "release-plan", pair[0].from.clone()));
    // A status thread: the status label, its count, and blocks that name both ends at the left.
    let failed: Vec<&Message> = records.iter().filter(|record| record.status == Status::NotSent).collect();
    let of_status = Thread::Status(Status::NotSent);
    assert_eq!(header(&of_status), ("Not sent".into(), format!("{} messages", failed.len()), failed.len()));
    assert_eq!(message_thread(&[], &seats, &Thread::Status(Status::Held), None).counts, "0 messages");
    assert_eq!(message_thread(&[failed[0].clone()], &seats, &of_status, None).counts, "1 message");
    assert_eq!(message_block(&of_status, failed[0], &seats), (true, format!("{} → {}", failed[0].from, failed[0].to)));
}

#[test]
fn a_seat_and_a_line_of_the_table_say_their_messages() {
    let machines = json!([{ "machineId": "m1", "name": "Desk" }]);
    let seat = |id: &str| json!({ "id": id, "title": id, "app": "codex", "machineId": "m1" });
    let message = |id: &str, from: &str, to: &str, status: &str| json!({ "id": id, "from": from, "to": to, "atMs": 1000, "status": status, "reason": "Refused" });
    let messages = [
        message("1", "docs", "tests", "accepted"),
        message("2", "docs", "tests", "not-sent"),
        message("3", "tests", "docs", "accepted"),
    ];
    let reply = json!({ "machines": machines, "seats": [seat("docs"), seat("tests")], "messages": messages });
    let reply = MessagesReply::read(row(&reply));
    let view = view(&reply);
    let pair = view.pair(&view.pairs[0].key).unwrap();
    assert_eq!(chord_accessible_name(&view, pair), "docs and tests: 3 messages");
    let ways = "docs → tests: 2\ntests → docs: 1";
    assert_eq!(chord_tooltip(&view, pair, None, None), format!("{ways}\nNot sent: 1"));
    let failed = Thread::Status(Status::NotSent);
    assert_eq!(chord_tooltip(&view, pair, Some(&failed), Some(1)), format!("{ways}\nNot sent: 1"));
    let name = seat_base_accessible_label("docs", "codex", "Desk", SeatCounts { sent: 2, received: 1 });
    assert_eq!(seat_accessible_label(&name, 0, 2), "docs, Codex, Desk: 2 outgoing, 1 incoming, seat 1 of 2");
    // The seat of unlisted sessions names at most 5 of them.
    let labels: Vec<String> = ["a", "b", "c", "d", "e", "f"].map(str::to_owned).into();
    assert_eq!(seat_tip("Other", &labels), "Other\na, b, c, d, e, …");
    // A thread of one status shows only the reason, and an accepted message shows no word.
    let word = |thread: &Thread, index: usize| {
        message_status_word(thread, &reply.messages[index], &view.seats, &view.machines)
    };
    assert_eq!((word(&failed, 1).as_deref(), word(&Thread::All, 0)), (Some("Refused by Desk"), None));
    assert_eq!(word(&Thread::All, 1).as_deref(), Some("Not sent · Refused by Desk"));
}

#[test]
fn a_message_of_a_session_to_itself_is_not_sent_on_both_sides() {
    let record = Message { from: "a".into(), to: "a".into(), status: Status::NotSent, ..Message::default() };
    let header = message_thread(&[record], &Seats::new(), &Thread::Session("a".into()), None);
    assert_eq!(header.counts, "Outgoing 1 · 1 not sent   Incoming 0 · 1 not sent");
}

#[test]
fn unknown_ends_show_the_name_from_the_message() {
    let seat = |id: &str, title: &str| (id.into(), Seat { id: id.into(), title: title.into(), ..Seat::default() });
    let seats = Seats::from([seat("docs", "docs"), seat("unknown:m2", "Other sessions")]);
    let record = |from: &str, to: &str, from_label: &str, to_label: &str| Message {
        from: from.into(),
        to: to.into(),
        from_label: from_label.into(),
        to_label: to_label.into(),
        ..Message::default()
    };
    let named = record("unknown:m2", "docs", "beta-helper", "");
    assert_eq!(message_end_title(&named, End::From, &seats), "beta-helper");
    assert_eq!(message_end_title(&named, End::To, &seats), "docs");
    // Without a name, or with a name on a known end, the session title or Unlisted sessions shows.
    assert_eq!(message_end_title(&record("unknown:m2", "docs", "", ""), End::From, &seats), "Other sessions");
    assert_eq!(message_end_title(&record("unknown:m9", "docs", "", ""), End::From, &Seats::new()), "Unlisted sessions");
    assert_eq!(message_end_title(&record("unknown:m2", "docs", "", "not-this"), End::To, &seats), "docs");
    assert_eq!(message_end_title(&record("gone", "docs", "", ""), End::From, &seats), "Unlisted sessions");
    let session = Thread::Session("docs".into());
    assert_eq!(message_block(&session, &named, &seats), (true, "From beta-helper".into()));
    let sent = record("docs", "unknown:m2", "", "gamma-helper");
    assert_eq!(message_block(&session, &sent, &seats), (false, "To gamma-helper".into()));
    assert_eq!(message_block(&Thread::Pair(key("unknown:m2", "docs")), &named, &seats), (true, "beta-helper".into()));
}

#[test]
fn pairs_count_each_status_and_the_busiest_pairs_rank_by_count_newest_and_circle() {
    let reply = sample_messages("7d", &[]);
    let view = view(&reply);
    for pair in &view.pairs {
        let mine: Vec<&Message> =
            reply.messages.iter().filter(|record| record.is_between(&pair.key.0, &pair.key.1)).collect();
        let count = |status| mine.iter().filter(|record| record.status == status).count();
        assert_eq!(pair.by_status, Status::ALL.map(count));
        assert_eq!(pair.last_ms, mine.iter().map(|record| record.at_ms).fold(0.0, f64::max));
    }
    let busiest: Vec<_> = view.busiest.iter().take(2).map(|pair| (pair.key.clone(), pair.total)).collect();
    assert_eq!(busiest, [(key("release-plan", "parser-review"), 139), (key("release-plan", "docs"), 80)]);
    // Equal counts: the newer newest message first, then circle order.
    let seat = |index| Seat {
        id: format!("s{index}"),
        machine_id: Some("m".into()),
        order: f64::from(index),
        ..Seat::default()
    };
    let record =
        |from: &str, to: &str, at_ms| Message { from: from.into(), to: to.into(), at_ms, ..Message::default() };
    let mut reply = MessagesReply {
        seats: (0..5).map(seat).collect(),
        messages: vec![record("s2", "s3", 4000.0), record("s0", "s1", 5000.0), record("s3", "s4", 5000.0)],
        ..MessagesReply::default()
    };
    let keys = |reply: &MessagesReply| {
        messages_view(reply, &[], MESSAGE_SEATS).busiest.into_iter().map(|pair| pair.key).collect::<Vec<_>>()
    };
    assert_eq!(keys(&reply), [key("s0", "s1"), key("s3", "s4"), key("s2", "s3")]);
    reply.messages.clear();
    assert!(keys(&reply).is_empty());
}

#[test]
fn d9_buckets_use_the_reply_starts_and_count_not_sent() {
    // A 23-hour day (a daylight saving change): the reply starts decide each bucket, not a fixed step.
    const DAY: f64 = 86_400_000.0;
    const SHORT: f64 = DAY + 23.0 * 3_600_000.0;
    let record = |(at_ms, status)| Message { at_ms, status, ..Message::default() };
    let records = [
        (-1.0, Status::Accepted),
        (0.0, Status::Accepted),
        (DAY - 1.0, Status::NotSent),
        (SHORT - 1.0, Status::Written),
        (SHORT, Status::NotSent),
        (SHORT + 5.0, Status::Held),
    ];
    let mut reply = MessagesReply {
        unit: "day".into(),
        starts: vec![0.0, DAY, SHORT],
        messages: records.map(record).into(),
        ..MessagesReply::default()
    };
    let bucket = |start_ms, count, not_sent| Bucket { start_ms, count, not_sent };
    assert_eq!(message_buckets(&reply), [bucket(0.0, 2, 1), bucket(DAY, 1, 0), bucket(SHORT, 2, 1)]);
    reply.starts.clear();
    assert!(message_buckets(&reply).is_empty());
    let day = js::local_ms(2026, 9, 22, 12, 0, 0, 0) as f64;
    let tip = |count, not_sent| message_bucket_tip(bucket(day, count, not_sent), "day", false);
    assert_eq!(tip(84, 2), "Oct 22: 84 messages, 2 not sent");
    assert_eq!(message_bucket_tip(bucket(day + 7_200_000.0, 9, 0), "hour", false), "14:00: 9 messages");
    assert_eq!(tip(1, 0), "Oct 22: 1 message");
    assert_eq!(tip(1234, 1), "Oct 22: 1,234 messages, 1 not sent");
}

#[test]
fn a_not_sent_message_shows_its_reason_and_text_may_be_missing() {
    let label = |status: &str, reason: &str| {
        let record = Message { status: Status::of(status), reason: reason.into(), ..Message::default() };
        message_status_label(&record, &Seats::new(), &[])
    };
    for reason in ["Machine offline", "Too large", "Rate limited", "Refused"] {
        assert_eq!(label("not-sent", reason), format!("Not sent · {reason}"));
    }
    assert_eq!((MESSAGE_NO_TEXT, MESSAGE_NO_TEXT_TIP), ("Text not available", "ASB has no copy of this text."));
    assert_eq!(label("not-sent", ""), "Not sent");
    let statuses = ["accepted", "written", "held", "unknown", "odd"].map(|status| label(status, "Refused"));
    assert_eq!(statuses, ["Accepted", "No receipt", "On hold", "Status unknown", "Status unknown"]);
    let text = |text: Value| {
        let mut record = row(&json!({ "id": "a", "from": "b", "to": "c", "atMs": 1 })).clone();
        record.insert("text".into(), text);
        Message::read_all(row(&json!({ "messages": [record] }))).remove(0).text
    };
    assert_eq!(text(json!("One\nTwo")).as_deref(), Some("One\nTwo"));
    assert_eq!(text(json!("")).as_deref(), Some(""));
    assert_eq!((text(json!(null)), text(json!(3))), (None, None));
}

#[test]
fn arrivals_are_new_and_recent() {
    let reply = sample_messages("7d", &[]);
    let now = reply.now_ms.unwrap();
    let later = |extra: &[Value]| sample_messages("7d", extra);
    let ids =
        |previous, reply| message_arrivals(previous, reply).iter().map(|record| record.id.clone()).collect::<Vec<_>>();
    let fresh = json!(["m-new", "release-plan", "parser-review", now as i64 - 1000, "accepted", "", null]);
    let stale = json!(["m-old", "docs", "release-plan", now as i64 - 121_000, "accepted", "", null]);
    let edge = json!(["m-edge", "docs", "release-plan", now as i64 - 120_000, "accepted", "", null]);
    let both = later(&[fresh, stale]);
    assert_eq!(ids(Some(&reply), &both), ["m-new"]);
    assert!(ids(Some(&both), &both).is_empty());
    assert!(ids(None, &both).is_empty());
    assert_eq!(ids(Some(&reply), &later(&[edge])), ["m-edge"]);
}

#[test]
fn a_bad_row_does_not_empty_the_messages_window() {
    let message = |id: &str, at: Value| json!({ "id": id, "from": "a", "to": "b", "atMs": at, "status": "accepted" });
    let reply = json!({
        "nowMs": 9000,
        "buckets": { "unit": "day", "startsMs": [1000, null] },
        "machines": [{ "name": "No ID" }, { "machineId": "desk" }],
        "seats": [7, { "title": "No ID" }, { "id": "a" }, { "id": "b", "order": 1 }],
        "messages": [null, message("m1", Value::Null), message("m2", json!(2000))],
    });
    let reply = MessagesReply::read(row(&reply));
    let view = messages_view(&reply, &[], MESSAGE_SEATS);
    assert_eq!((reply.machines.len(), reply.messages.len(), view.pairs.len()), (1, 1, 1));
    assert_eq!(view.pairs[0].total, 1);
    assert_eq!(MessagesReply::read(&Default::default()).messages, []);
}
