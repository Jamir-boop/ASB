//! The CSS of the board window (`SwitchboardWindow.set_palette` and `badge_class` of 1.26.0) as text. The rules have the order and the bytes of the
//! baseline, so a change here must be a change of the look.

use super::activity_text::{ActivityPalette, activity_palette};
use super::cards::{INK_MOVES, POCKET_TAG_FADE};
use super::chat_rules::selected_option_color;
use super::colors::{
    RowPanelColors, ThemeColors, contrast, contrast_floor, edge_color, highlight_color, mix_color, number_badge_colors,
    quiet_tones, row_panel_colors,
};
use super::markdown::MD_HEADING_PX;
use super::py::{float_text, format_general};
use super::zoom::{zoom_css, zoomed};

const BASE: &str = ".asb-column-flow";

/// The colors that the rules use.
#[derive(Clone, Copy)]
pub enum BoardColors<'a> {
    Custom(&'a ThemeColors),
    /// The colors that the widget has from GNOME, with the surface and the text of a popover.
    Gnome {
        colors: &'a ThemeColors,
        popover: &'a [String; 2],
    },
}

/// What the rules depend on.
pub struct BoardCss<'a> {
    pub colors: BoardColors<'a>,
    /// The GNOME text scale. Mark glyphs, the number keycap, icons, and buttons keep their sizes.
    pub text_scale: f64,
    pub zoom: i32,
    /// The minimum heights of a Compact and a Comfortable card
    pub card_heights: [i32; 2],
    pub pocket_bottom: i32,
    /// The theme caption size in px at zoom 100, so the zoom scales it also when a theme sets it in points
    pub caption_px: Option<f64>,
}

pub struct BoardStyle {
    pub css: String,
    /// The background and the hover color of a card
    pub profile_surfaces: [String; 2],
    /// The background of inline code in a turn, and in a turn of yours
    pub chat_code_backgrounds: [String; 2],
}

/// The first color from `percents` that the check takes, as a fraction.
fn first_fraction(mut percents: impl Iterator<Item = u8>, is_good: impl Fn(f64) -> bool) -> Option<f64> {
    percents.find(|percent| is_good(f64::from(*percent) / 100.0)).map(|percent| f64::from(percent) / 100.0)
}

/// The dimmest mix of the text into the background with 4.5:1 on the surfaces.
fn dimmest_text(colors: &ThemeColors, surfaces: &[&str]) -> (String, String) {
    let mix = |fraction| mix_color(&colors.background, &colors.text, fraction);
    let is_good = |fraction| surfaces.iter().all(|surface| contrast(&mix(fraction), surface) >= 4.5);
    // Python has an integer 1 for a text that has no 4.5:1 itself.
    first_fraction(0..=100, is_good)
        .map_or_else(|| (colors.text.clone(), "1".into()), |fraction| (mix(fraction), float_text(fraction)))
}

fn selectors(scope: &str, parts: &[&str]) -> String {
    parts.iter().map(|part| format!("{scope}{part}")).collect::<Vec<_>>().join(", ")
}

/// The colors and sizes that more than one block of rules uses.
struct Shared<'a> {
    input: &'a BoardCss<'a>,
    palette: &'a ThemeColors,
    highlight: String,
    chat: ActivityPalette,
    /// The colors of the row panel, and the text on it
    panel: RowPanelColors,
    panel_ink: String,
    tip_surface: String,
}

impl BoardCss<'_> {
    pub fn style(&self) -> BoardStyle {
        let (palette, highlight) = match self.colors {
            BoardColors::Custom(colors) => (colors, highlight_color(colors)),
            BoardColors::Gnome { colors, .. } => (colors, mix_color(&colors.background, &colors.text, 0.07)),
        };
        let (_, (quiet_caption, _)) = quiet_tones(palette, &highlight, self.is_custom());
        let (panel, panel_ink, tip_surface) = match self.colors {
            BoardColors::Custom(colors) => {
                let tip_surface = mix_color(&colors.background, &colors.text, 0.06);
                (row_panel_colors(colors, &quiet_caption, None), colors.text.clone(), tip_surface)
            }
            BoardColors::Gnome { colors, popover: [surface, text] } => {
                let on_popover = ThemeColors { text: text.clone(), ..colors.clone() };
                (row_panel_colors(&on_popover, &quiet_caption, Some(surface)), text.clone(), surface.clone())
            }
        };
        let chat = activity_palette(palette);
        let shared = Shared { input: self, palette, highlight, chat, panel, panel_ink, tip_surface };
        let (own_rules, panel_rules) = match self.colors {
            BoardColors::Custom(colors) => (shared.custom_rules(colors), shared.custom_panel_rules(colors)),
            BoardColors::Gnome { .. } => (gnome_rules(), shared.gnome_tooltip_rules()),
        };
        let css = [self.base_rules(), own_rules, shared.chat_rules(), panel_rules, shared.tone_rules()].concat();
        BoardStyle {
            css: zoom_css(&css, self.zoom),
            profile_surfaces: [palette.background.clone(), shared.highlight],
            chat_code_backgrounds: [shared.chat.track, palette.background.clone()],
        }
    }

    fn is_custom(&self) -> bool {
        matches!(self.colors, BoardColors::Custom(_))
    }

    /// `f"{size * scale:g}"`
    fn scaled(&self, size: f64) -> String {
        format_general(size * self.text_scale)
    }

    fn zoomed(&self, px: f64) -> i32 {
        zoomed(px, self.zoom)
    }

    /// The rules for all colors.
    fn base_rules(&self) -> String {
        let base = BASE;
        let [px_10, px_11, px_12, px_13] = [10.0, 11.0, 12.0, 13.0].map(|size| self.scaled(size));
        let [zoomed_2, zoomed_4, zoomed_5, zoomed_6, zoomed_8] = [2.0, 4.0, 5.0, 6.0, 8.0].map(|px| self.zoomed(px));
        let ([compact_height, comfortable_height], pocket_bottom) = (self.card_heights, self.pocket_bottom);
        let caption = self.caption_px.filter(|px| *px != 0.0).map_or_else(String::new, |px| {
            format!("{base} .asb-session .caption {{ font-size: {}px; }}", format_general(px))
        });
        let ink_moves = INK_MOVES.map(|n| {
            format!(
                "{base} .asb-ink-x{n} {{ margin-left: {n}px; margin-right: {}px; }} {base} .asb-ink-y{n} {{ margin-top: {n}px; margin-bottom: {}px; }}",
                -n, -n
            )
        });
        let ink_moves = ink_moves.join("\n");
        format!(
            r##"
{base}.asb-preferences button.asb-pet-tile {{ min-width: 0; min-height: 0; padding: 0; border-radius: 8px;
    background: alpha(@window_fg_color, .10); border: 1px solid alpha(@window_fg_color, .15); box-shadow: none; }}
{base}.asb-preferences button.asb-pet-tile:hover {{ background: alpha(@window_fg_color, .15); }}
{base}.asb-preferences button.asb-pet-tile:checked {{ background: alpha(@window_fg_color, .10); color: @window_fg_color;
    border-color: transparent; box-shadow: inset 0 0 0 2px @accent_color; }}
{base} .asb-pet-name {{ font-size: {px_13}px; font-weight: normal; }}
{base} .asb-pet-check {{ background: @accent_color; color: #ffffff; border-radius: 50%; }}
{base} .asb-pet-stage {{ min-height: 114px; padding: 0 11px; border: 1px solid alpha(@window_fg_color, .15);
    border-radius: 8px; background: @window_bg_color; }}
{base} .asb-session {{ min-height: {compact_height}px; transition-property: background-color, color; padding: 0; border-radius: 3px; font-size: {px_13}px; }}
{base}.asb-comfortable .asb-session {{ min-height: {comfortable_height}px; }}
{base}.asb-comfortable .asb-session.asb-hover-paint:not(:focus-within) {{ background: transparent; }}
{base} .asb-filter-pill {{ min-height: 24px; border-radius: 99px; padding: 2px 8px; font-size: {px_11}px; }}
{base} .asb-filter-pill:checked {{ background: @accent_bg_color; color: @accent_fg_color; }}
{base} .asb-chip-dot {{ min-width: 8px; min-height: 8px; border-radius: 99px; }}
{base} .asb-chip-scroll {{ background: transparent; }}
{base} .asb-chip-scroll undershoot.left {{ background: linear-gradient(to right, @window_bg_color, alpha(@window_bg_color, 0)); min-width: 16px; }}
{base} .asb-chip-scroll undershoot.right {{ background: linear-gradient(to left, @window_bg_color, alpha(@window_bg_color, 0)); min-width: 16px; }}
{base} .asb-filter-row {{ min-height: 30px; padding: 0; border-radius: 5px; font-size: {px_13}px; font-weight: normal; }}
{base} .asb-filter-indent {{ margin-left: 16px; }}
{base} .asb-filter-head {{ font-size: {px_11}px; color: alpha(@window_fg_color, .72); }}
{base} .asb-filter-head-top {{ margin-top: 8px; }}
{base} .asb-filter-footer {{ min-height: 30px; border-radius: 0 0 5px 5px; font-size: {px_13}px; }}
{base} .asb-filter-only {{ min-height: 22px; padding: 0 7px; border-radius: 4px; font-size: {px_11}px; opacity: 0; }}
{base} box:hover > .asb-filter-only, {base} box:focus-within > .asb-filter-only {{ opacity: 1; }}
{base} .asb-inbox-gold {{ color: @accent_color; }}
{base} popover.asb-inbox > contents {{ border: 1px solid @accent_color; border-radius: 10px; padding: 8px; }}
{base} button.asb-copy-prompt {{ min-height: 26px; border-radius: 13px; padding: 0 10px; font-size: {px_11}px; }}
{base} .asb-toolbar-button,
{base} menubutton.asb-toolbar-button > button,
{base} .asb-toolbar windowcontrols button {{ min-height: 24px; min-width: 22px; padding: 2px; }}
{base} menubutton.asb-toolbar-button {{ min-height: 0; min-width: 0; padding: 0; }}
{base} .asb-toolbar-button.asb-zoom-badge {{ padding: 2px 8px; border-radius: 99px; font-size: {px_12}px; font-weight: 600;
    font-feature-settings: "tnum"; }}
{base} .asb-toolbar-button.asb-zoom-badge.asb-zoom-ring {{ box-shadow: inset 0 0 0 2px @accent_color; }}
{base} .asb-toolbar searchentry {{ min-height: 26px; padding-top: 0; padding-bottom: 0; }}
{base} .asb-state {{ font-size: {px_11}px; }}
{base} .asb-background-count {{ font-size: {px_11}px; font-feature-settings: "tnum"; }}
{caption}
{base} .asb-provider {{ opacity: .65; }}
{base} .asb-message-lit .asb-provider {{ color: @accent_color; opacity: 1; }}
{base} .asb-source-badge {{ min-width: 6px; min-height: 6px; padding: 0; border: 1px solid @window_bg_color;
    border-radius: 50%; box-shadow: none; opacity: 1; }}
{base} .asb-source-badge.asb-preset-swatch {{ min-width: 14px; min-height: 14px; }}
{base} .asb-column {{ background: transparent; }}
{base} .asb-number {{ min-width: 16px; min-height: 15px; padding: 0; border: 1px solid alpha(@window_fg_color, .36);
    border-bottom-width: 2px; border-radius: 3px; background: mix(@window_bg_color, @window_fg_color, .17);
    color: @window_fg_color; font-size: 11px; font-weight: bold; line-height: 15px; opacity: 0;
    transition: opacity 100ms ease-out; }}
{base}:not(.asb-comfortable) .asb-number {{ min-width: 14px; min-height: 13px; line-height: 13px; }}
{base} .asb-number.asb-number-shown {{ opacity: 1; transition: opacity 140ms ease-out; }}
{base} .asb-number.asb-number-pressed {{ background: @accent_bg_color; color: @accent_fg_color; }}
{base} .asb-column + .asb-column {{ border-left: 1px solid transparent; }}
{base} .asb-dot, .asb-tooltip .asb-dot {{ min-width: 7px; min-height: 7px; border-radius: 50%; background: @accent_color; }}
{base} .asb-dot.asb-question, {base} .asb-dot.asb-alert {{ min-width: 0; min-height: 0; border-radius: 0; background: none; color: @accent_color;
    font-size: 11px; font-weight: 800; }}
{base} .asb-read-button .asb-dot.asb-question, {base} .asb-read-button .asb-dot.asb-alert, .asb-tooltip .asb-dot.asb-question,
    .asb-tooltip .asb-dot.asb-alert {{ min-width: 16px; min-height: 16px; border-radius: 50%; background: @accent_color;
    color: @window_bg_color; font-size: 11px; font-weight: 800; }}
{base}:not(.asb-comfortable) .asb-dot.asb-question:not(.asb-passive),
{base}:not(.asb-comfortable) .asb-dot.asb-alert {{ min-width: 12px; min-height: 12px; border-radius: 50%;
    background: @accent_color; color: @window_bg_color; font-size: 9px; font-weight: 800; }}
/* Whole-pixel ink moves of a disc glyph (center_passive_glyph) or a view-only glyph (center_where_icon): a margin pair of n
   and -n keeps the box size. */
{ink_moves}
/* The Comfortable state line sits 3 px up; the 3 px under it keeps the card height. */
{base} .asb-footer {{ margin-top: -3px; margin-bottom: 3px; }}
{base} .asb-dot.asb-stop, .asb-tooltip .asb-dot.asb-stop {{ border-radius: 1px; }}
{base} .asb-dot.asb-discard, .asb-tooltip .asb-dot.asb-discard {{ min-width: 6px; min-height: 6px; border: 2px solid;
    border-radius: 50%; background: none; }}
{base} .asb-discard-cue {{ opacity: 0; }}
{base} .asb-discard-offer .asb-discard-cue {{ opacity: 1; }}
{base} .asb-card-action {{ min-width: 24px; min-height: 24px; padding: 0; border: 0; border-radius: 50%; box-shadow: none; }}
{base} .asb-card-action:focus-visible {{ outline: 2px solid @accent_color; outline-offset: -2px; }}
{base} .asb-card-action.asb-action-pending > * {{ opacity: .5; }}
{base} .asb-pin-button {{ opacity: 0; }}
{base} .asb-session.asb-hovered .asb-pin-button, {base} .asb-session:focus-within .asb-pin-button,
{base} .asb-pin-button.asb-pinned {{ opacity: 1; }}
{base} .asb-read-button {{ color: @accent_color; background: transparent; }}
/* A 16 px rest plate: a 4.5 px spread around the 7 px dot, with no layout change. */
{base} .asb-session:not(.asb-hovered):not(.asb-key-focus) .asb-read-button .asb-dot:not(.asb-question):not(.asb-alert):not(.asb-stop):not(.asb-discard) {{ box-shadow: 0 0 0 4.5px alpha(@window_fg_color, .08); }}
{base} .asb-session.asb-hovered .asb-read-button:not(.asb-passive-indicator):not(.asb-discard-button):not(.asb-read-disc):not(.asb-read-confirmed), {base} .asb-key-focus .asb-read-button:not(.asb-passive-indicator):not(.asb-discard-button):not(.asb-read-disc):not(.asb-read-confirmed) {{ background: alpha(@window_fg_color, .08); }}
{base} .asb-read-button.asb-read-disc {{ background: transparent; }}
{base} .asb-session.asb-hovered .asb-read-button.asb-read-disc, {base} .asb-key-focus .asb-read-button.asb-read-disc {{ background: alpha(@window_fg_color, .08); }}
{base} .asb-read-button:hover, {base} .asb-read-button:focus-visible,
{base} .asb-session .asb-read-button.asb-read-disc:hover, {base} .asb-session .asb-read-button.asb-read-disc:focus-visible {{ background: alpha(@accent_color, .15); }}
{base} .asb-read-cue {{ opacity: 0; color: @window_fg_color; }}
{base} .asb-read-confirmed .asb-read-cue {{ color: @success_color; }}
{base} .asb-read-button:hover:not(.asb-passive-indicator):not(.asb-discard-button) .asb-dot,
{base} .asb-read-button:focus-visible:not(.asb-passive-indicator):not(.asb-discard-button) .asb-dot,
{base} .asb-read-confirmed .asb-dot {{ opacity: 0; }}
{base} .asb-read-button:hover:not(.asb-passive-indicator):not(.asb-discard-button) .asb-read-cue,
{base} .asb-read-button:focus-visible:not(.asb-passive-indicator):not(.asb-discard-button) .asb-read-cue,
{base} .asb-read-confirmed .asb-read-cue {{ opacity: 1; }}
{base} .asb-session .asb-read-button.asb-read-confirmed {{ color: @success_color; background: alpha(@success_color, .12); }}
{base} .asb-read-button.asb-passive-indicator {{ background: transparent; }}
{base} .asb-read-button.asb-discard-button {{ background: transparent; }}
{base} .asb-discard-button.asb-discard-offer {{ opacity: 0; }}
{base} .asb-session.asb-hovered .asb-discard-offer, {base} .asb-session:focus-within .asb-discard-offer {{ opacity: 1; }}
{base} .asb-drawer-glyph {{ min-width: 9px; min-height: 5px; border: 1px solid; border-radius: 2px; }}
{base} .asb-drawer-handle {{ min-width: 3px; min-height: 1px; background: currentColor; }}
{base} .asb-drawer-filled .asb-drawer-glyph {{ background: currentColor; }}
{base} .asb-drawer-filled .asb-drawer-handle {{ background: @window_bg_color; }}
{base} .asb-drawer-filled:checked .asb-drawer-handle {{ background: @accent_bg_color; }}
{base} .asb-drawer-dot {{ min-width: 5px; min-height: 5px; border-radius: 50%; background: @accent_color; }}
{base} .asb-filter-pill:checked .asb-drawer-dot {{ background: @accent_fg_color; }}
{base} .asb-drawer-button {{ opacity: 0; background: alpha(@window_fg_color, .08); }}
{base} .asb-session.asb-hovered .asb-drawer-button, {base} .asb-key-focus .asb-drawer-button {{ opacity: 1; }}
{base} .asb-drawer-button.asb-drawer-filled {{ color: @window_fg_color; }}
{base} .asb-drawer-button:hover, {base} .asb-drawer-button:focus-visible {{ background: alpha(@accent_color, .15); }}
{base} .asb-mute-button, {base} .asb-copy-button {{ opacity: 0; background: alpha(@window_fg_color, .08); }}
{base} .asb-session.asb-hovered .asb-mute-button, {base} .asb-key-focus .asb-mute-button, {base} .asb-mute-button:focus-visible, {base} .asb-session.asb-hovered .asb-copy-button, {base} .asb-key-focus .asb-copy-button {{ opacity: 1; }}
{base} .asb-mute-button:hover, {base} .asb-mute-button:focus-visible, {base} .asb-copy-button:hover, {base} .asb-copy-button:focus-visible {{ background: alpha(@accent_color, .15); }}
{base} .asb-copy-button.asb-copy-confirmed {{ color: @success_color; background: alpha(@success_color, .12); }}
{base} .asb-session.asb-hovered .asb-copy-button.asb-copy-off, {base} .asb-key-focus .asb-copy-button.asb-copy-off {{ opacity: .45; }}
{base} .asb-copy-button.asb-copy-off, {base} .asb-copy-button.asb-copy-off:hover, {base} .asb-copy-button.asb-copy-off:focus-visible {{ background: none; }}
{base} .asb-mute-on {{ color: @accent_color; }}
{base} .asb-copy-tag {{ min-height: 18px; padding: 2px 7px 2px 8px; border-radius: 9px; background: alpha(@window_fg_color, .12); }}
{base} .asb-copy-tag-word {{ font-size: {px_10}px; font-weight: bold; letter-spacing: .04em; }}
{base} .asb-copy-tag-dot {{ min-width: 4px; min-height: 4px; border-radius: 50%; }}
{base} .asb-copy-tag-dot.asb-copy-tag-on {{ background: @accent_color; }}
{base} .asb-copy-feedback {{ color: @success_color; }}
{base} .asb-corner {{ padding-top: {zoomed_2}px; }}
{base} .asb-corner-wide {{ padding: {zoomed_2}px 0 {pocket_bottom}px 16px; border-radius: 0; }}
/* The pocket has the card surface: the hover paint, or with key focus only the window (a GNOME card has no focus background). */
{base} .asb-session.asb-hovered .asb-corner-wide {{
    background: linear-gradient(to right, alpha(mix(@window_bg_color, @window_fg_color, .07), 0), mix(@window_bg_color, @window_fg_color, .07) 16px); }}
{base} .asb-key-focus:not(.asb-hovered) .asb-corner-wide {{
    background: linear-gradient(to right, alpha(@window_bg_color, 0), @window_bg_color 16px); }}
{base} .asb-corner-wide.asb-corner-tagged {{ padding-left: {POCKET_TAG_FADE}px; }}
{base} .asb-session.asb-hovered .asb-corner-wide.asb-corner-tagged {{
    background: linear-gradient(to right, alpha(mix(@window_bg_color, @window_fg_color, .07), 0), mix(@window_bg_color, @window_fg_color, .07) {POCKET_TAG_FADE}px); }}
{base} .asb-key-focus:not(.asb-hovered) .asb-corner-wide.asb-corner-tagged {{
    background: linear-gradient(to right, alpha(@window_bg_color, 0), @window_bg_color {POCKET_TAG_FADE}px); }}
{base} .asb-unread.asb-hovered .asb-dot,
{base} .asb-drawer:not(.asb-drawer-lit) .asb-dot {{ opacity: 0; }}
{base} .asb-unread.asb-hovered .asb-read-cue,
{base} .asb-drawer:not(.asb-drawer-lit).asb-hovered .asb-read-cue,
{base} .asb-drawer:not(.asb-drawer-lit).asb-key-focus .asb-read-cue {{ opacity: 1; }}
{base} .asb-drawer.asb-unhovered:not(.asb-drawer-lit):not(.asb-key-focus) .asb-read-button {{ opacity: 0; }}
{base}:not(.asb-custom) .asb-unread.asb-hovered .asb-state:not(.success) {{ opacity: .55; }}
{base} .asb-drawer.asb-drawer-lit.asb-unhovered .asb-state {{ opacity: 1; }}
.asb-tooltip {{ font-size: {px_12}px; }}
.asb-tooltip .asb-tooltip-title {{ font-size: {px_13}px; font-weight: 600; }}
.asb-tooltip .asb-tooltip-path, .asb-tooltip .asb-tooltip-footer, .asb-tooltip .asb-tooltip-flags {{ font-size: {px_12}px; }}
.asb-tooltip .asb-tooltip-path {{ line-height: 1.25; }}
.asb-tooltip .asb-tooltip-state-word {{ font-weight: 600; }}
.asb-tooltip .asb-tooltip-footer {{ padding: 0; }}
.asb-tooltip .asb-tooltip-footer > flowboxchild {{ padding: 0; margin: 0; min-width: 0; min-height: 0; }}
.asb-tooltip .asb-working {{ color: @success_color; }}
.asb-tooltip .asb-provider {{ opacity: .65; }}
.asb-tooltip .asb-source-badge {{ min-width: 6px; min-height: 6px; padding: 0; border: 1px solid @popover_bg_color; border-radius: 50%; }}
{base} popover.asb-row-panel > contents {{ padding: {zoomed_8}px; border: 1px solid mix(@popover_bg_color, @popover_fg_color, .15); border-radius: 12px;
    background: @popover_bg_color; box-shadow: 0 1px 5px 1px alpha(black, .09), 0 2px 14px 3px alpha(black, .05); }}
{base} .asb-row-panel .asb-panel-title {{ font-size: {px_12}px; font-weight: bold; margin: {zoomed_4}px {zoomed_8}px {zoomed_8}px; }}
{base} .asb-row-panel .asb-panel-action {{ min-height: 30px; padding: 0 {zoomed_8}px; border-radius: 5px; font-size: {px_13}px; font-weight: normal; }}
{base} .asb-row-panel separator {{ margin: {zoomed_4}px 0; }}
/* Themes such as Colloid ring a focused flat button; only a keyboard focus has a ring here. */
{base} .asb-row-panel .asb-panel-action:focus:not(:focus-visible) {{ outline: none; }}
{base} .asb-row-panel .asb-panel-action:focus-visible {{ outline: 2px solid @accent_color; outline-offset: -2px; }}
{base} .asb-row-panel .asb-panel-error {{ margin: {zoomed_8}px {zoomed_8}px 0; font-size: {px_11}px; }}
{base} .asb-row-panel .asb-panel-caption {{ font-size: {px_11}px; color: alpha(@window_fg_color, .72); opacity: 1; }}
{base} .asb-row-panel .asb-panel-background {{ margin: -{zoomed_6}px {zoomed_8}px {zoomed_8}px; }}
{base} .asb-row-panel button.asb-panel-captioned {{ padding-top: {zoomed_5}px; padding-bottom: {zoomed_5}px; }}
{base} .asb-row-panel button.asb-copy-off:hover, {base} .asb-row-panel button.asb-copy-off:active {{ background: none; }}
{base} .asb-row-panel button.asb-action-pending:not(.asb-panel-off) > * {{ opacity: .5; }}
{base} .asb-row-panel button.asb-action-pending:hover, {base} .asb-row-panel button.asb-action-pending:active {{ background: none; }}
{base} .asb-row-panel button.asb-copy-done image {{ color: @accent_color; }}
"##
        )
    }
}

fn gnome_rules() -> String {
    let base = BASE;
    format!(
        r##"
/* GNOME colors: a bright card mark has the folder tone (dim-label .55), so it is never lighter than its folder; the quiet and
   limited marks keep their rules. A key-focused card has the solid ring of the row panel; a focused button in it has its own
   ring only (GTK sets :focus-visible on each ancestor of the focus widget, :focus only on the focus widget). */
{base} .asb-session:not(.asb-limited):not(.asb-message-lit) .asb-provider {{ color: alpha(@window_fg_color, .55); opacity: 1; }}
{base} .asb-session:focus:focus-visible {{ outline: 2px solid @accent_color; outline-offset: -2px; }}
"##
    )
}

impl Shared<'_> {
    fn custom_rules(&self, colors: &ThemeColors) -> String {
        let scope = format!("{BASE}.asb-custom");
        let ThemeColors { background, text, accent, muted, divider } = colors;
        let highlight = &self.highlight;
        let (number_fill, number_edge, number_pressed) = number_badge_colors(colors);
        let popover_edge = edge_color(background, text, 0.36, &[background]);
        let rules = format!(
            r##"
{scope}, {scope} headerbar, {scope} popover contents {{ background: {background}; color: {text}; }}
{scope} .asb-session {{ color: {text}; }}
{scope} popover > contents {{ border: 1px solid {popover_edge}; }}
{scope} .asb-row-panel button.asb-copy-done image {{ color: {accent}; }}
{scope} .asb-state, {scope} .dim-label {{ color: {muted}; opacity: 1; }}
{scope} .asb-working {{ color: {accent}; }}
{scope} .asb-message-lit .asb-provider {{ color: {accent}; }}
{scope} .asb-dot, .asb-tooltip.asb-custom .asb-dot {{ background: {accent}; }}
{scope} .asb-dot.asb-question, {scope} .asb-dot.asb-alert {{ background: none; color: {accent}; }}
{scope} .asb-read-button .asb-dot.asb-question, {scope} .asb-read-button .asb-dot.asb-alert, .asb-tooltip.asb-custom .asb-dot.asb-question,
    .asb-tooltip.asb-custom .asb-dot.asb-alert {{ background: {accent}; color: {background}; }}
{scope}:not(.asb-comfortable) .asb-dot.asb-question:not(.asb-passive),
{scope}:not(.asb-comfortable) .asb-dot.asb-alert {{ background: {accent}; color: {background}; }}
{scope} .asb-dot.asb-discard, .asb-tooltip.asb-custom .asb-dot.asb-discard {{ background: none; }}
{scope} .asb-column + .asb-column {{ border-color: transparent; }}
{scope} .asb-number {{ background: {number_fill}; border-color: {number_edge}; color: {text}; }}
{scope} .asb-number.asb-number-pressed {{ background: {accent}; color: {number_pressed}; }}
{scope} .asb-session.asb-hovered, {scope} .asb-session:focus-within {{ background: {highlight}; }}
{scope} entry, {scope} button, {scope} dropdown {{ color: {text}; }}
{scope} button.destructive-action, {scope} button.destructive {{ color: @destructive_color; }}
{scope}.asb-preferences .asb-preferences-nav {{ background: alpha({text}, .04); }}
{scope}.asb-preferences entry, {scope}.asb-preferences button, {scope}.asb-preferences dropdown {{ background: alpha({text}, .08); }}
{scope}.asb-preferences row:selected, {scope}.asb-preferences button:checked {{ background: {accent}; color: {background}; }}
{scope}.asb-preferences button.asb-pet-tile {{ background: alpha({text}, .08); border-color: alpha({text}, .15); }}
{scope}.asb-preferences button.asb-pet-tile:hover {{ background: alpha({text}, .11); }}
{scope}.asb-preferences button.asb-pet-tile:checked {{ background: alpha({text}, .08); color: {text};
    border-color: transparent; box-shadow: inset 0 0 0 2px {accent}; }}
{scope} .asb-pet-check {{ background: {accent}; color: {background}; }}
{scope} .asb-pet-stage {{ background: {background}; border-color: alpha({text}, .15); }}
{scope}.asb-preferences separator {{ background: {divider}; }}
{scope} .asb-read-button {{ color: {accent}; background: transparent; }}
{scope} .asb-session:not(.asb-hovered):not(.asb-key-focus) .asb-read-button .asb-dot:not(.asb-question):not(.asb-alert):not(.asb-stop):not(.asb-discard) {{ box-shadow: 0 0 0 4.5px alpha({text}, .08); }}
{scope} .asb-session.asb-hovered .asb-read-button:not(.asb-passive-indicator):not(.asb-discard-button):not(.asb-read-disc):not(.asb-read-confirmed), {scope} .asb-key-focus .asb-read-button:not(.asb-passive-indicator):not(.asb-discard-button):not(.asb-read-disc):not(.asb-read-confirmed) {{ background: alpha({text}, .08); }}
{scope} .asb-read-button.asb-read-disc {{ background: transparent; }}
{scope} .asb-session.asb-hovered .asb-read-button.asb-read-disc, {scope} .asb-key-focus .asb-read-button.asb-read-disc {{ background: alpha({text}, .08); }}
{scope} .asb-read-button:hover, {scope} .asb-read-button:focus-visible,
{scope} .asb-session .asb-read-button.asb-read-disc:hover, {scope} .asb-session .asb-read-button.asb-read-disc:focus-visible,
{scope} .asb-session .asb-read-button.asb-read-confirmed {{ color: {accent}; background: alpha({accent}, .15); }}
{scope} .asb-read-cue {{ color: {text}; }}
{scope} .asb-read-confirmed .asb-read-cue {{ color: {accent}; }}
{scope} .asb-read-button.asb-passive-indicator {{ background: transparent; }}
{scope} .asb-read-button.asb-discard-button {{ background: transparent; }}
/* The row panel ring sets @accent_color in a more specific rule, so it is named here too. */
{scope} .asb-card-action:focus-visible {{ outline: 2px solid {accent}; outline-offset: -2px; }}
{scope} :focus-visible, {scope} .asb-row-panel .asb-panel-action:focus-visible {{ outline-color: {accent}; }}
{scope} entry:focus-within {{ box-shadow: inset 0 0 0 1px {accent}; }}
{scope} entry selection {{ background: {accent}; color: {background}; }}
{scope} switch:checked, {scope} checkbutton check:checked {{ background: {accent}; border-color: {accent}; }}
{scope} .asb-filter-pill:checked {{ background: {accent}; color: {background}; }}
{scope} .asb-filter-head {{ color: {muted}; }}
{scope} .asb-chip-scroll undershoot.left {{ background: linear-gradient(to right, {background}, alpha({background}, 0)); }}
{scope} .asb-chip-scroll undershoot.right {{ background: linear-gradient(to left, {background}, alpha({background}, 0)); }}
{scope} .asb-drawer-filled .asb-drawer-handle {{ background: {background}; }}
{scope} .asb-drawer-filled:checked .asb-drawer-handle {{ background: {accent}; }}
{scope} .asb-drawer-dot {{ background: {accent}; }}
{scope} .asb-filter-pill:checked .asb-drawer-dot {{ background: {background}; }}
{scope} .asb-drawer-button {{ background: alpha({text}, .08); }}
{scope} .asb-drawer-button.asb-drawer-filled {{ color: {text}; }}
{scope} .asb-drawer-button:hover, {scope} .asb-drawer-button:focus-visible {{ background: alpha({accent}, .15); }}
{scope} .asb-mute-button, {scope} .asb-copy-button {{ background: alpha({text}, .08); }}
{scope} .asb-mute-button:hover, {scope} .asb-mute-button:focus-visible, {scope} .asb-copy-button:hover, {scope} .asb-copy-button:focus-visible {{ background: alpha({accent}, .15); }}
{scope} .asb-copy-button.asb-copy-confirmed {{ color: {accent}; background: alpha({accent}, .15); }}
{scope} .asb-copy-button.asb-copy-off, {scope} .asb-copy-button.asb-copy-off:hover, {scope} .asb-copy-button.asb-copy-off:focus-visible {{ background: none; }}
{scope} .asb-mute-on {{ color: {accent}; }}
{scope} .asb-copy-feedback {{ color: {accent}; }}
{scope} .asb-copy-tag-dot.asb-copy-tag-on {{ background: {accent}; }}
{scope} .asb-session.asb-hovered .asb-corner-wide, {scope} .asb-key-focus .asb-corner-wide {{
    background: linear-gradient(to right, alpha({highlight}, 0), {highlight} 16px); }}
{scope} .asb-session.asb-hovered .asb-corner-wide.asb-corner-tagged, {scope} .asb-key-focus .asb-corner-wide.asb-corner-tagged {{
    background: linear-gradient(to right, alpha({highlight}, 0), {highlight} {POCKET_TAG_FADE}px); }}
"##
        );
        let tip_surface = &self.tip_surface;
        let tip_muted = contrast_floor(muted, text, tip_surface, 4.5);
        let tip_separator = contrast_floor(divider, &tip_muted, tip_surface, 1.6);
        let (tip_border, [tip_pad_v, tip_pad_h, tip_radius]) = (self.tip_border(text), self.tip_sizes());
        let tooltip = format!(
            r##"
tooltip.background {{ background-color: {tip_surface}; color: {text};
    border: 1px solid {tip_border}; border-radius: {tip_radius}px;
    padding: {tip_pad_v}px {tip_pad_h}px; background-clip: padding-box; }}
.asb-tooltip.asb-custom {{ color: {text}; }}
.asb-tooltip.asb-custom .asb-tooltip-muted {{ color: {tip_muted}; }}
.asb-tooltip.asb-custom .dim-label {{ opacity: 1; }}
.asb-tooltip.asb-custom .asb-working {{ color: {accent}; }}
.asb-tooltip.asb-custom .asb-source-badge {{ border-color: {tip_surface}; }}
.asb-tooltip.asb-custom separator {{ background: {tip_separator}; }}
"##
        );
        rules + &tooltip
    }

    fn tip_border(&self, text: &str) -> String {
        edge_color(&self.tip_surface, text, 0.15, &[&self.palette.background, &self.highlight])
    }

    /// The vertical and horizontal padding of a tooltip, and its corner radius.
    fn tip_sizes(&self) -> [i32; 3] {
        [8.0, 10.0, 8.0].map(|px| self.input.zoomed(px))
    }

    fn chat_rules(&self) -> String {
        let base = BASE;
        let ThemeColors { background, text, accent, muted, .. } = self.palette;
        let ActivityPalette { track: chat_track, divider: chat_divider, popup: chat_popup, .. } = &self.chat;
        let scaled = |size| self.input.scaled(size);
        let [px_11, px_12, px_13, px_14] = [11.0, 12.0, 13.0, 14.0].map(scaled);
        let [px_16, px_18, px_20] = [16.0, 18.0, 20.0].map(scaled);
        let headings = MD_HEADING_PX.iter().zip(1..).map(|(px, level)| {
            format!("{base} .asb-chat .chat-h{level} {{ font-size: {}px; }}", scaled(f64::from(*px)))
        });
        let headings = headings.collect::<Vec<_>>().join("\n");
        let code_accent = contrast_floor(accent, text, chat_track, 4.5);
        // Your turns are a quiet band, weaker than a code block.
        let band = &mix_color(background, text, 0.07);
        let [band_muted, band_accent] = [muted, accent].map(|color| contrast_floor(color, text, band, 4.5));
        let error = contrast_floor("#d34b41", text, background, 4.5);
        let [track_muted, popup_muted] =
            [chat_track, chat_popup].map(|surface| contrast_floor(muted, text, surface, 4.5));
        let [selected, selected_off] = [1.7, 1.3].map(|minimum| selected_option_color(background, accent, minimum));
        format!(
            r##"
{base} .asb-chat {{ background: {background}; color: {text}; }}
{base} .asb-chat separator {{ background: {chat_divider}; min-height: 1px; }}
{base} .asb-chat .asb-toolbar .chat-back {{ min-width: 24px; min-height: 24px; padding: 2px; }}
{base} .asb-chat .chat-title {{ font-size: {px_13}px; line-height: {px_16}px; font-weight: 600; }}
{base} .asb-chat .chat-note {{ font-size: {px_12}px; line-height: {px_18}px; color: {muted}; }}
{base} .asb-chat .chat-body {{ font-family: monospace; font-size: {px_13}px; line-height: {px_20}px; }}
{base} .asb-chat .chat-more {{ font-size: {px_11}px; }}
{headings}
{base} .asb-chat .chat-h1, {base} .asb-chat .chat-h2, {base} .asb-chat .chat-h3, {base} .asb-chat .chat-h4, {base} .asb-chat .chat-h5,
{base} .asb-chat .chat-h6 {{ font-family: monospace; font-weight: bold; }}
{base} .asb-chat .chat-marker {{ color: {muted}; }}
{base} .asb-chat .chat-code {{ background: {chat_track}; border: 1px solid {chat_divider}; border-radius: 4px; }}
{base} .asb-chat .chat-code-text {{ font-family: monospace; font-size: {px_12}px; line-height: {px_18}px; }}
{base} .asb-chat .chat-code-toggle {{ min-height: 0; padding-top: 0; padding-bottom: 0; color: {code_accent}; font-size: {px_12}px; }}
{base} .asb-chat .chat-quote-bar {{ background: {chat_popup}; min-width: 2px; }}
{base} .asb-chat .chat-table-cell {{ font-family: monospace; font-size: {px_13}px; }}
{base} .asb-chat .chat-table-head {{ font-weight: 600; }}
{base} .asb-chat separator.chat-table-faint {{ background: alpha({chat_divider}, .45); }}
{base} .asb-chat .chat-sender {{ font-weight: 600; }}
{base} .asb-chat .chat-yours {{ background: {band}; border-top: 1px solid {chat_divider}; border-bottom: 1px solid {chat_divider}; padding: 8px 12px; }}
{base} .asb-chat .chat-yours .chat-note, {base} .asb-chat .chat-yours .chat-marker {{ color: {band_muted}; }}
{base} .asb-chat .chat-yours .chat-note.chat-you {{ color: {text}; }}
{base} .asb-chat .chat-yours link {{ color: {band_accent}; }}
{base} .asb-chat .chat-yours .chat-code {{ background: {background}; }}
{base} .asb-chat .chat-older label {{ color: {accent}; font-size: {px_12}px; line-height: {px_18}px; }}
{base} .asb-chat .chat-jump {{ background: {background}; color: {accent}; border: 1px solid {chat_popup};
    border-radius: 99px; min-width: 48px; min-height: 48px; padding: 0; }}
{base} .asb-chat .chat-jump-dot {{ background: {accent}; border: 2px solid {background}; border-radius: 99px; }}
{base} .asb-chat .chat-field {{ background: {chat_track}; border-radius: 18px; border: 1px solid {chat_popup}; }}
/* The slider of the theme is higher than a field with one line. */
{base} .asb-chat .chat-field scrollbar slider {{ min-height: 12px; }}
{base} .asb-chat .chat-field:focus-within {{ border-color: {muted}; }}
{base} .asb-chat textview, {base} .asb-chat textview text, {base} .asb-chat .chat-placeholder {{ background: transparent; color: {text}; font-size: {px_13}px; line-height: {px_18}px; }}
{base} .asb-chat .chat-placeholder {{ color: {muted}; }}
{base} .asb-chat .chat-error, {base} .asb-chat .chat-error .chat-note, {base} .asb-chat .chat-older.chat-error label {{ color: {error}; }}
{base} .asb-chat .chat-status.chat-error {{ font-size: {px_13}px; line-height: {px_20}px; }}
{base} .asb-chat .suggested-action:not(:disabled) {{ background: {accent}; color: {background}; }}
{base} .asb-chat .chat-send {{ min-width: 0; min-height: 0; padding: 0; }}
{base} .asb-chat .chat-send:disabled {{ background: {chat_track}; color: {track_muted}; }}
{base} .asb-chat .chat-request {{ background: {chat_track}; border-radius: 10px; padding: 10px 12px; }}
{base} .asb-chat .chat-request-title {{ font-size: {px_13}px; line-height: {px_16}px; font-weight: bold; }}
{base} .asb-chat .chat-subtitle, {base} .asb-chat .chat-request-caption {{ font-size: {px_11}px; line-height: {px_14}px; color: {muted}; }}
{base} .asb-chat .chat-request-item {{ font-size: {px_12}px; line-height: {px_16}px; }}
{base} .asb-chat .chat-request-mono {{ font-family: monospace; }}
{base} .asb-chat .chat-option {{ background: {background}; border-radius: 4px; min-height: 48px; padding: 4px 12px; }}
{base} .asb-chat .chat-option.chat-option-first {{ border-top-left-radius: 12px; border-top-right-radius: 12px; }}
{base} .asb-chat .chat-option.chat-option-last {{ border-bottom-left-radius: 12px; border-bottom-right-radius: 12px; }}
{base} .asb-chat .chat-option.chat-option-selected {{ background: {selected}; }}
{base} .asb-chat .chat-option.chat-option-selected:disabled {{ background: {selected_off}; }}
{base} .asb-chat .chat-option:disabled {{ opacity: .72; }}
{base} .asb-chat .chat-option-label {{ font-size: {px_13}px; line-height: {px_16}px; }}
{base} .asb-chat .chat-other {{ min-height: 56px; background: {background}; color: {text}; }}
{base} .asb-chat .chat-request-send {{ min-height: 48px; border-radius: 8px; font-size: {px_13}px; font-weight: bold; }}
{base} .asb-chat .chat-request-send:disabled {{ background: {chat_popup}; color: {popup_muted}; }}
{base} .asb-chat button.chat-request-outline, {base} .asb-chat button.chat-request-outline:disabled {{ background: none; background-color: transparent; box-shadow: none; border: 1px solid {chat_popup}; color: {code_accent}; }}
"##
        )
    }

    fn custom_panel_rules(&self, colors: &ThemeColors) -> String {
        let scope = format!("{BASE}.asb-custom");
        let ThemeColors { text, accent, .. } = colors;
        let RowPanelColors {
            surface: panel_surface,
            edge: panel_edge,
            muted: panel_muted,
            separator: panel_separator,
            ..
        } = &self.panel;
        format!(
            r##"
{scope} popover.asb-row-panel > contents {{ background: {panel_surface}; border-color: {panel_edge};
    box-shadow: 0 2px 8px alpha(black, .35), 0 8px 24px alpha(black, .3); }}
{scope} .asb-row-panel .asb-panel-caption, {scope} .asb-row-panel .dim-label {{ color: {panel_muted}; }}
{scope} .asb-row-panel separator {{ background: {panel_separator}; }}
{scope} toast {{ background: {panel_surface}; color: {text}; border: 1px solid {panel_edge}; border-radius: 12px; }}
{scope} toast button:focus-visible {{ outline-color: {accent}; }}
{scope} .asb-toolbar-button.asb-zoom-badge.asb-zoom-ring {{ box-shadow: inset 0 0 0 2px {accent}; }}
"##
        )
    }

    fn gnome_tooltip_rules(&self) -> String {
        let (tip_border, [tip_pad_v, tip_pad_h, tip_radius]) = (self.tip_border(&self.panel_ink), self.tip_sizes());
        let is_good = |fraction| self.tip_contrast(fraction) >= 4.5;
        let tip_muted_fraction = format_general(first_fraction(72..=100, is_good).unwrap_or(1.0));
        format!(
            r##"
tooltip.background {{ background-color: @popover_bg_color; color: @popover_fg_color;
    border: 1px solid {tip_border}; border-radius: {tip_radius}px;
    padding: {tip_pad_v}px {tip_pad_h}px; background-clip: padding-box; }}
.asb-tooltip .asb-tooltip-muted, .asb-tooltip .dim-label {{ color: mix(@popover_bg_color, @popover_fg_color, {tip_muted_fraction}); opacity: 1; }}
"##
        )
    }

    /// The contrast of a mix of the text on the solid tooltip surface.
    fn tip_contrast(&self, fraction: f64) -> f64 {
        contrast(&mix_color(&self.tip_surface, &self.panel_ink, fraction), &self.tip_surface)
    }

    /// The quiet, limited, view-only, and dismissed rows, the marks of the providers, and the corner buttons.
    fn tone_rules(&self) -> String {
        let base = BASE;
        let (palette, panel, highlight, is_custom) =
            (self.palette, &self.panel, &self.highlight, self.input.is_custom());
        let background = &palette.background;
        let ((quiet_title, title_fraction), (caption_tone, caption_fraction)) =
            quiet_tones(palette, highlight, is_custom);
        // An off tag dot has 3:1 on the card tag: the 12% text plate on the highlight.
        let tag_dot = contrast_floor(&caption_tone, &palette.text, &mix_color(highlight, &palette.text, 0.12), 3.0);
        // A limited row is dimmer than a quiet row: 4.5:1 on the background, and on the highlight while it is shown.
        let (limited, limited_fraction) = dimmest_text(palette, &[background]);
        let (limited_hover, hover_fraction) = dimmest_text(palette, &[background, highlight]);
        let window_mix = |fraction: &str| format!("mix(@window_bg_color, @window_fg_color, {fraction})");
        let [quiet_title, quiet_caption, limited, limited_hover] = if is_custom {
            [quiet_title, caption_tone, limited, limited_hover]
        } else {
            [&float_text(title_fraction), &float_text(caption_fraction), &limited_fraction, &hover_fraction]
                .map(|text| window_mix(text))
        };
        let quiet_ink = if is_custom { &palette.muted } else { &palette.text };
        let quiet_mark = mix_color(background, quiet_ink, caption_fraction * 0.75);
        let quiet_mark = contrast_floor(&quiet_mark, &palette.text, background, 3.0);
        let provider_tone = |ink: &str, fraction: f64, alpha: f64| {
            [background, highlight].into_iter().fold(mix_color(background, ink, fraction * alpha), |tone, surface| {
                contrast_floor(&tone, ink, surface, 3.0)
            })
        };
        let bright = if is_custom { 0.65 } else { 0.55 };
        let [claude_bright, opencode_bright] = [0.75, 0.6].map(|alpha| provider_tone(&palette.text, bright, alpha));
        let [claude_quiet, opencode_quiet] = [0.75, 0.6].map(|alpha| provider_tone(quiet_ink, caption_fraction, alpha));
        let [claude_limited, opencode_limited] = [0.75, 0.6].map(|alpha| provider_tone(&palette.text, 0.4, alpha));
        let corner_floor = provider_tone(&palette.text, 0.0, 1.0);
        // The OpenCode icon of the row panel Open row: 60% of the row icon tone, 3:1 on the panel and, on an open row, its hover tint.
        let ink = &self.panel_ink;
        let panel_opencode = |fraction: f64, surfaces: &[&str]| {
            surfaces.iter().fold(mix_color(&panel.surface, ink, fraction * 0.6), |tone, surface| {
                contrast_floor(&tone, ink, surface, 3.0)
            })
        };
        let (panel_floor, floor_fraction) = &panel.floor;
        let opencode_panel = panel_opencode(1.0, &[&panel.surface, &mix_color(&panel.surface, ink, 0.07)]);
        let opencode_panel_off = panel_opencode(*floor_fraction, &[&panel.surface]);
        // The OpenCode tooltip mark: .6 of the .65 mark opacity, or the weakest opacity with 3:1 on the solid tooltip surface.
        let tip_opencode = first_fraction(39..=65, |fraction| self.tip_contrast(fraction) >= 3.0).unwrap_or(0.65);
        let tip_opencode = format_general(tip_opencode);
        // A drawer row is quiet as a read row, but not while the Drawer pill shows it as unread.
        let quiet =
            &format!("{base} .asb-idle-read.asb-unhovered:not(.asb-limited):not(.asb-drawer-lit):not(:focus-within)");
        // The Grey tone of a view-only row with no attention, in both views; hover and focus bring the normal colors back.
        let calm = ".asb-unhovered:not(.asb-limited):not(.asb-drawer-lit):not(:focus-within)";
        let [view_only, view_only_rest] = &["quiet", "rest"].map(|name| format!("{base} .asb-view-only-{name}{calm}"));
        let dismissed = format!("{base} .asb-session.asb-dismissed");
        let quiet_parts = selectors(
            quiet,
            &[
                " .asb-folder",
                " .asb-state",
                " .asb-age",
                " .asb-where",
                " .asb-mute-glyph",
                " .asb-mute-time",
                " .asb-background",
            ],
        );
        let view_only_parts = selectors(
            view_only,
            &[
                " .asb-folder",
                " .asb-age",
                " .asb-where",
                " .asb-where-icon",
                " .asb-mute-glyph",
                " .asb-mute-time",
                " .asb-background",
            ],
        );
        let limited_scopes = ["", ".asb-hovered", ":focus-within"].map(|state| {
            let parts = [
                " .asb-title",
                " .asb-folder",
                " .asb-state",
                " .asb-age",
                " .asb-limit-clock",
                " .asb-mute-glyph",
                " .asb-mute-time",
                " .asb-where",
                " .asb-where-icon",
                " .asb-background",
            ];
            selectors(&format!("{base} .asb-limited{state}"), &parts)
        });
        let [limited_parts, hovered_parts, focused_parts] = limited_scopes;
        let limited_shown_parts = format!("{hovered_parts}, {focused_parts}");
        let RowPanelColors { muted: panel_muted, dot: panel_dot, .. } = panel;
        let [text, muted, accent, radio] = if is_custom {
            [&palette.text, &palette.muted, &palette.accent, &palette.accent].map(String::as_str)
        } else {
            ["@window_fg_color", "@window_fg_color", "@accent_color", "@accent_bg_color"]
        };
        let mut css = format!(
            r##"
{quiet} .asb-title {{ color: {quiet_title}; opacity: 1; }}
{quiet_parts} {{ color: {quiet_caption}; opacity: 1; }}
{limited_parts} {{ color: {limited}; opacity: 1; }}
{limited_shown_parts} {{ color: {limited_hover}; }}
{base} .asb-limited:not(.asb-message-lit) .asb-provider {{ opacity: .4; }}
/* A view-only first row stays insensitive, in the limited tone (4.5:1) in place of the theme's disabled opacity. */
{base} .asb-row-panel button.asb-panel-where:disabled, {base} .asb-row-panel button.asb-panel-where:disabled * {{
    color: {panel_floor}; opacity: 1; filter: none; -gtk-icon-filter: none; }}
/* Every part of an unavailable row has the same floor tone at full opacity. */
{base} .asb-row-panel button.asb-panel-off image, {base} .asb-row-panel button.asb-panel-off .asb-panel-label,
{base} .asb-row-panel button.asb-panel-off .asb-panel-key {{ color: {panel_floor}; opacity: 1; }}
{base} .asb-row-panel button.asb-panel-off .asb-panel-caption:not(.asb-panel-key),
{base} .asb-row-panel button.asb-panel-where:disabled .asb-panel-caption:not(.asb-panel-key) {{ color: {panel_floor}; opacity: 1; }}
/* The raised row panel surface: its edge, its dim text at 4.5:1, and the Mute tag off dots at 3:1 on their tag. */
{base} .asb-row-panel .dim-label {{ color: {panel_floor}; opacity: 1; }}
{base} .asb-row-panel .asb-mute-tag .asb-copy-tag-dot:not(.asb-copy-tag-on) {{ background: {panel_dot}; }}
/* The Mute time list: a 14 px radio mark in the icon column, and a hover tint on the time tag that opens it. */
{base} .asb-row-panel .asb-radio-mark {{ color: {panel_muted}; }}
{base} .asb-row-panel .asb-radio-mark.asb-radio-on {{ color: {radio}; }}
{base} .asb-row-panel .asb-mute-tag:hover {{ background: alpha({text}, .20); }}
{view_only} .asb-title {{ color: {quiet_title}; opacity: 1; }}
{view_only_parts} {{ color: {quiet_caption}; opacity: 1; }}
{view_only_rest} .asb-state {{ color: {quiet_caption}; opacity: 1; }}
{base} .asb-session .asb-dot.asb-question.asb-passive {{ min-width: 0; min-height: 0; border-radius: 0; background: none;
    color: {quiet_caption}; font-size: 11px; font-weight: 800; }}
{base} .asb-dot.asb-stop, .asb-tooltip .asb-dot.asb-stop {{ background: {quiet_caption}; }}
{base} .asb-dot.asb-discard, .asb-tooltip .asb-dot.asb-discard {{ border-color: {quiet_caption}; }}
{base} .asb-discard-offer .asb-dot.asb-discard {{ border-color: transparent; }}
{base} .asb-discard-offer .asb-discard-cue {{ color: {text}; }}
{base} .asb-pin-button.asb-pinned, {base} .asb-compact-pin {{ color: {quiet_caption}; }}
{base} .asb-session.asb-hovered .asb-pin-button.asb-pinned, {base} .asb-key-focus .asb-pin-button.asb-pinned {{
    background: alpha({text}, .12); color: {text}; }}
{base} .asb-copy-tag-dot:not(.asb-copy-tag-on) {{ background: {tag_dot}; }}
/* Escape with nothing to clear: the corner buttons, the pocket, and the Read cue go; the marks keep their rest look. */
{dismissed} .asb-drawer-button, {dismissed} .asb-mute-button, {dismissed} .asb-copy-button, {dismissed} .asb-pin-button:not(.asb-pinned),
{dismissed} .asb-discard-offer {{ opacity: 0; }}
{dismissed} .asb-corner-wide, {base}.asb-custom .asb-session.asb-dismissed .asb-corner-wide {{ background: none; }}
{dismissed} .asb-read-button.asb-read-disc, {base}.asb-custom .asb-session.asb-dismissed .asb-read-button.asb-read-disc {{ background: transparent; }}
{dismissed} .asb-pin-button.asb-pinned {{ background: none; color: {quiet_caption}; }}
{base} .asb-unread.asb-dismissed:not(.asb-drawer) .asb-read-button .asb-dot {{ opacity: 1; }}
{base} .asb-unread.asb-dismissed:not(.asb-drawer) .asb-read-button .asb-read-cue {{ opacity: 0; }}
{base} .asb-drawer.asb-dismissed:not(.asb-drawer-lit) .asb-read-button {{ opacity: 0; }}
/* Outside the drawer view a drawer permission wait keeps its quiet "?" at rest; on Comfortable hover or key focus the Read cue replaces it. */
{base} .asb-drawer.asb-drawer-wait.asb-unhovered:not(.asb-drawer-lit):not(.asb-key-focus) .asb-read-button,
{base} .asb-drawer.asb-drawer-wait.asb-unhovered:not(.asb-drawer-lit):not(.asb-key-focus) .asb-dot,
{base} .asb-drawer.asb-drawer-wait.asb-dismissed:not(.asb-drawer-lit) .asb-read-button,
{base} .asb-drawer.asb-drawer-wait.asb-dismissed:not(.asb-drawer-lit) .asb-dot,
{base}:not(.asb-comfortable) .asb-drawer.asb-drawer-wait:not(.asb-drawer-lit) .asb-dot {{ opacity: 1; }}
{base} .asb-drawer.asb-drawer-wait.asb-dismissed:not(.asb-drawer-lit) .asb-read-cue {{ opacity: 0; }}
"##
        );
        let px_10_5 = self.input.scaled(10.5);
        css += &format!(
            r##"
{base} .asb-session button.asb-open-chip {{ min-height: 18px; min-width: 0; border-radius: 9px; padding: 0 7px 0 5px;
    font-size: {px_10_5}px; font-weight: 600; color: {text}; background: alpha({text}, .08); }}
{base} .asb-session button.asb-open-chip:hover, {base} .asb-session button.asb-open-chip:focus-visible {{
    color: {accent}; background: alpha({accent}, .15); }}
"##
        );
        let quiet_rows = [quiet, view_only, view_only_rest];
        for row in quiet_rows {
            css += &format!("{row}:not(.asb-message-lit) .asb-provider {{ color: {quiet_caption}; opacity: 1; }}\n");
        }
        css += &format!(
            r##"
{base} .asb-session:not(.asb-message-lit) .asb-provider.asb-claude {{ color: {claude_bright}; opacity: 1; }}
{base} .asb-limited:not(.asb-message-lit) .asb-provider.asb-claude {{ color: {claude_limited}; opacity: 1; }}
{base} .asb-session:not(.asb-message-lit) .asb-provider.asb-opencode {{ color: {opencode_bright}; opacity: 1; }}
{base} .asb-limited:not(.asb-message-lit) .asb-provider.asb-opencode {{ color: {opencode_limited}; opacity: 1; }}
{base} .asb-row-panel button.asb-panel-action image.asb-opencode {{ color: {opencode_panel}; }}
{base} .asb-row-panel button.asb-panel-where:disabled image.asb-opencode {{ color: {opencode_panel_off}; }}
.asb-tooltip .asb-provider.asb-opencode {{ opacity: {tip_opencode}; }}
{base} .asb-session:not(.asb-dismissed) .asb-drawer-button.asb-corner-off,
{base} .asb-session:not(.asb-dismissed) .asb-drawer-button.asb-corner-off * {{ color: {corner_floor}; background: none;
    opacity: 1; filter: none; -gtk-icon-filter: none; }}
{quiet} .asb-pin-button.asb-pinned,
{quiet} .asb-compact-pin,
{quiet} .asb-mute-glyph {{ color: {quiet_mark}; opacity: 1; }}
{quiet} .asb-dot.asb-stop {{ background: {quiet_mark}; }}
{base} .asb-session:not(.asb-idle-read):not(.asb-limited) .asb-state:not(.success):not(.dim-label),
{base} .asb-session.asb-drawer-lit:not(.asb-limited) .asb-state:not(.success) {{ color: {text}; }}
{base} .asb-session.asb-unread.asb-hovered:not(.asb-limited) .asb-state:not(.success) {{ color: {muted}; }}
/* Card hover or key focus: an 8% plate on every corner button, 12% and the text color on an on toggle; the button under the pointer or the focus keeps its tint.
   A passive "?" or stop square is a mark, not a button, so it has no plate. */
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-pin-button:not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-pin-button:not(:hover):not(:focus-visible),
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-read-button.asb-discard-button:not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-read-button.asb-discard-button:not(:hover):not(:focus-visible) {{ background: alpha({text}, .08); }}
{base} .asb-session .asb-read-button.asb-discard-button:hover, {base} .asb-session .asb-read-button.asb-discard-button:focus-visible {{
    background: alpha({accent}, .15); }}
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-pin-button.asb-pinned:not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-pin-button.asb-pinned:not(:hover):not(:focus-visible),
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-read-button.asb-discard-button:not(.asb-discard-offer):not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-read-button.asb-discard-button:not(.asb-discard-offer):not(:hover):not(:focus-visible),
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-drawer-button.asb-drawer-filled:not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-drawer-button.asb-drawer-filled:not(:hover):not(:focus-visible),
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-mute-on:not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-mute-on:not(:hover):not(:focus-visible) {{ background: alpha({text}, .12); color: {text}; }}
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-discard-button:not(.asb-discard-offer) .asb-discard,
{base} .asb-key-focus:not(.asb-dismissed) .asb-discard-button:not(.asb-discard-offer) .asb-discard {{ border-color: {text}; }}
/* The unavailable ring of a remote card: the floor tone of an off corner control, with no plate or hover tint. */
{base} .asb-session .asb-read-button.asb-corner-off, {base} .asb-session .asb-read-button.asb-corner-off:hover,
{base} .asb-session.asb-hovered:not(.asb-dismissed) .asb-read-button.asb-corner-off:not(:hover):not(:focus-visible),
{base} .asb-key-focus:not(.asb-dismissed) .asb-read-button.asb-corner-off:not(:hover):not(:focus-visible) {{ background: none; filter: none; }}
{base} .asb-session .asb-read-button.asb-corner-off .asb-discard-cue {{ color: {corner_floor}; opacity: 1; filter: none; }}
"##
        );
        for row in quiet_rows {
            for (provider, color) in [("claude", &claude_quiet), ("opencode", &opencode_quiet)] {
                css += &format!(
                    "{row}:not(.asb-message-lit) .asb-provider.asb-{provider} {{ color: {color}; opacity: 1; }}\n"
                );
            }
        }
        css
    }
}

/// The style class of a profile badge color.
pub fn badge_class_name(color: &str) -> String {
    format!("asb-badge-{}", color.get(1..).unwrap_or("").to_lowercase())
}

/// The rules of the profile badge colors: each class name with its color, in the order of the first use.
pub fn badge_css(badge_colors: &[(String, String)], [background, highlight]: &[String; 2]) -> String {
    let rules = badge_colors.iter().map(|(name, color)| {
        format!(
            ".asb-source-badge.{name} {{ background: {color}; border-color: {background}; }}
.asb-session.asb-hovered .asb-source-badge.{name}, .asb-session:focus-within .asb-source-badge.{name} {{ border-color: {highlight}; }}
.asb-chip-dot.{name} {{ background: {color}; }}
"
        )
    });
    rules.collect()
}
