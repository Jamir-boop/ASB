use std::io::Read;

use asb_core::js;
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

#[test]
fn small_request_helpers() {
    assert!(exact_keys(&json!({ "a": 1, "b": 2 }), &["a"], &["b"]));
    assert!(exact_keys(&json!({}), &[], &[]));
    for value in [json!({ "b": 2 }), json!({ "a": 1, "c": 2 }), json!(["a"]), json!(null), json!("a")] {
        assert!(!exact_keys(&value, &["a"], &["b"]), "{value}");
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
