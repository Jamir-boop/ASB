//! `test/kitty-paste.test.mjs`. `node_values.rs` has more cases, which the baseline function answered.

use asb_core::kitty_paste::typed_as_one;

/// Made-up texts only. The markers copy the folded pastes of agy and mcode 0.8.9.
fn lines_text(count: usize) -> String {
    let lines: Vec<_> = (1..=count).map(|line| format!("synthetic line {line}")).collect();
    lines.join("\n")
}

#[test]
fn typed_as_one_accepts_the_agy_and_mcode_paste_markers_only_when_the_count_and_the_tail_fit_the_text() {
    let long = format!("{}{} synthetic tail", "x".repeat(2048), "y".repeat(2048));
    let answer = "a synthetic answer".to_owned();
    #[rustfmt::skip]
    let cases: [(&str, String, &[&str], bool); 10] = [
        ("plain text, wrapped", answer.clone(), &["a synthetic", "answer"], true),
        ("plain text, other words", answer.clone(), &["another answer"], false),
        ("agy lines", lines_text(13), &["[Pasted text #1 +12 lines]"], true),
        ("mcode lines, no tail", lines_text(12), &["[paste #1 +12 lines]"], true),
        ("mcode lines with the last line", lines_text(25), &["[paste #1 +24 lines]synthetic line 25"], true),
        ("mcode chars with a tail", long.clone(), &["[paste #1 2048 chars][paste #2 2048 chars] synthetic tail"], true),
        ("wrong tail", lines_text(25), &["[paste #1 +24 lines]synthetic line 24"], false),
        ("wrong line count", lines_text(14), &["[paste #1 +9 lines]"], false),
        ("wrong char count", long, &["[paste #1 2048 chars][paste #2 1000 chars] synthetic tail"], false),
        ("empty field", answer, &[""], false),
    ];
    for (name, text, zone, expected) in cases {
        assert_eq!(typed_as_one(text.as_str(), zone), expected, "{name}");
    }
}
