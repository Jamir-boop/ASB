//! The CSS of the Messages window for the palettes of `tests/fixtures/make-board-messages-window.py`. The texts and the states are in
//! `tests/widgets/messages_scenes.rs`.

use asb_board::logic::activity_css::window_palette;
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::messages::window::palette_css;
use serde_json::Value;

#[test]
fn the_css_is_equal_for_random_palettes() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-messages-window.json");
    let data: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let cases = data["css"].as_array().unwrap();
    assert_eq!(cases.len(), 200);
    for case in cases {
        let color = |name: &str| case["colors"][name].as_str().unwrap().to_owned();
        let colors = ThemeColors {
            background: color("background"),
            text: color("text"),
            accent: color("accent"),
            muted: color("muted"),
            divider: color("divider"),
        };
        let palette = window_palette(&colors, case["isCustom"] == true);
        let css = palette_css(".asb-activity-N", case["scale"].as_f64().unwrap(), &palette);
        let sum = gtk::glib::compute_checksum_for_data(gtk::glib::ChecksumType::Sha256, css.as_bytes()).unwrap();
        assert_eq!(sum[..16], *case["css"].as_str().unwrap(), "{case}\n{css}");
    }
}
