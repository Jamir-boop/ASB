//! Tooltip colors and contrast.

use asb_board::logic::board_css::{BoardColors, BoardCss};
use asb_board::logic::colors::{ThemeColors, contrast, highlight_color, mix_color};
use regex::Regex;

/// The first group of the pattern in the text.
fn part<'a>(text: &'a str, pattern: &str) -> &'a str {
    let found = Regex::new(pattern).unwrap().captures(text).and_then(|found| found.get(1));
    found.unwrap_or_else(|| panic!("no {pattern}")).as_str()
}

fn css(colors: BoardColors) -> String {
    let input = BoardCss {
        colors,
        text_scale: 1.0,
        zoom: 100,
        card_heights: [28, 42],
        pocket_bottom: 2,
        caption_px: Some(11.0),
    };
    input.style().css
}

#[test]
fn the_tooltip_border_separator_and_muted_text_keep_their_contrast() {
    let palette = |[background, text, accent, muted, divider]: [&str; 5]| ThemeColors {
        background: background.into(),
        text: text.into(),
        accent: accent.into(),
        muted: muted.into(),
        divider: divider.into(),
    };
    let native = palette(["#242424", "#ffffff", "#3584e4", "#9a9996", "#383838"]);
    let gnome = css(BoardColors::Gnome { colors: &native, popover: &["#383838".into(), "#ffffff".into()] });
    let border = part(&gnome, r"tooltip\.background[^{]*\{[^}]*border: 1px solid (#[0-9a-f]{6});");
    assert!(contrast(border, &native.background) >= 3.0);
    assert!(contrast(border, &mix_color(&native.background, &native.text, 0.07)) >= 3.0);

    let blue = palette(["#10141c", "#e8eaee", "#7cc4ff", "#9aa4b2", "#232a36"]);
    let custom = css(BoardColors::Custom(&blue));
    let surface = part(&custom, r"tooltip\.background[^{]*\{[^}]*background-color: (#[0-9a-f]{6});");
    let border = part(&custom, r"tooltip\.background[^{]*\{[^}]*border: 1px solid (#[0-9a-f]{6});");
    assert!(contrast(border, &blue.background) >= 3.0 && contrast(border, &highlight_color(&blue)) >= 3.0);
    let muted = part(&custom, r"\.asb-tooltip\.asb-custom \.asb-tooltip-muted[^{]*\{ color: (#[0-9a-f]{6});");
    assert!(contrast(muted, surface) >= 4.5);
    let separator = part(&custom, r"\.asb-tooltip\.asb-custom separator[^{]*\{ background: (#[0-9a-f]{6});");
    assert!(contrast(separator, surface) >= 1.6);
    // On a mid-tone popover surface, the muted fraction rises above .72 to keep at least 4.5:1.
    let gnome = css(BoardColors::Gnome { colors: &native, popover: &["#686868".into(), "#ffffff".into()] });
    let muted =
        r"\.asb-tooltip \.asb-tooltip-muted[^{]*\{ color: mix\(@popover_bg_color, @popover_fg_color, ([0-9.]+)\);";
    let fraction: f64 = part(&gnome, muted).parse().unwrap();
    assert!(fraction > 0.72 && contrast(&mix_color("#686868", "#ffffff", fraction), "#686868") >= 4.5);
}
