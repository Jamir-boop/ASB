//! The colors of the states, the machines, and the chords on the window of the user.

use super::Status;
use crate::logic::activity_text::{ACTIVITY_STATUS_COLORS, ActivityPalette, MACHINE_HUES};
use crate::logic::colors::{accent_guard, contrast, contrast_floor, luminance, mix_color, oklab, oklch_color};
use crate::logic::curve::{hypot, sum};
use crate::logic::py;

/// The first mix of the color into the window from a percentage up that has 3:1 on each fill, else the color.
fn weakest_mix(win: &str, color: &str, from_percent: u32, fills: &[&str]) -> String {
    let mut mixes = (from_percent..=100).map(|percent| mix_color(win, color, f64::from(percent) / 100.0));
    mixes.find(|value| fills.iter().all(|fill| contrast(value, fill) >= 3.0)).unwrap_or_else(|| color.into())
}

/// The neutral chord color: the weakest mix of text into the window, from 40% in steps of 1%, with 3:1 on the window and on every sector fill.
pub fn chord_gray(win: &str, text: &str, fills: &[&str]) -> String {
    weakest_mix(win, text, 40, &[&[win], fills].concat())
}

/// A mark dimmed by pointer hover (a pin ring, a pin glyph, a not-sent end): 65% of its color, or more, as far as keeps 3:1 on each fill under
/// it, in steps of 1%.
pub fn dim_mark(win: &str, color: &str, fills: &[&str]) -> String {
    weakest_mix(win, color, 65, fills)
}

/// The offline machine band: the hue mixed 55% toward the window, or less, as far as keeps 3:1 on the window.
pub fn offline_band_color(win: &str, hue: &str) -> String {
    weakest_mix(win, hue, 45, &[win])
}

/// The rest ring of an offline pin: the full machine hue, moved toward the text color until it has 3:1 on the sector tint of its machine (the hue
/// 3% into the window).
pub fn offline_ring_color(win: &str, text: &str, hue: &str) -> String {
    contrast_floor(hue, text, &mix_color(win, hue, 0.03), 3.0)
}

/// The color of a state on this window: Unknown is raised toward the text until it has 3:1 on the window.
pub fn message_status_color(palette: &ActivityPalette, status: Status) -> String {
    let (_, color) = ACTIVITY_STATUS_COLORS[status as usize];
    if status == Status::Unknown {
        let raised = contrast_floor(color, &palette.text, &palette.win, 3.0);
        return accent_guard(&raised, &palette.accent, &palette.win);
    }
    accent_guard(color, &palette.accent, &palette.win)
}

pub fn message_status_text_color(palette: &ActivityPalette, status: Status) -> String {
    let raised;
    let color = match status {
        Status::Accepted => &palette.dim,
        Status::Written => "#959ba3",
        Status::Held => &palette.warn,
        Status::NotSent => &palette.bad,
        Status::Unknown => {
            raised = message_status_color(palette, status);
            &raised
        }
    };
    accent_guard(color, &palette.accent, &palette.win)
}

fn hue_of(a: f64, b: f64) -> f64 {
    py::floor_rem(b.atan2(a).to_degrees(), 360.0)
}

/// The status word color with 4.5:1 on the surface: the OKLCH lightness moves away from the surface in steps of 0.005, with the same hue and
/// chroma; at 0 or 1 the text color.
pub fn status_text_on(palette: &ActivityPalette, status: Status, surface: &str) -> String {
    let color = message_status_text_color(palette, status);
    if contrast(&color, surface) >= 4.5 {
        return color;
    }
    let (mut lightness, a, b) = oklab(&color);
    let (chroma, hue) = (hypot(&[a, b]), hue_of(a, b));
    let step = if lightness >= oklab(surface).0 { 0.005 } else { -0.005 };
    while 0.0 < lightness && lightness < 1.0 {
        lightness = (lightness + step).clamp(0.0, 1.0);
        let candidate = oklch_color(lightness, chroma, hue);
        if contrast(&candidate, surface) >= 4.5 {
            return candidate;
        }
    }
    palette.text.clone()
}

/// The background of a thread block. Equal lightness and chroma for all machine tints; only the sender's hue varies.
pub fn message_block_surface(palette: &ActivityPalette, hue: &str) -> String {
    let amount = if luminance(&palette.win) < 0.01 { 0.22 } else { 0.14 };
    let mixes = MACHINE_HUES.map(|color| oklab(&mix_color(&palette.win, color, amount)));
    let count = mixes.len() as f64;
    let lightness = sum(mixes.map(|(lightness, _, _)| lightness)) / count;
    let chroma = (sum(mixes.map(|(_, a, b)| hypot(&[a, b]))) / count).max(0.03);
    let (_, a, b) = oklab(hue);
    oklch_color(lightness, chroma, hue_of(a, b))
}
