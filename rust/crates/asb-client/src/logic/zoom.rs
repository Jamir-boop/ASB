//! The board zoom: its levels, the sizes, and the CSS at a zoom.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::Value;

use super::py;

/// Board zoom levels in percent (Ctrl+wheel on the board); 100 is the default.
pub const ZOOM_LEVELS: [i32; 8] = [80, 90, 100, 110, 125, 150, 175, 200];
pub const DEFAULT_ZOOM: i32 = 100;

pub fn validate_zoom(value: &Value) -> Result<i32, String> {
    let level = ZOOM_LEVELS.into_iter().find(|level| py::is_int(value) && value.as_i64() == Some(i64::from(*level)));
    level.ok_or_else(|| "The board zoom must be 80, 90, 100, 110, 125, 150, 175, or 200 percent.".into())
}

/// The zoom level `steps` levels above (positive) or below `zoom`, within ZOOM_LEVELS.
pub fn zoom_step(zoom: i32, steps: i32) -> i32 {
    let index_of = |zoom: i32| ZOOM_LEVELS.iter().position(|level| *level == zoom);
    let index = index_of(zoom).or_else(|| index_of(DEFAULT_ZOOM)).unwrap_or(0);
    ZOOM_LEVELS[index.saturating_add_signed(steps as isize).min(ZOOM_LEVELS.len() - 1)]
}

/// (steps, total): Ctrl+wheel up zooms in. A wheel notch is one level; touchpad deltas add up to one level per 40 pixels.
pub fn zoom_wheel_step(total: f64, dy: f64, is_surface: bool) -> (i32, f64) {
    let total = total + dy;
    if total.abs() < if is_surface { 40.0 } else { 1.0 } {
        return (0, total);
    }
    (if total > 0.0 { -1 } else { 1 }, 0.0)
}

/// A board size in px at the zoom, rounded as zoom_css rounds the CSS sizes.
pub fn zoomed(px: f64, zoom: i32) -> i32 {
    py::round_half_even(px * f64::from(zoom) / 100.0) as i32
}

/// The Read and pin slots, their gap and end margin at the zoom, less the 1 px card border; 54 px at 100%.
pub fn corner_reserve(zoom: i32) -> i32 {
    2 * zoomed(24.0, zoom) + zoomed(2.0, zoom) + zoomed(5.0, zoom) - 1
}

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a fixed pattern")
}

// The lookaheads of the baseline are one more character or the end, because no place reads that character. `\s` of Python also has U+001C to
// U+001F, and `\w` is a letter, a number, or `_`.
static COMMENT: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?s)/\*.*?\*/"));
static RULE: LazyLock<Regex> = LazyLock::new(|| pattern(r"([^{}]+)\{([^{}]*)\}"));
static SIZE: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"(^|[^\p{L}\p{N}_])(font-size|min-height|min-width|line-height):[\s\x1c-\x1f]*([0-9]+(?:\.[0-9]+)?)px")
});
static SCOPE: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\.asb-column-flow(?:\.[\p{L}\p{N}_-]+|:not\([^()]*\))*[\s\x1c-\x1f]"));
static FIXED_PART: LazyLock<Regex> = LazyLock::new(|| {
    pattern(
        r"\.asb-(?:toolbar(?:-button)?|filter-(?:pill|row|head|footer|only)|chip-(?:dot|scroll)|drawer-(?:dot|glyph|handle))(?:[^\p{L}\p{N}_-]|$)",
    )
});
static TOOLTIP: LazyLock<Regex> = LazyLock::new(|| pattern(r"^[^\s\x1c-\x1f>+~]*\.asb-tooltip(?:[^\p{L}\p{N}_-]|$)"));

/// Scale board and tooltip sizes, but keep Preferences and all other sizes unchanged.
pub fn zoom_css(css: &str, zoom: i32) -> String {
    if zoom == DEFAULT_ZOOM {
        return css.into();
    }
    RULE.replace_all(&COMMENT.replace_all(css, ""), |rule: &Captures| {
        let is_first = rule.get(0).is_some_and(|rule| rule.start() == 0);
        format!("{}{}", if is_first { "" } else { "\n" }, zoomed_rule(&rule[1], &rule[2], zoom))
    })
    .into_owned()
}

fn zoomed_rule(selectors: &str, body: &str, zoom: i32) -> String {
    let scaled = SIZE.replace_all(body, |size: &Captures| {
        let px = size[3].parse().unwrap_or(0.0);
        format!("{}{}: {}px", &size[1], &size[2], zoomed(px, zoom))
    });
    let mut rules = Vec::new();
    // One extra class per selector preserves specificity and source order at every zoom.
    for selector in split_selectors(selectors) {
        if SCOPE.is_match(selector) && !selector.contains("asb-preferences") && !FIXED_PART.is_match(selector) {
            let with_scope = |scope: &str| selector.replacen(".asb-column-flow", scope, 1);
            rules.push(format!("{} {{{scaled}}}", with_scope(".asb-column-flow:not(.asb-preferences)")));
            rules.push(format!("{} {{{body}}}", with_scope(".asb-column-flow.asb-preferences")));
        } else {
            let body = if TOOLTIP.is_match(selector) { &scaled } else { body };
            rules.push(format!("{selector}:not(.asb-zoom-none) {{{body}}}"));
        }
    }
    rules.join("\n")
}

/// The selectors of a rule: a comma in brackets does not split.
fn split_selectors(selectors: &str) -> Vec<&str> {
    let (mut parts, mut start, mut depth) = (Vec::new(), 0, 0);
    for (index, char) in selectors.char_indices() {
        match char {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => {
                parts.push(py::strip(&selectors[start..index]));
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(py::strip(&selectors[start..]));
    parts
}
