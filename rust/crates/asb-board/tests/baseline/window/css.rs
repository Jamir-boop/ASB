//! The CSS of the board window against the baseline: every byte of the main and of the badge provider (`make-board-window.py`).

use asb_board::logic::board_css::{BoardColors, BoardCss, BoardStyle, badge_class_name, badge_css};
use asb_board::logic::colors::{ThemeColors, contrast, edge_color, highlight_color, mix_color, validate_theme};
use asb_core::message_text::body_hash;
use regex::Regex;
use serde_json::Value;

const CASES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-window.json");

fn colors(value: &Value) -> ThemeColors {
    let color = |key: &str| value[key].as_str().unwrap().to_owned();
    ThemeColors {
        background: color("background"),
        text: color("text"),
        accent: color("accent"),
        muted: color("muted"),
        divider: color("divider"),
    }
}

/// The main and the badge text of a case, and the class names of the badge colors.
fn case_texts(case: &Value, badge_colors: &[&str]) -> (BoardStyle, String, Vec<String>) {
    let popover: Option<[String; 2]> = serde_json::from_value(case["popover"].clone()).unwrap();
    let custom = popover.is_none().then(|| validate_theme(&case["colors"]).unwrap());
    let native = colors(&case["colors"]);
    let colors = match (&custom, &popover) {
        (Some(colors), _) => BoardColors::Custom(colors),
        (None, popover) => BoardColors::Gnome { colors: &native, popover: popover.as_ref().unwrap() },
    };
    let input = BoardCss {
        colors,
        text_scale: case["scale"].as_f64().unwrap(),
        zoom: case["zoom"].as_i64().unwrap() as i32,
        card_heights: serde_json::from_value(case["heights"].clone()).unwrap(),
        pocket_bottom: case["pocket"].as_i64().unwrap() as i32,
        caption_px: case["caption"].as_f64(),
    };
    let style = input.style();
    let names: Vec<String> = badge_colors.iter().map(|color| badge_class_name(color)).collect();
    let mut badges: Vec<(String, String)> = Vec::new();
    for (name, color) in names.iter().zip(badge_colors) {
        if !badges.iter().any(|(known, _)| known == name) {
            badges.push((name.clone(), (*color).to_owned()));
        }
    }
    let badge = badge_css(&badges, &style.profile_surfaces);
    (style, badge, names)
}

#[test]
fn every_css_text_has_the_bytes_of_the_baseline() {
    let cases: Value = serde_json::from_slice(&std::fs::read(CASES).unwrap()).unwrap();
    let badge_colors: Vec<&str> =
        cases["badges"].as_array().unwrap().iter().map(|color| color.as_str().unwrap()).collect();
    let texts = cases["texts"].as_array().unwrap();
    // The full texts first: a difference shows its line.
    for full in cases["full"].as_array().unwrap() {
        let (style, badge, _) = case_texts(&texts[full["case"].as_u64().unwrap() as usize], &badge_colors);
        for (text, expected) in [(&style.css, &full["main"]), (&badge, &full["badge"])] {
            let expected = expected.as_str().unwrap();
            for (index, (line, expected)) in text.lines().zip(expected.lines()).enumerate() {
                assert_eq!(line, expected, "case {}, line {}", full["case"], index + 1);
            }
            assert_eq!(text, expected);
        }
    }
    for (index, case) in texts.iter().enumerate() {
        let (style, badge, names) = case_texts(case, &badge_colors);
        let found = serde_json::json!([
            body_hash(&style.css),
            body_hash(&badge),
            names,
            style.profile_surfaces,
            style.chat_code_background
        ]);
        let expected = serde_json::json!([case["main"], case["badge"], case["names"], case["surfaces"], case["code"]]);
        assert_eq!(found, expected, "case {index}: {} {} {}", case["colors"], case["zoom"], case["scale"]);
    }
    assert_eq!(texts.len(), 396);
}

/// The first group of the pattern in the text.
fn part<'a>(text: &'a str, pattern: &str) -> &'a str {
    let found = Regex::new(pattern).unwrap().captures(text).and_then(|found| found.get(1));
    found.unwrap_or_else(|| panic!("no {pattern}")).as_str()
}

fn css(colors: BoardColors, zoom: i32) -> String {
    let input =
        BoardCss { colors, text_scale: 1.0, zoom, card_heights: [28, 42], pocket_bottom: 2, caption_px: Some(11.0) };
    input.style().css
}

#[test]
fn tooltip_css_is_solid_in_both_palettes_and_keeps_muted_contrast() {
    let palette = |[background, text, accent, muted, divider]: [&str; 5]| {
        colors(
            &serde_json::json!({ "background": background, "text": text, "accent": accent, "muted": muted, "divider": divider }),
        )
    };
    let native = palette(["#242424", "#ffffff", "#3584e4", "#9a9996", "#383838"]);
    let gnome = css(BoardColors::Gnome { colors: &native, popover: &["#383838".into(), "#ffffff".into()] }, 100);
    let rule = part(&gnome, r"tooltip\.background[^{]*\{([^}]*)\}");
    let always = ["padding: 8px 10px;", "border-radius: 8px;", "background-clip: padding-box;"];
    for text in ["background-color: @popover_bg_color;", "color: @popover_fg_color;"].iter().chain(&always) {
        assert!(rule.contains(text), "{text}");
    }
    assert!(!rule.contains("alpha(") && !rule.contains("rgba("));
    let border = part(rule, r"border: 1px solid (#[0-9a-f]{6});");
    assert!(contrast(border, &native.background) >= 3.0);
    assert!(contrast(border, &mix_color(&native.background, &native.text, 0.07)) >= 3.0);
    // Type, path line-height, state word weight, and footer alignment rules.
    for pattern in [
        r"\.asb-tooltip \.asb-tooltip-title[^{]*\{[^}]*(font-weight:\s*600;)",
        r"\.asb-tooltip \.asb-tooltip-path[^{]*\{[^}]*(line-height:\s*1\.25;)",
        r"\.asb-tooltip \.asb-tooltip-state-word[^{]*\{[^}]*(font-weight:\s*600;)",
        r"\.asb-tooltip \.asb-tooltip-footer > flowboxchild[^{]*\{[^}]*(padding:\s*0;\s*margin:\s*0;)",
    ] {
        part(&gnome, pattern);
    }

    let blue = palette(["#10141c", "#e8eaee", "#7cc4ff", "#9aa4b2", "#232a36"]);
    let custom = css(BoardColors::Custom(&blue), 100);
    let rule = part(&custom, r"tooltip\.background[^{]*\{([^}]*)\}");
    let (surface, hover) = (mix_color(&blue.background, &blue.text, 0.06), highlight_color(&blue));
    let border = edge_color(&surface, &blue.text, 0.15, &[&blue.background, &hover]);
    let own = [
        format!("background-color: {surface};"),
        format!("color: {};", blue.text),
        format!("border: 1px solid {border};"),
    ];
    for text in own.iter().map(String::as_str).chain(always) {
        assert!(rule.contains(text), "{text}");
    }
    assert!(!rule.contains("alpha(") && !rule.contains("rgba("));
    assert!(contrast(&border, &blue.background) >= 3.0 && contrast(&border, &hover) >= 3.0);
    let muted = part(&custom, r"\.asb-tooltip\.asb-custom \.asb-tooltip-muted[^{]*\{ color: (#[0-9a-f]{6});");
    assert!(contrast(muted, &surface) >= 4.5);
    // The separator is mixed toward the muted text to at least 1.6:1 on the tooltip surface.
    let separator = part(&custom, r"\.asb-tooltip\.asb-custom separator[^{]*\{ background: (#[0-9a-f]{6});");
    assert!(contrast(separator, &surface) >= 1.6);
    // Padding and border radius follow the board zoom.
    let zoomed = css(BoardColors::Custom(&blue), 150);
    let rule = part(&zoomed, r"tooltip\.background[^{]*\{([^}]*)\}");
    assert!(rule.contains("padding: 12px 15px;") && rule.contains("border-radius: 12px;"));
    // On a mid-tone popover surface, the muted fraction rises above .72 to keep at least 4.5:1.
    let gnome = css(BoardColors::Gnome { colors: &native, popover: &["#686868".into(), "#ffffff".into()] }, 100);
    let muted =
        r"\.asb-tooltip \.asb-tooltip-muted[^{]*\{ color: mix\(@popover_bg_color, @popover_fg_color, ([0-9.]+)\);";
    let fraction: f64 = part(&gnome, muted).parse().unwrap();
    assert!(fraction > 0.72 && contrast(&mix_color("#686868", "#ffffff", fraction), "#686868") >= 4.5);
}
