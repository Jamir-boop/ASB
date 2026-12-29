//! Shared CSS and palette rules of `ActivityWindow`, compared byte for byte against 1.26.0.

use std::fmt::Write;

use super::activity_text::{ActivityPalette, MACHINE_HUES, activity_palette, machine_hue};
use super::colors::{ThemeColors, accent_guard, contrast_floor, mix_color};
use super::py;

/// Computed palette, toolbar metrics, and CSS string for one `ActivityWindow`.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityStyle {
    pub palette: ActivityPalette,
    pub icon_px: i32,
    pub toolbar_spacing: i32,
    pub css: String,
}

/// Computes the window's `ActivityPalette` (applying the GNOME divider-to-rule substitution when not custom).
pub fn window_palette(colors: &ThemeColors, is_custom: bool) -> ActivityPalette {
    let mut palette = activity_palette(colors);
    if !is_custom {
        // GNOME draws its dividers with the borders role, about 15 % text; the divider of native_colors is 30 %.
        palette.divider = palette.rule.clone();
    }
    palette
}

/// The machine hue at `index`, moved in lightness when it is too close to the accent.
pub fn guarded_machine_hue(palette: &ActivityPalette, index: usize) -> String {
    accent_guard(machine_hue(index), &palette.accent, &palette.win)
}

/// Builds the exact CSS text and toolbar metrics of `ActivityWindow.set_palette`.
pub fn activity_window_style(
    colors: &ThemeColors,
    is_custom: bool,
    css_scope: &str,
    text_scale: f64,
    extra_css: &str,
) -> ActivityStyle {
    let palette = window_palette(colors, is_custom);
    let scope = format!(".asb-activity{css_scope}");
    let s = text_scale;
    let ring = if is_custom { palette.accent.as_str() } else { "@accent_color" };
    // D17 A: a checked linked toggle has the neutral track fill (17 % text in the window) and its label in the accent, moved
    // toward the text where it has less than 4.5:1 on that fill.
    let raised = &palette.track;
    let checked = contrast_floor(&palette.accent, &palette.text, raised, 4.5);
    // An unchecked toggle label is regular and dim, with 4.5:1 on the strongest unchecked fill (GNOME: 10 % of the label color).
    let unchecked = contrast_floor(&palette.dim, &palette.text, &mix_color(&palette.win, &palette.text, 0.10), 4.5);

    let icon = py::round_half_even(16.0 * s);
    let give = (icon - 16).div_euclid(2);
    let toolbar_spacing = (4 - give.div_euclid(2)) as i32;

    let controls = if give != 0 {
        format!(
            "{scope} .asb-activity-toolbar windowcontrols button image {{ padding: {}px; }}\n\
             {scope} .asb-activity-toolbar .asb-period-menu > button > box {{ border-spacing: {}px; }}\n",
            (4 - give).max(0),
            (6 - give).max(0)
        )
    } else {
        String::new()
    };

    let mut hues = String::new();
    for index in 0..MACHINE_HUES.len() {
        let hue = guarded_machine_hue(&palette, index);
        let _ = writeln!(
            hues,
            "{scope} .asb-activity-hue-{index} {{ background: {hue}; }}\n\
             {scope} .asb-activity-hue-{index}.asb-activity-hollow {{ background: none; border: 1.5px solid {hue}; min-width: 4px; min-height: 4px; }}"
        );
    }

    let g = |v: f64| py::format_general(v * s);
    let pad_side = (8 - give).max(0);
    let win = &palette.win;
    let text = &palette.text;
    let accent = &palette.accent;
    let float = &palette.float;
    let popup = &palette.popup;
    let rule = &palette.rule;
    let dim = &palette.dim;

    let body = format!(
        "\n\
{scope} {{ background: {win}; color: {text}; }}\n\
{scope}.asb-custom .top-bar {{ background: {win}; color: {text}; box-shadow: none; }}\n\
{scope}.asb-custom .linked > button {{ background: alpha({text}, .08); color: {text}; }}\n\
{scope}.asb-custom .linked > button:hover:not(:checked) {{ background: alpha({text}, .14); }}\n\
{scope} .linked > button:checked {{ background: {raised}; color: {checked}; font-weight: 700; }}\n\
{scope} .linked > button:not(:checked) {{ color: {unchecked}; font-weight: 400; }}\n\
{scope} .linked > button:not(:checked):hover {{ color: {text}; }}\n\
{scope}.asb-custom :focus-visible {{ outline-color: {accent}; }}\n\
{scope} button:focus-visible, {scope} checkbutton:focus-visible,\n\
{scope} expander-widget:focus-visible > box > title {{ outline: 2px solid {ring}; outline-offset: 1px; }}\n\
{scope} checkbutton:focus-visible > check {{ outline: none; }}\n\
{scope} button.suggested-action {{ background: {accent}; color: {win}; }}\n\
{scope} .asb-activity-toolbar {{ background: {win}; }}\n\
{scope} .asb-activity-toolbar windowcontrols button {{ min-height: 24px; min-width: 22px; padding: 2px; }}\n\
{scope} .asb-activity-toolbar windowcontrols button image, {scope} .asb-activity-toolbar .asb-period-menu arrow {{ -gtk-icon-size: {icon}px; }}\n\
{scope} .asb-activity-toolbar .asb-period-menu arrow {{ min-width: {icon}px; min-height: {icon}px; }}\n\
{controls}{scope} .asb-activity-toolbar .asb-period-menu > button, {scope} .asb-activity-toolbar .linked > button,\n\
{scope} .asb-activity-toolbar menubutton > button {{ min-height: {}px; padding: 0 8px; font-size: {}px; }}\n\
{scope} .asb-activity-toolbar .asb-period-menu > button, {scope} .asb-activity-toolbar .linked > button,\n\
{scope} .asb-activity-toolbar menubutton > button {{ padding: 0 {pad_side}px; }}\n\
{scope} .asb-period-menu > popover {{ padding: 0; }}\n\
{scope} .asb-period-item {{ font-size: {}px; min-height: {}px; }}\n\
{scope} .asb-period-shortcut {{ font-size: {}px; }}\n\
{scope}.asb-custom popover > contents, {scope}.asb-custom popover > arrow {{ background: {float}; color: {text};\n  border: 1px solid {popup}; }}\n\
{scope}.asb-scroll-edge .top-bar {{ box-shadow: inset 0 -1px {rule}; }}\n\
{scope} .asb-dim {{ color: {dim}; }}\n\
{scope} .asb-mono {{ font-feature-settings: \"tnum\"; }}\n\
{scope} .asb-paths-note {{ font-size: {}px; }}\n\
{scope} .asb-error-title {{ font-size: {}px; font-weight: 700; }}\n\
{scope}.asb-status-compact .asb-error-title {{ font-size: {}px; }}\n\
{scope} .asb-error-text {{ font-size: {}px; }}\n\
{scope} .asb-error-reason {{ font-size: {}px; }}\n\
{scope} .asb-error-command {{ font-family: monospace; font-size: {}px; background: {rule}; border-radius: {}px;\n  padding: {}px {}px; }}\n\
{scope} .asb-activity-dot {{ min-width: 7px; min-height: 7px; border-radius: 50%; }}\n",
        g(24.0),
        g(12.0),
        g(13.0),
        g(28.0),
        g(12.0),
        g(12.0),
        g(26.0),
        g(20.0),
        g(13.0),
        g(12.0),
        g(13.0),
        g(4.0),
        g(2.0),
        g(6.0),
    );

    let css = format!("{hues}{body}{extra_css}");
    ActivityStyle { palette, icon_px: icon as i32, toolbar_spacing, css }
}
