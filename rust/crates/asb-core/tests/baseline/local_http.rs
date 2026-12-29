//! The tests of `src/local-http.mjs` in `test/phone-gateway.test.mjs` and `test/asb-server.test.mjs`. The others go with those modules.

use std::io::Read;

use asb_core::js::{self, Lossless};
use asb_core::local_http::*;
use flate2::read::GzDecoder;
use serde_json::{Value, json};

#[test]
fn accept_encoding_allows_gzip_only_with_a_positive_q_value_for_gzip_or_for_any_when_gzip_is_not_listed() {
    let yes = [
        "gzip",
        "GZIP",
        "gzip, deflate, br",
        "br;q=1, gzip;q=0.5",
        "*",
        "*;q=0.1",
        "gzip;q=1, *;q=0",
        "deflate, gzip ; q=0.2",
    ];
    let no =
        ["", "identity", "br, deflate", "gzip;q=0", "gzip;q=0.0", "gzip; q=0", "*;q=0", "gzip;q=0, *", "gzip;q=abc"];
    for header in yes {
        assert!(accepts_gzip(Some(header)), "{header}");
    }
    for header in no {
        assert!(!accepts_gzip(Some(header)), "{header}");
    }
    assert!(!accepts_gzip(None));
}

/// The part for `gzipHead` and `gzipWithTail` of "the session list goes gzip to a client that asks, and stays the same for other clients".
#[test]
fn a_head_and_a_tail_are_one_gzip_member() {
    let rows: Vec<Value> = (0..200)
        .map(|index| json!({ "id": format!("row-{index}"), "title": format!("Made-up 1 {index}"), "cwd": format!("/made-up/{index}") }))
        .collect();
    let head = js::stringify(&json!({ "threads": rows })).replace("]}", "],");
    for (head, tails) in [(head.as_str(), &["\"generatedAtMs\":7}", "\"generatedAtMs\":8}", ""][..]), ("", &["é", ""])]
    {
        let compressed = gzip_head(head);
        for tail in tails {
            let bytes = gzip_with_tail(&compressed, tail);
            // Reads only the first member, with its checksum.
            let mut reader = GzDecoder::new(&bytes[..]);
            let mut text = String::new();
            reader.read_to_string(&mut text).unwrap();
            assert_eq!(text, format!("{head}{tail}"));
            assert!(reader.into_inner().is_empty());
            assert!(head.is_empty() || bytes.len() * 5 < text.len());
            assert_eq!(bytes[..10], [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
        }
    }
}

/// The raw deflate size of Node.js at level 1 for the same text: the reply must not be larger than there (5% for another method).
#[test]
fn a_compressed_list_has_the_size_of_node() {
    for row in crate::node_values::VALUES["deflated"].as_array().unwrap() {
        let [count, length, size] = [0, 1, 2].map(|index| row[index].as_u64().unwrap() as usize);
        let rows: Vec<Value> = (0..count)
            .map(|index| {
                json!({ "id": format!("row-{index}"), "title": format!("Made-up {} {index}", index * 7919 % 1000),
                    "cwd": format!("/made-up/{}", index % 13), "updatedAtMs": 1_766_400_000_000_u64 + index as u64 * 7919 })
            })
            .collect();
        let text = js::stringify(&json!({ "threads": rows }));
        assert_eq!(text.len(), length);
        // Without the header, the checksum, and the size.
        let whole_as_tail = gzip_with_tail(&gzip_head(""), &text).len() - 18;
        let whole_as_head = gzip_with_tail(&gzip_head(&text), "").len() - 18;
        assert!(
            whole_as_tail.max(whole_as_head) <= size + size / 20 + 16,
            "{count}: {whole_as_tail} {whole_as_head} {size}"
        );
    }
}

fn body(limit: usize, chunks: &[&[u8]]) -> Result<Value, BodyError> {
    let mut body = JsonBody::new(limit);
    for chunk in chunks {
        body.push(chunk)?;
    }
    body.finish()
}

/// No baseline test of its own for the rest of this file; the values are from the baseline functions.
#[test]
fn a_json_body_counts_utf_16_units_and_joins_split_characters() {
    assert_eq!(body(100, &[]), Ok(json!({})));
    assert_eq!(body(100, &[b" \n"]), Ok(json!({})));
    let text = "{\"a\":\"é😀\"}".as_bytes();
    for cut in 0..text.len() {
        assert_eq!(body(100, &[&text[..cut], &text[cut..]]), Ok(json!({ "a": "é😀" })), "{cut}");
    }
    // 11 units, 15 bytes.
    assert!(body(11, &[text]).is_ok());
    assert_eq!(body(10, &[text]), Err(BodyError::TooLarge));
    assert_eq!(BodyError::TooLarge.to_string(), "Request body too large");
    assert_eq!(body(100, &[b"\"\xff\xc3\"", b""]), Ok(json!("\u{fffd}\u{fffd}")));
    assert!(matches!(body(100, &[b"\"a\xc3"]), Err(BodyError::Syntax(_))));
    assert!(matches!(body(100, &[b"{"]), Err(BodyError::Syntax(_))));
}

/// A reply and a body with text of another program: the bytes and values are from `sendJson` and `readJsonBody`.
#[test]
fn the_lossless_forms_keep_a_lone_surrogate() {
    let text = r#"{"a":"\ude00\ud83d","\ud83d":1,"\ud83e":2}"#;
    let finish = |chunks: &[&[u8]]| {
        let mut body = JsonBody::new(100);
        chunks.iter().try_for_each(|chunk| body.push(chunk)).unwrap();
        body.finish_lossless()
    };
    let value = finish(&[text.as_bytes()]).unwrap();
    let response = send_json_lossless(200, &value);
    assert_eq!(
        (response.status().as_u16(), &response.headers()["content-type"]),
        (200, &send_json(200, &json!(1)).headers()["content-type"])
    );
    assert_eq!(String::from_utf8(response.into_body()).unwrap(), text);
    // The text that a message sends on, and the one that ASB compares with a screen.
    let Lossless::String(units) = finish(&[br#"{"text":"a\ud800b"}"#]).unwrap().get("text").unwrap().clone() else {
        panic!("a text")
    };
    assert_ne!(units, js::Units::from("a\u{fffd}b"));
    assert_eq!(units.len(), 3);
    assert_eq!(finish(&[b" "]).unwrap(), json!({}).into());
    assert!(matches!(finish(&[b"{"]), Err(BodyError::Syntax(_))));
    // The normal form is for a text that is only shown.
    assert_eq!(body(100, &[br#"{"text":"a\ud800b"}"#]).unwrap(), json!({ "text": "a\u{fffd}b" }));
    // An object that has the key of `js::number(Infinity)`.
    let text = "{\"\u{fdd0}Infinity\":true}";
    assert_eq!(send_json(200, &body(100, &[text.as_bytes()]).unwrap()).into_body(), text.as_bytes());
}

#[test]
fn small_request_helpers() {
    assert!(exact_keys(&json!({ "a": 1, "b": 2 }), &["a"], &["b"]));
    assert!(exact_keys(&json!({}), &[], &[]));
    for value in [json!({ "b": 2 }), json!({ "a": 1, "c": 2 }), json!(["a"]), json!(null), json!("a")] {
        assert!(!exact_keys(&value, &["a"], &["b"]), "{value}");
    }
    for (value, expected) in
        [(Some("12.9"), 12.0), (Some(""), 0.0), (Some("0x10"), 16.0), (Some("-1"), 5.0), (Some("x"), 5.0), (None, 5.0)]
    {
        assert_eq!(positive_integer(value, 5.0), expected, "{value:?}");
    }
    for (value, expected) in [
        (Some("1"), true),
        (Some("TRUE"), true),
        (Some("on"), true),
        (Some("yes"), true),
        (Some("0"), false),
        (Some(" 1"), false),
        (None, false),
    ] {
        assert_eq!(parse_boolean_search_param(value), expected, "{value:?}");
    }
    let response = thread_not_found();
    assert_eq!(response.status(), 404);
    assert_eq!(response.headers()["content-type"], "application/json; charset=utf-8");
    assert_eq!(response.headers().len(), 1);
    assert_eq!(response.into_body(), br#"{"error":"Thread not found"}"#);
}
