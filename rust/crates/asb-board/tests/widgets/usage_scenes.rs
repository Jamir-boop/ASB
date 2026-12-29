//! Scene comparison of all P14 usage widgets against `tests/fixtures/make-board-usage-parts-scenes.py`.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::LazyLock;

use adw::prelude::*;
use asb_board::logic::activity_text::{ActivityPalette, Buckets, activity_palette, format_cost};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::py;
use asb_board::logic::usage::Metric;
use asb_board::logic::usage::chart::ChartSeries;
use asb_board::logic::usage::number::Number;
use asb_board::logic::usage::parts::BarSegment;
use asb_board::logic::usage::round::RingArc;
use asb_board::usage::chart::UsageChart;
use asb_board::usage::parts::{
    BoldWidthLayout, FactsLabel, KeyLineLayout, LinkedBox, UsageBar, UsageRowLayout, UsageRowWidgets,
};
use asb_board::usage::round::UsageRound;
use asb_core::js;
use gtk::glib::translate::IntoGlib;
use gtk::{gdk, pango};
use serde_json::{Value, json};

use crate::comparison::{accessible_text, clear_style, compare, is_same_environment, short_hash};
use crate::harness::{node, png, run_idle_work, settle};

static DATA: LazyLock<Value> = LazyLock::new(|| {
    let fixture = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/board-usage-parts-scenes.json");
    let file = std::env::var_os("ASB_BOARD_USAGE_SCENES").unwrap_or(fixture.into());
    serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap()
});

thread_local! {
    static USAGE_PROVIDER: gtk::CssProvider = {
        let provider = gtk::CssProvider::new();
        let priority = gtk::STYLE_PROVIDER_PRIORITY_USER + 1;
        gtk::style_context_add_provider_for_display(&gdk::Display::default().unwrap(), &provider, priority);
        provider
    };
}

fn dark_colors() -> ThemeColors {
    ThemeColors {
        background: "#242424".into(),
        text: "#ffffff".into(),
        accent: "#3584e4".into(),
        muted: "#9a9996".into(),
        divider: "#383838".into(),
    }
}

fn light_colors() -> ThemeColors {
    ThemeColors {
        background: "#fafafa".into(),
        text: "#1e1e1e".into(),
        accent: "#3584e4".into(),
        muted: "#5e5c64".into(),
        divider: "#d8d8d8".into(),
    }
}

fn custom_colors() -> ThemeColors {
    ThemeColors {
        background: "#171c22".into(),
        text: "#f0f2f5".into(),
        accent: "#f3c66b".into(),
        muted: "#b8c0cc".into(),
        divider: "#586372".into(),
    }
}

fn usage_css(palette: &ActivityPalette, s: f64) -> String {
    let g = |v: f64| py::format_general(v);
    [
        format!(".asb-usage-row {{ min-height: {}px; border-bottom: 1px solid {}; }}", g(34.0 * s), palette.rule),
        format!(".asb-usage-name {{ font-size: {}px; font-weight: normal; }}", g(13.0 * s)),
        format!(".asb-usage-sub {{ font-size: {}px; color: {}; }}", g(11.0 * s), palette.dim),
        format!(".asb-usage-value {{ font-size: {}px; }}", g(13.0 * s)),
        format!(".asb-usage-small {{ font-size: {}px; }}", g(12.0 * s)),
        ".asb-mono { font-feature-settings: 'tnum' 1; }".into(),
        format!(".asb-dim {{ color: {}; }}", palette.dim),
        format!(".asb-usage-key {{ font-size: {}px; color: {}; }}", g(12.0 * s), palette.text),
        format!(
            ".asb-usage-key-dot {{ min-width: {}px; min-height: {}px; border-radius: 50%; }}",
            g(8.0 * s),
            g(8.0 * s)
        ),
        "asb-usage-round:focus-visible { outline: none; }".into(),
        "asb-usage-chart { outline: none; }".into(),
    ]
    .join("\n")
}

fn set_theme(scheme: adw::ColorScheme, palette: &ActivityPalette, scale: f64) {
    clear_style();
    adw::StyleManager::default().set_color_scheme(scheme);
    USAGE_PROVIDER.with(|provider| provider.load_from_string(&usage_css(palette, scale)));
}

fn clear_usage_css() {
    USAGE_PROVIDER.with(|provider| provider.load_from_string(""));
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
}

fn disable_animations() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
}

fn snapshot_info(widget: &impl IsA<gtk::Widget>) -> (String, String) {
    let parent = widget.parent().unwrap();
    let bounds = widget.compute_bounds(&parent).unwrap();
    let Some(render_node) = node(widget) else {
        return ("-".into(), "-".into());
    };
    let node_hash = short_hash(&render_node.serialize());
    let rect = [
        bounds.x().floor() - 10.0,
        bounds.y().floor() - 10.0,
        widget.width() as f32 + 20.0,
        widget.height() as f32 + 20.0,
    ];
    let png_hash = short_hash(&png(Some(render_node), rect));
    (node_hash, png_hash)
}

fn sizes_str(widget: &impl IsA<gtk::Widget>) -> String {
    let h = gtk::Orientation::Horizontal;
    let v = gtk::Orientation::Vertical;
    let mh = <[i32; 4]>::from(widget.measure(h, -1));
    let mv = <[i32; 4]>::from(widget.measure(v, -1));
    let mw = <[i32; 4]>::from(widget.measure(v, widget.width().max(mh[0])));
    let alloc = [widget.width(), widget.height(), widget.baseline()];
    let join = |slice: &[i32]| slice.iter().map(i32::to_string).collect::<Vec<_>>().join(",");
    format!("{} {} {} {}", join(&alloc), join(&mh), join(&mv), join(&mw))
}

fn describe(widget: &impl IsA<gtk::Widget>) -> String {
    let (nh, ph) = snapshot_info(widget);
    let role = widget.upcast_ref::<gtk::Widget>().accessible_role().into_glib();
    let name = accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).unwrap_or_default();
    format!("{} | r={role} | name={} | node={nh} | png={ph}", sizes_str(widget), json!(name))
}

pub fn the_usage_parts_scenes_are_equal() {
    if !is_same_environment() {
        return;
    }
    disable_animations();
    let themes = [
        ("dark", adw::ColorScheme::ForceDark, dark_colors(), false),
        ("light", adw::ColorScheme::ForceLight, light_colors(), false),
        ("custom", adw::ColorScheme::ForceDark, custom_colors(), true),
    ];

    // 1. LinkedBox + BoldWidthLayout
    let mut linked_lines = Vec::new();
    for (theme_name, scheme, colors, _custom) in &themes {
        let palette = activity_palette(colors);
        set_theme(*scheme, &palette, 1.0);
        let win = gtk::Window::builder().default_width(400).default_height(120).build();
        let box_w = LinkedBox::new();
        box_w.set_valign(gtk::Align::Center);
        box_w.set_halign(gtk::Align::Start);
        box_w.add_css_class("linked");
        let b1 = gtk::ToggleButton::builder().label("Cost").active(true).build();
        let b2 = gtk::ToggleButton::builder().label("Tokens").group(&b1).build();
        for b in [&b1, &b2] {
            b.set_layout_manager(Some(BoldWidthLayout::new()));
            box_w.append(b);
        }
        win.set_child(Some(&box_w));
        win.present();
        settle(&win);
        linked_lines.push(format!(
            "{theme_name}/init: {} || b1={} || b2={}",
            describe(&box_w),
            describe(&b1),
            describe(&b2)
        ));
        b1.grab_focus();
        settle(&win);
        linked_lines.push(format!("{theme_name}/focus1: {}", describe(&box_w)));
        b2.set_active(true);
        b2.grab_focus();
        settle(&win);
        linked_lines.push(format!(
            "{theme_name}/focus2: {} || b1={} || b2={}",
            describe(&box_w),
            describe(&b1),
            describe(&b2)
        ));
        win.destroy();
    }
    compare("linked", &linked_lines, &DATA["linked"]);

    // 2. UsageBar
    let mut bar_lines = Vec::new();
    for (theme_name, scheme, colors, _custom) in &themes {
        let palette = activity_palette(colors);
        set_theme(*scheme, &palette, 1.0);
        let win = gtk::Window::builder().default_width(400).default_height(200).build();
        let col = gtk::Box::new(gtk::Orientation::Vertical, 6);
        let b_track = UsageBar::new(10, Some(&palette.track), -1, 0.0);
        b_track.set_segments(
            [
                BarSegment {
                    value: Number::Float(40.0),
                    color: "#d97757".into(),
                    tip: Some("Desk · Claude: $40.00".into()),
                },
                BarSegment {
                    value: Number::Float(60.0),
                    color: "#c9ccd1".into(),
                    tip: Some("Desk · Codex: $60.00".into()),
                },
            ],
            0.65,
        );
        let b_empty = UsageBar::new(10, Some(&palette.track), -1, 0.0);
        b_empty.set_segments([], 0.0);
        let b_least = UsageBar::new(6, Some(&palette.track), 120, 2.0);
        b_least
            .set_segments([BarSegment { value: Number::Float(1.0), color: palette.accent.clone(), tip: None }], 0.001);
        let b_plain = UsageBar::new(10, None, -1, 0.0);
        b_plain.set_segments(
            [
                BarSegment { value: Number::Float(30.0), color: "#4f8fe0".into(), tip: None },
                BarSegment { value: Number::Float(70.0), color: "#7cc48a".into(), tip: None },
            ],
            1.0,
        );
        for b in [&b_track, &b_empty, &b_least, &b_plain] {
            col.append(b);
        }
        win.set_child(Some(&col));
        win.present();
        settle(&win);
        for (name, b) in [("track", &b_track), ("empty", &b_empty), ("least", &b_least), ("plain", &b_plain)] {
            let hit = match b.segment_at(10.0) {
                Some(idx) => idx.to_string(),
                None => "None".into(),
            };
            let tip = if b.has_tooltip() { "True" } else { "False" };
            bar_lines.push(format!("{theme_name}/{name}: {} | tip={tip} | hit={hit}", describe(b)));
        }
        win.destroy();
    }
    compare("bars", &bar_lines, &DATA["bars"]);

    // 3. FactsLabel
    let mut facts_lines_out = Vec::new();
    let dark_pal = activity_palette(&dark_colors());
    set_theme(adw::ColorScheme::ForceDark, &dark_pal, 1.0);
    let samples = [
        "Offline · seen Oct 25, 14:30",
        "if paid at API prices · without 2 unpriced models",
        "still reading · 2 of 3 machines · without 1 unpriced model",
    ];
    for width in [90, 180, 420] {
        let win = gtk::Window::builder().default_width(width + 40).default_height(240).build();
        let col = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let mut labels = Vec::new();
        for text in samples {
            let lbl = FactsLabel::new();
            lbl.add_css_class("asb-usage-sub");
            lbl.set_label(text);
            col.append(&lbl);
            labels.push(lbl);
        }
        let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(&col).build();
        win.set_child(Some(&clamp));
        win.present();
        settle(&win);
        run_idle_work();
        settle(&win);
        for (idx, lbl) in labels.iter().enumerate() {
            let shown = lbl.upcast_ref::<gtk::Label>().label();
            facts_lines_out.push(format!(
                "w={width}/s={idx}: plain={} | shown={} | {}",
                json!(lbl.label()),
                json!(shown.as_str()),
                describe(lbl)
            ));
        }
        win.destroy();
    }
    compare("facts", &facts_lines_out, &DATA["facts"]);

    // 4. KeyLineLayout
    let mut key_lines_out = Vec::new();
    for scale in [1.0, 1.25, 1.5, 2.0] {
        set_theme(adw::ColorScheme::ForceDark, &dark_pal, scale);
        for width in [140, 260, 360] {
            let win = gtk::Window::builder().default_width(width + 40).default_height(200).build();
            let box_w = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            box_w.set_layout_manager(Some(KeyLineLayout::new(py::round_half_even(12.0 * scale) as i32, 4)));
            for name in ["Codex", "Claude Code", "OpenCode", "Antigravity", "HiddenApp"] {
                let item = gtk::Box::new(gtk::Orientation::Horizontal, py::round_half_even(6.0 * scale) as i32);
                let dot_sz = py::round_half_even(8.0 * scale) as i32;
                let dot =
                    gtk::Box::builder().width_request(dot_sz).height_request(dot_sz).valign(gtk::Align::Center).build();
                dot.add_css_class("asb-usage-key-dot");
                let lbl = gtk::Label::new(Some(name));
                lbl.add_css_class("asb-usage-key");
                item.append(&dot);
                item.append(&lbl);
                if name == "HiddenApp" {
                    item.set_visible(false);
                }
                box_w.append(&item);
            }
            let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(&box_w).build();
            win.set_child(Some(&clamp));
            win.present();
            settle(&win);
            key_lines_out.push(format!("s={}/w={width}: {}", py::float_text(scale), describe(&box_w)));
            win.destroy();
        }
    }
    compare("keyLines", &key_lines_out, &DATA["keyLines"]);

    // 5. UsageRowLayout
    let mut row_lines_out = Vec::new();
    for scale in [1.0, 1.25, 1.5, 2.0] {
        set_theme(adw::ColorScheme::ForceDark, &dark_pal, scale);
        for (small, width) in [(false, 800), (false, 320), (true, 260)] {
            let win = gtk::Window::builder().default_width(width + 40).default_height(240).build();
            let col = gtk::Box::new(gtk::Orientation::Vertical, 0);
            for has_state in [true, false] {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                row.add_css_class("asb-usage-row");
                let slot_sz = py::round_half_even(16.0 * scale) as i32;
                let slot = gtk::Box::builder()
                    .width_request(slot_sz)
                    .height_request(slot_sz)
                    .halign(gtk::Align::Center)
                    .valign(gtk::Align::Center)
                    .build();
                let name = gtk::Label::builder()
                    .label("Studio Workstation Long Name")
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::End)
                    .build();
                name.add_css_class("asb-usage-name");
                let state = has_state.then(|| {
                    let s = FactsLabel::new();
                    s.add_css_class("asb-usage-sub");
                    s.set_label("Offline · seen Oct 25, 14:30");
                    s
                });
                let bar = UsageBar::new(10, Some(&dark_pal.track), -1, 0.0);
                bar.set_segments(
                    [
                        BarSegment { value: Number::Float(60.0), color: "#d97757".into(), tip: None },
                        BarSegment { value: Number::Float(40.0), color: "#c9ccd1".into(), tip: None },
                    ],
                    0.72,
                );
                let value = gtk::Label::builder().label("$1,234.56").xalign(1.0).build();
                value.add_css_class("asb-mono");
                value.add_css_class("asb-usage-value");
                let share = gtk::Label::builder().label("72.0%").xalign(1.0).build();
                share.add_css_class("asb-usage-small");
                share.add_css_class("asb-dim");
                share.add_css_class("asb-mono");

                row.append(&slot);
                row.append(&name);
                if let Some(st) = &state {
                    row.append(st);
                }
                row.append(&bar);
                row.append(&value);
                row.append(&share);
                let layout = UsageRowLayout::new(
                    &UsageRowWidgets {
                        slot: slot.upcast(),
                        name: name.upcast(),
                        state: state.map(Cast::upcast),
                        bar: bar.upcast(),
                        value: value.upcast(),
                        share: share.upcast(),
                    },
                    small,
                    scale,
                );
                layout.set_value_width(py::round_half_even(90.0 * scale) as i32);
                row.set_layout_manager(Some(layout));
                col.append(&row);
            }
            let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(&col).build();
            win.set_child(Some(&clamp));
            win.present();
            settle(&win);
            run_idle_work();
            settle(&win);
            let r0 = col.first_child().unwrap();
            let r1 = r0.next_sibling().unwrap();
            row_lines_out.push(format!(
                "s={}/small={}/w={width}/machine: {}",
                py::float_text(scale),
                i32::from(small),
                describe(&r0)
            ));
            row_lines_out.push(format!(
                "s={}/small={}/w={width}/app: {}",
                py::float_text(scale),
                i32::from(small),
                describe(&r1)
            ));
            win.destroy();
        }
    }
    compare("rows", &row_lines_out, &DATA["rows"]);

    // 6. UsageRound
    let sample_arcs = || -> Vec<RingArc> {
        vec![
            RingArc {
                id: "desk".into(),
                label: "Desk".into(),
                value: 1200.5,
                value_text: format_cost(Some(1200.5)),
                r0: 109.0,
                r1: 131.0,
                a0: -90.0,
                a1: 120.0,
                color: "#b692c3".into(),
                tip: "Desk: $1,200.50, 60.0% of total".into(),
                share: "60.0% of total".into(),
            },
            RingArc {
                id: "desk/claude".into(),
                label: "Claude Code on Desk".into(),
                value: 800.5,
                value_text: format_cost(Some(800.5)),
                r0: 134.0,
                r1: 146.0,
                a0: -90.0,
                a1: 49.0,
                color: "#d97757".into(),
                tip: "Desk · Claude Code: $800.50, 66.7% of Desk".into(),
                share: "66.7% of Desk".into(),
            },
            RingArc {
                id: "desk/codex".into(),
                label: "Codex on Desk".into(),
                value: 400.0,
                value_text: format_cost(Some(400.0)),
                r0: 134.0,
                r1: 146.0,
                a0: 49.6,
                a1: 120.0,
                color: "#c9ccd1".into(),
                tip: "Desk · Codex: $400.00, 33.3% of Desk".into(),
                share: "33.3% of Desk".into(),
            },
            RingArc {
                id: "laptop".into(),
                label: "Laptop".into(),
                value: 800.0,
                value_text: format_cost(Some(800.0)),
                r0: 109.0,
                r1: 131.0,
                a0: 121.5,
                a1: 268.5,
                color: "#7cc48a".into(),
                tip: "Laptop: $800.00, 40.0% of total".into(),
                share: "40.0% of total".into(),
            },
            RingArc {
                id: "laptop/opencode".into(),
                label: "OpenCode on Laptop".into(),
                value: 800.0,
                value_text: format_cost(Some(800.0)),
                r0: 134.0,
                r1: 146.0,
                a0: 121.5,
                a1: 268.5,
                color: "#7d848c".into(),
                tip: "Laptop · OpenCode: $800.00, 100.0% of Laptop".into(),
                share: "100.0% of Laptop".into(),
            },
        ]
    };

    let ring_configs = [
        ("dark", adw::ColorScheme::ForceDark, dark_colors(), 1.0, false, 360),
        ("light", adw::ColorScheme::ForceLight, light_colors(), 1.0, false, 360),
        ("custom", adw::ColorScheme::ForceDark, custom_colors(), 1.0, false, 360),
        ("s125", adw::ColorScheme::ForceDark, dark_colors(), 1.25, true, 290),
        ("s150", adw::ColorScheme::ForceDark, dark_colors(), 1.5, false, 360),
        ("s200", adw::ColorScheme::ForceDark, dark_colors(), 2.0, true, 300),
    ];
    let mut ring_lines_out = Vec::new();
    for (tag, scheme, colors, scale, fill, width) in ring_configs {
        let palette = Rc::new(activity_palette(&colors));
        set_theme(scheme, &palette, scale);
        let win = gtk::Window::builder().default_width(width + 40).default_height(720).build();
        let ring = UsageRound::new();
        ring.set_palette(palette);
        ring.set_text_scale(scale);
        if fill {
            ring.set_fill(320.0 * scale);
        } else {
            ring.set_size(320.0);
        }
        ring.set_arcs(
            sample_arcs(),
            "$2,000.50".into(),
            "if paid at API prices".into(),
            "still\u{00a0}reading · 2\u{00a0}of\u{00a0}3\u{00a0}machines · without\u{00a0}2\u{00a0}unpriced\u{00a0}models".into(),
        );
        let holder = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .width_request(width)
            .halign(gtk::Align::Start)
            .valign(gtk::Align::Start)
            .build();
        holder.append(&ring);
        let scroll = gtk::ScrolledWindow::builder().hscrollbar_policy(gtk::PolicyType::Never).child(&holder).build();
        win.set_child(Some(&scroll));
        win.present();
        settle(&win);
        ring_lines_out.push(format!("{tag}/rest: {}", describe(&ring)));
        ring.set_hover(Some(1));
        ring.set_raised_for_test(0.5);
        settle(&win);
        ring_lines_out.push(format!("{tag}/hover05: {}", describe(&ring)));
        ring.set_raised_for_test(1.0);
        settle(&win);
        ring.set_state_flags(gtk::StateFlags::FOCUS_VISIBLE, false);
        settle(&win);
        ring_lines_out.push(format!("{tag}/hover10_focus: {}", describe(&ring)));
        ring.unset_state_flags(gtk::StateFlags::FOCUS_VISIBLE);
        ring.set_arcs(Vec::new(), "$0.00".into(), "if paid at API prices".into(), String::new());
        settle(&win);
        ring_lines_out.push(format!("{tag}/empty: {}", describe(&ring)));
        win.destroy();
    }
    compare("rings", &ring_lines_out, &DATA["rings"]);

    // 7. UsageChart
    // Local 2026-07-13 00:00 America/New_York (EDT = UTC-4 -> 04:00 UTC)
    let base = js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64;
    let series = vec![
        ChartSeries { id: "codex".into(), label: "Codex".into(), color: "#c9ccd1".into() },
        ChartSeries { id: "claude".into(), label: "Claude Code".into(), color: "#d97757".into() },
        ChartSeries { id: "opencode".into(), label: "OpenCode".into(), color: "#7d848c".into() },
    ];
    let bars7: Vec<HashMap<String, Number>> = (0..7)
        .map(|i| {
            HashMap::from([
                ("codex".into(), Number::Float(20.0 + i as f64 * 5.0)),
                ("claude".into(), Number::Float(35.0 + (i % 3) as f64 * 12.0)),
                ("opencode".into(), Number::Float(10.0 + i as f64 * 2.0)),
            ])
        })
        .collect();
    let buckets7 = Buckets {
        unit: "day".into(),
        starts_ms: (0..7).map(|i| base + i as f64 * 86_400_000.0).collect(),
        first_ms: None,
        now_ms: Some(base + 6.0 * 86_400_000.0 + 16.0 * 3_600_000.0),
    };
    let bars_partial: Vec<HashMap<String, Number>> = [50.0, 80.0, 60.0]
        .into_iter()
        .map(|v| {
            HashMap::from([
                ("codex".into(), Number::Float(v)),
                ("claude".into(), Number::Float(v)),
                ("opencode".into(), Number::Float(v)),
            ])
        })
        .collect();
    let buckets_partial = Buckets {
        unit: "week".into(),
        starts_ms: vec![base, base + 7.0 * 86_400_000.0, base + 14.0 * 86_400_000.0],
        first_ms: Some(base + 3.0 * 86_400_000.0 + 9.0 * 3_600_000.0),
        now_ms: Some(base + 15.0 * 86_400_000.0),
    };
    let chart_configs = [
        ("dark_wide", adw::ColorScheme::ForceDark, dark_colors(), false, 1.0, 860),
        ("light_wide", adw::ColorScheme::ForceLight, light_colors(), false, 1.0, 860),
        ("custom_wide", adw::ColorScheme::ForceDark, custom_colors(), true, 1.0, 860),
        ("dark_narrow", adw::ColorScheme::ForceDark, dark_colors(), false, 1.0, 400),
        ("s125_wide", adw::ColorScheme::ForceDark, dark_colors(), false, 1.25, 860),
        ("s150_narrow", adw::ColorScheme::ForceDark, dark_colors(), false, 1.5, 420),
        ("s200_wide", adw::ColorScheme::ForceDark, dark_colors(), false, 2.0, 1100),
    ];
    let mut chart_lines_out = Vec::new();
    for (tag, scheme, colors, custom, scale, width) in chart_configs {
        let palette = Rc::new(activity_palette(&colors));
        set_theme(scheme, &palette, scale);
        let win = gtk::Window::builder().default_width(width + 40).default_height(500).build();
        let chart = UsageChart::new();
        chart.set_palette(palette, custom);
        chart.set_text_scale(scale);
        chart.set_data(series.clone(), bars7.clone(), buckets7.clone(), Metric::Cost, false).unwrap();
        let clamp = adw::Clamp::builder().maximum_size(width).tightening_threshold(width).child(&chart).build();
        win.set_child(Some(&clamp));
        win.present();
        settle(&win);
        chart_lines_out.push(format!("{tag}/rest: {} | builds={}", describe(&chart), chart.path_builds()));
        chart.set_hover(Some(2));
        settle(&win);
        chart_lines_out.push(format!("{tag}/hover2: {} | builds={}", describe(&chart), chart.path_builds()));
        chart.set_hover(Some(6));
        chart.set_state_flags(gtk::StateFlags::FOCUS_VISIBLE, false);
        settle(&win);
        chart_lines_out.push(format!("{tag}/hover6_focus: {} | builds={}", describe(&chart), chart.path_builds()));
        chart.unset_state_flags(gtk::StateFlags::FOCUS_VISIBLE);
        let bars7_alt: Vec<HashMap<String, Number>> = (0..7)
            .map(|_| {
                HashMap::from([
                    ("codex".into(), Number::Float(60.0)),
                    ("claude".into(), Number::Float(15.0)),
                    ("opencode".into(), Number::Float(40.0)),
                ])
            })
            .collect();
        chart.set_data(series.clone(), bars7_alt, buckets7.clone(), Metric::Cost, true).unwrap();
        chart.set_progress_for_test(0.5);
        settle(&win);
        chart_lines_out.push(format!("{tag}/anim05: {}", describe(&chart)));
        chart.set_hover(None);
        chart.set_data(series.clone(), bars_partial.clone(), buckets_partial.clone(), Metric::Cost, false).unwrap();
        settle(&win);
        chart_lines_out.push(format!("{tag}/partial_dotted: {}", describe(&chart)));
        chart
            .set_data(
                series.clone(),
                vec![bars7[0].clone()],
                Buckets { unit: "day".into(), starts_ms: vec![base], first_ms: None, now_ms: Some(base + 3_600_000.0) },
                Metric::Cost,
                false,
            )
            .unwrap();
        settle(&win);
        chart_lines_out.push(format!("{tag}/single: {}", describe(&chart)));
        chart
            .set_data(
                series.clone(),
                vec![HashMap::new(); 4],
                Buckets {
                    unit: "day".into(),
                    starts_ms: (0..4).map(|i| base + i as f64 * 86_400_000.0).collect(),
                    first_ms: None,
                    now_ms: None,
                },
                Metric::Cost,
                false,
            )
            .unwrap();
        settle(&win);
        chart_lines_out.push(format!("{tag}/zeros: {}", describe(&chart)));
        win.destroy();
    }
    compare("charts", &chart_lines_out, &DATA["charts"]);

    clear_usage_css();
}
