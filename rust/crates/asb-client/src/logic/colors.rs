//! The color rules of the board, and the checks of a custom theme. A color is `#rrggbb`.

use serde_json::{Map, Value, json};

use super::curve::{hypot, power, sum};
use super::py;

pub const THEME_KEYS: [&str; 5] = ["background", "text", "accent", "muted", "divider"];

/// The five colors of a palette, custom or from GNOME.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeColors {
    pub background: String,
    pub text: String,
    pub accent: String,
    pub muted: String,
    pub divider: String,
}

impl ThemeColors {
    /// The colors in the order of `THEME_KEYS`.
    fn entries(&self) -> [(&'static str, &str); 5] {
        let colors = [&self.background, &self.text, &self.accent, &self.muted, &self.divider];
        std::array::from_fn(|index| (THEME_KEYS[index], colors[index].as_str()))
    }

    /// The JSON object of the theme file and of `POST /api/palette`.
    pub fn to_map(&self) -> Map<String, Value> {
        self.entries().into_iter().map(|(key, color)| (key.to_owned(), color.into())).collect()
    }
}

fn channels(color: &str) -> [f64; 3] {
    [1, 3, 5].map(|start| {
        color.get(start..start + 2).and_then(|hex| u8::from_str_radix(hex, 16).ok()).map_or(0.0, f64::from)
    })
}

fn is_hex_color(text: &str) -> bool {
    text.len() == 7 && text.starts_with('#') && text.bytes().skip(1).all(|byte| byte.is_ascii_hexdigit())
}

/// `value` when it is a text in the form `#rrggbb`.
pub fn hex_color(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| is_hex_color(text))
}

/// A channel of sRGB (0 to 255) as linear light.
fn linear(channel: f64) -> f64 {
    let value = channel / 255.0;
    if value <= 0.04045 { value / 12.92 } else { power((value + 0.055) / 1.055, 2.4) }
}

pub fn luminance(color: &str) -> f64 {
    sum(channels(color).into_iter().zip([0.2126, 0.7152, 0.0722]).map(|(channel, weight)| linear(channel) * weight))
}

pub fn contrast(first: &str, second: &str) -> f64 {
    let (first, second) = (luminance(first), luminance(second));
    (first.max(second) + 0.05) / (first.min(second) + 0.05)
}

pub fn mix_color(background: &str, foreground: &str, fraction: f64) -> String {
    let mixed = channels(background).into_iter().zip(channels(foreground));
    let mixed = mixed.map(|(back, front)| py::round_half_even(back * (1.0 - fraction) + front * fraction));
    mixed.fold("#".into(), |color, channel| format!("{color}{channel:02x}"))
}

/// The mixes of `color` into `base` in steps of 1%, from `fraction` up to the full color.
fn mixes(base: &str, color: &str, fraction: f64) -> impl Iterator<Item = (String, f64)> {
    (py::round_half_even(fraction * 100.0)..=100).map(move |percent| {
        let fraction = percent as f64 / 100.0;
        (mix_color(base, color, fraction), fraction)
    })
}

fn has_contrast(color: &str, surfaces: &[&str], minimum: f64) -> bool {
    surfaces.iter().all(|surface| contrast(color, surface) >= minimum)
}

/// The weakest mix of color into base, from fraction up, with 3:1 contrast on each surface.
pub fn edge_color(base: &str, color: &str, fraction: f64, surfaces: &[&str]) -> String {
    let edge = mixes(base, color, fraction).find(|(value, _)| has_contrast(value, surfaces, 3.0));
    edge.map_or_else(|| color.into(), |(value, _)| value)
}

pub const SOURCE_COLOR_ERROR: &str = "Profile color must use a #RRGGBB value.";

pub fn validate_source_color(value: &Value) -> Result<String, String> {
    hex_color(value).map(str::to_ascii_lowercase).ok_or_else(|| SOURCE_COLOR_ERROR.into())
}

/// The color of a profile dot on the surfaces, or `None` when no mix with white has enough contrast.
pub fn display_source_color(color: &str, surfaces: &[&str]) -> Option<String> {
    mixes(color, "#ffffff", 0.0).find(|(value, _)| has_contrast(value, surfaces, 3.0)).map(|(value, _)| value)
}

pub fn highlight_color(colors: &ThemeColors) -> String {
    mix_color(&colors.background, &colors.accent, 0.15)
}

/// A color and its fraction in the background.
pub type Tone = (String, f64);

fn quiet_color(background: &str, color: &str, fraction: f64, highlight: &str) -> Tone {
    mixes(background, color, fraction)
        .find(|(value, _)| has_contrast(value, &[background, highlight], 4.5))
        .unwrap_or_else(|| (color.into(), 1.0))
}

/// CIE L* (D65) of an sRGB hex color, 0 to 100.
pub fn lightness(color: &str) -> f64 {
    let y = luminance(color);
    if y > 216.0 / 24389.0 { 116.0 * power(y, 1.0 / 3.0) - 16.0 } else { 24389.0 / 27.0 * y }
}

/// The quiet title and caption colors with their fractions. The caption is at least 10 L* below the title:
/// first the caption goes down to its 4.5:1 floor, then the title goes up.
pub fn quiet_tones(colors: &ThemeColors, highlight: &str, custom: bool) -> (Tone, Tone) {
    let (background, text) = (&colors.background, &colors.text);
    let (ink, start) = if custom { (&colors.muted, 0.85) } else { (text, 0.5) };
    let mut title = quiet_color(background, text, 0.67, highlight);
    let mut caption = quiet_color(background, ink, start, highlight);
    let is_apart = |title: &Tone, caption: &Tone| lightness(&title.0) - lightness(&caption.0) >= 10.0;
    if is_apart(&title, &caption) {
        return (title, caption);
    }
    let floor = quiet_color(background, ink, 0.0, highlight).1;
    let percents = py::round_half_even(floor * 100.0)..=py::round_half_even(caption.1 * 100.0);
    for percent in percents.rev() {
        let fraction = percent as f64 / 100.0;
        caption = (mix_color(background, ink, fraction), fraction);
        if is_apart(&title, &caption) {
            return (title, caption);
        }
    }
    for mix in mixes(background, text, title.1) {
        title = mix;
        if is_apart(&title, &caption) {
            break;
        }
    }
    (title, caption)
}

/// The text color of a limited row: the dimmest mix of text into the background with 4.5:1 on the background.
pub fn limited_color(colors: &ThemeColors) -> Tone {
    quiet_color(&colors.background, &colors.text, 0.0, &colors.background)
}

/// The weakest mix of ink into color with the minimum contrast on the surface.
pub fn contrast_floor(color: &str, ink: &str, surface: &str, minimum: f64) -> String {
    let floor = mixes(color, ink, 0.0).find(|(value, _)| contrast(value, surface) >= minimum);
    floor.map_or_else(|| ink.into(), |(value, _)| value)
}

/// Separate a fixed data color from a similar accent, changing only OKLCH lightness before sRGB gamut mapping.
/// Two triggers: a similar chromatic hue with low contrast (target 2:1 on the accent), or an OKLab distance under 0.09 at any
/// chroma and hue (target a distance of 0.09 or more); both targets also need 3:1 on the window. Lightness first moves away from
/// the accent lightness; the first passing color the other way wins only when its chroma is more than 0.01 higher.
pub fn accent_guard(color: &str, accent: &str, window: &str) -> String {
    let lab @ (lightness, a, b) = oklab(color);
    let accent_lab @ (accent_lightness, accent_a, accent_b) = oklab(accent);
    let hue_of = |a: f64, b: f64| py::floor_rem(b.atan2(a).to_degrees(), 360.0);
    let (chroma, accent_chroma) = (hypot(&[a, b]), hypot(&[accent_a, accent_b]));
    let hue = hue_of(a, b);
    let hues = (py::floor_rem(hue - hue_of(accent_a, accent_b) + 180.0, 360.0) - 180.0).abs();
    let distance = |a: Lab, b: Lab| hypot(&[a.0 - b.0, a.1 - b.1, a.2 - b.2]);
    let similar = chroma >= 0.04 && accent_chroma >= 0.04 && hues < 30.0 && contrast(color, accent) < 1.5;
    let near = distance(lab, accent_lab) < 0.09;
    if !similar && !near {
        return color.into();
    }
    let first = |sign: f64| {
        let mut step = lightness;
        while 0.0 < step && step < 1.0 {
            step = (step + sign * 0.005).clamp(0.0, 1.0);
            let candidate = oklch_color(step, chroma, hue);
            if contrast(&candidate, window) >= 3.0
                && (!similar || contrast(&candidate, accent) >= 2.0)
                && (!near || distance(oklab(&candidate), accent_lab) >= 0.09)
            {
                return Some(candidate);
            }
        }
        None
    };
    let direction = if lightness <= accent_lightness { -1.0 } else { 1.0 };
    let (away, other) = (first(direction), first(-direction));
    let chroma_of = |color: &str| {
        let (_, a, b) = oklab(color);
        hypot(&[a, b])
    };
    match (away, other) {
        // The other direction wins only with clearly more chroma after gamut mapping, so an error color does not turn near-white.
        (Some(away), Some(other)) if chroma_of(&other) > chroma_of(&away) + 0.01 => other,
        (Some(found), _) | (None, Some(found)) => found,
        (None, None) => color.into(),
    }
}

/// The colors of the row panel.
#[derive(Clone, Debug, PartialEq)]
pub struct RowPanelColors {
    pub surface: String,
    pub edge: String,
    pub muted: String,
    pub separator: String,
    /// The dimmest text with 4.5:1 on the surface
    pub floor: Tone,
    /// The off dots of the Mute tag, with 3:1 on their tag
    pub dot: String,
}

/// The row panel roles. Custom colors (no `surface`) raise the surface 10% toward the text; GNOME colors give the popover surface.
pub fn row_panel_colors(colors: &ThemeColors, caption: &str, surface: Option<&str>) -> RowPanelColors {
    let ThemeColors { background, text, muted, .. } = colors;
    let edge = match surface {
        None => edge_color(background, text, 0.36, &[background]),
        Some(surface) => mix_color(surface, text, 0.15),
    };
    let surface = surface.map_or_else(|| mix_color(background, text, 0.10), str::to_owned);
    RowPanelColors {
        edge,
        muted: contrast_floor(muted, text, &surface, 4.5),
        separator: mix_color(&surface, text, 0.15),
        floor: quiet_color(&surface, text, 0.0, &surface),
        dot: contrast_floor(caption, text, &mix_color(&surface, text, 0.12), 3.0),
        surface,
    }
}

/// Custom Ctrl-number badge (fill, edge, pressed text): 17% text into the background, less only as far as the text needs for 4.5:1.
pub fn number_badge_colors(colors: &ThemeColors) -> (String, String, &'static str) {
    let ThemeColors { background, text, accent, .. } = colors;
    let fill_at = |percent: u8| mix_color(background, text, f64::from(percent) / 100.0);
    let fill = (0..=17).rev().map(fill_at).find(|fill| contrast(text, fill) >= 4.5).unwrap_or_else(|| fill_at(0));
    let pressed = if contrast(accent, "#ffffff") > contrast(accent, "#000000") { "#ffffff" } else { "#000000" };
    (fill, mix_color(background, text, 0.36), pressed)
}

pub fn validate_theme(value: &Value) -> Result<ThemeColors, String> {
    let object = value.as_object().filter(|object| object.len() == THEME_KEYS.len());
    let fields = object.and_then(|object| {
        let fields: Vec<_> = THEME_KEYS.iter().filter_map(|key| object.get(*key)).collect();
        <[&Value; 5]>::try_from(fields).ok()
    });
    let fields = fields.ok_or("Choose a color for each theme field.")?;
    let mut fields = fields.into_iter().map(hex_color);
    let mut next = || fields.next().flatten().map(str::to_ascii_lowercase).ok_or("Colors must use #RRGGBB values.");
    let colors = ThemeColors { background: next()?, text: next()?, accent: next()?, muted: next()?, divider: next()? };
    if luminance(&colors.background) > 0.12 {
        return Err("Choose a dark background.".into());
    }
    let highlight = highlight_color(&colors);
    for (name, color) in [("Text", &colors.text), ("Muted", &colors.muted), ("Accent", &colors.accent)] {
        for (surface, behind) in [("background", &colors.background), ("highlight", &highlight)] {
            if contrast(color, behind) < 4.5 {
                return Err(format!("{name} needs at least 4.5:1 contrast with the {surface}."));
            }
        }
    }
    Ok(colors)
}

/// The colors that `POST /api/palette` gets.
pub enum Palette<'a> {
    Custom(&'a ThemeColors),
    /// The GNOME colors with the GNOME success and warning colors. Without one of these two, the accent takes its place.
    Gnome {
        colors: &'a ThemeColors,
        success: Option<&'a str>,
        warning: Option<&'a str>,
    },
}

/// The palette for POST /api/palette: custom colors, or the GNOME colors with the GNOME success and warning colors.
pub fn palette_payload(palette: &Palette) -> Value {
    let (mode, colors, success, warning) = match *palette {
        Palette::Custom(colors) => ("custom", colors, None, None),
        Palette::Gnome { colors, success, warning } => ("gnome", colors, success, warning),
    };
    let or_accent = |color: Option<&str>| color.filter(|color| !color.is_empty()).unwrap_or(&colors.accent).to_owned();
    let mut fields = colors.to_map();
    fields.insert("success".into(), or_accent(success).into());
    fields.insert("warning".into(), or_accent(warning).into());
    json!({ "mode": mode, "colors": fields })
}

/// OKLab: L, a, b
type Lab = (f64, f64, f64);

/// Björn Ottosson's OKLab (L, a, b) of an sRGB hex color.
pub fn oklab(color: &str) -> Lab {
    let [r, g, b] = channels(color).map(linear);
    let root = |value: f64| power(value, 1.0 / 3.0);
    let l = root(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
    let m = root(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
    let s = root(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
    (
        0.2104542553 * l + 0.7936177850 * m - 0.0040720468 * s,
        1.9779984951 * l - 2.4285922050 * m + 0.4505937099 * s,
        0.0259040371 * l + 0.7827717662 * m - 0.8086757660 * s,
    )
}

/// The sRGB hex color of an OKLCH color, with the chroma lowered in steps of 0.002 until it is inside sRGB.
pub fn oklch_color(lightness: f64, mut chroma: f64, hue: f64) -> String {
    let (sin, cos) = (hue.to_radians().sin(), hue.to_radians().cos());
    let channels = loop {
        let (a, b) = (chroma * cos, chroma * sin);
        let l = power(lightness + 0.3963377774 * a + 0.2158037573 * b, 3.0);
        let m = power(lightness - 0.1055613458 * a - 0.0638541728 * b, 3.0);
        let s = power(lightness - 0.0894841775 * a - 1.2914855480 * b, 3.0);
        let channels = [
            4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
            -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
            -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
        ];
        if chroma <= 0.0 || channels.iter().all(|channel| (-0.0001..=1.0001).contains(channel)) {
            break channels;
        }
        chroma = (chroma - 0.002).max(0.0);
    };
    let srgb = |channel: f64| {
        let light = channel.clamp(0.0, 1.0);
        let value = if light <= 0.0031308 { 12.92 * light } else { 1.055 * power(light, 1.0 / 2.4) - 0.055 };
        py::round_half_even(value * 255.0).clamp(0, 255)
    };
    channels.into_iter().fold("#".into(), |color, channel| format!("{color}{:02x}", srgb(channel)))
}
