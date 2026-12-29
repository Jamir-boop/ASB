//! Ported `UsageWindowCheck` widget tests (5955, 5988, 6077 parts), animations-off, freed widgets, and 60x9 chart speed check.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use asb_board::logic::activity_text::{
    ACTIVITY_APPS, Buckets, MACHINE_HUES, USAGE_APPS, activity_app_color, activity_app_label, activity_palette,
    format_cost, format_share, format_tokens,
};
use asb_board::logic::colors::ThemeColors;
use asb_board::logic::curve::ease_bars;
use asb_board::logic::py;
use asb_board::logic::usage::chart::ChartSeries;
use asb_board::logic::usage::number::{self, Number};
use asb_board::logic::usage::parts::BarSegment;
use asb_board::logic::usage::round::{NavKey, RingArc};
use asb_board::logic::usage::{Metric, UsageReply, UsageView, usage_ring_note, usage_round_arcs, usage_view};
use asb_board::usage::chart::UsageChart;
use asb_board::usage::parts::{FactsLabel, UsageBar, UsageRowLayout, UsageRowWidgets};
use asb_board::usage::round::UsageRound;
use asb_core::js;
use gtk::gsk;
use serde_json::Value;

use crate::comparison::accessible_text;
use crate::harness::{draw_frames, node, run_for, run_idle_work, settle};

fn load_sample_replies() -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../test/fixtures/activity/usage-sample.json");
    py::json_loads(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn default_palette() -> Rc<asb_board::logic::activity_text::ActivityPalette> {
    Rc::new(activity_palette(&ThemeColors {
        background: "#242424".into(),
        text: "#ffffff".into(),
        accent: "#3584e4".into(),
        muted: "#9a9996".into(),
        divider: "#383838".into(),
    }))
}

fn format_metric(metric: Metric, value: f64) -> String {
    match metric {
        Metric::Cost => format_cost(Some(value)),
        Metric::Tokens => format_tokens(value).unwrap(),
    }
}

fn build_ring_arcs(view: &UsageView) -> Vec<RingArc> {
    let total = view.total.float();
    usage_round_arcs(view)
        .into_iter()
        .map(|arc| {
            let val = arc.value.float();
            let value_text = format_metric(view.metric, val);
            let (id, tip) = match arc.app {
                None => {
                    let share = if total != 0.0 { val / total } else { 0.0 };
                    (arc.machine.clone(), format!("{}: {value_text}, {} of total", arc.label, format_share(share)))
                }
                Some(app) => {
                    let machine = view.machines.iter().find(|m| m.id == arc.machine).unwrap();
                    let mval = machine.value.float();
                    let share = if mval != 0.0 { val / mval } else { 0.0 };
                    (
                        format!("{}/{app}", arc.machine),
                        format!(
                            "{} · {}: {value_text}, {} of {}",
                            machine.name,
                            activity_app_label(app),
                            format_share(share),
                            machine.name
                        ),
                    )
                }
            };
            let share = tip.rsplit(", ").next().unwrap_or("").to_owned();
            RingArc {
                id,
                label: arc.label,
                value: val,
                value_text,
                r0: arc.inner,
                r1: arc.outer,
                a0: arc.start,
                a1: arc.end,
                color: arc.color.into(),
                tip,
                share,
            }
        })
        .collect()
}

fn build_chart_inputs(
    reply_json: &Value,
    view: &UsageView,
    split_machine: bool,
) -> (Vec<ChartSeries>, Vec<HashMap<String, Number>>, Buckets) {
    let series: Vec<ChartSeries> = if split_machine {
        view.machines
            .iter()
            .map(|m| ChartSeries { id: m.id.clone(), label: m.name.clone(), color: m.hue.into() })
            .collect()
    } else {
        let shown: BTreeSet<&str> = view.apps.iter().map(|a| a.id).collect();
        USAGE_APPS
            .iter()
            .copied()
            .chain([""])
            .filter(|app| ACTIVITY_APPS.contains(app) || shown.contains(app))
            .map(|app| ChartSeries {
                id: app.into(),
                label: activity_app_label(app).into(),
                color: activity_app_color(app).into(),
            })
            .collect()
    };
    let bars: Vec<HashMap<String, Number>> = view
        .bars
        .iter()
        .map(|bar| {
            if split_machine {
                bar.machines.iter().map(|(k, v)| (k.clone(), *v)).collect()
            } else {
                bar.apps.iter().map(|(&k, v)| (k.to_owned(), *v)).collect()
            }
        })
        .collect();
    let mut buckets = Buckets::of_reply(reply_json["buckets"].as_object().unwrap());
    buckets.now_ms = reply_json["nowMs"].as_f64();
    (series, bars, buckets)
}

fn spoken(widget: &impl IsA<gtk::Widget>) -> String {
    accessible_text(widget.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).unwrap_or_default()
}

/// How far an arc of the ring is out of its place, in px
fn raise_of(drawing: &gsk::RenderNode) -> f64 {
    if let Some(container) = drawing.downcast_ref::<gsk::ContainerNode>() {
        return (0..container.n_children()).map(|index| raise_of(&container.child(index))).fold(0.0, f64::max);
    }
    let Some(moved) = drawing.downcast_ref::<gsk::TransformNode>() else { return 0.0 };
    let (x, y) = moved.transform().to_translate();
    let distance = f64::from(x).hypot(f64::from(y));
    // A text is farther from the corner.
    let own = if distance < 5.0 { (distance * 1000.0).round() / 1000.0 } else { 0.0 };
    own.max(raise_of(&moved.child()))
}

/// Port of `UsageWindowCheck.test_chart_period_and_metric` (`asb_native_test.py:5955`, P14 widgets in a small test window).
pub fn chart_period_and_metric() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
    let replies = load_sample_replies();
    let all: BTreeSet<String> = ["desk", "laptop", "studio"].into_iter().map(str::to_owned).collect();
    let palette = default_palette();

    let win = gtk::Window::builder().default_width(948).default_height(700).build();
    let box_w = gtk::Box::new(gtk::Orientation::Vertical, 12);
    let round = UsageRound::new();
    let chart = UsageChart::new();
    round.set_palette(palette.clone());
    chart.set_palette(palette, false);
    box_w.append(&round);
    box_w.append(&chart);
    win.set_child(Some(&box_w));
    win.present();

    let r30 = &replies["30d"];
    let view30 = usage_view(&UsageReply::read(r30.as_object().unwrap()).unwrap(), &all, Metric::Cost).unwrap();
    let (series, bars, buckets) = build_chart_inputs(r30, &view30, false);
    chart.set_data(series, bars, buckets, Metric::Cost, false).unwrap();
    round.set_arcs(
        build_ring_arcs(&view30),
        format_cost(Some(view30.total.float())),
        "if paid at API prices".into(),
        usage_ring_note(&view30, false, 3, 3),
    );
    settle(&win);

    assert_eq!(
        accessible_text(chart.upcast_ref(), gtk::ffi::GTK_ACCESSIBLE_PROPERTY_LABEL).as_deref(),
        Some("Usage over time")
    );
    assert_eq!(chart.accessible_role(), gtk::AccessibleRole::Img);
    assert_eq!(chart.bar_count(), 30);
    assert_eq!(chart.height(), chart.chart_height() as i32);
    assert_eq!(chart.chart_height(), chart.bottom() + 6.0 + chart.label_height() + 6.0 * chart.text_scale() + 2.0);
    assert_eq!(chart.axis(), ["$50", "$100", "$150"]);
    assert_eq!(chart.series_keys(), ["codex", "claude", "opencode"]);
    let total_sum = number::sum(chart.sums()).float();
    assert!((total_sum - view30.total.float()).abs() < 0.01);

    // Switch to machine split with animation
    let (m_series, m_bars, m_buckets) = build_chart_inputs(r30, &view30, true);
    chart.set_data(m_series, m_bars, m_buckets, Metric::Cost, true).unwrap();
    assert_eq!(chart.series_keys(), ["desk", "laptop", "studio"]);
    assert_eq!(chart.progress(), 0.0);
    run_for(400);
    assert_eq!(chart.progress(), 1.0);

    // 24h cost
    let r24 = &replies["24h"];
    let view24 = usage_view(&UsageReply::read(r24.as_object().unwrap()).unwrap(), &all, Metric::Cost).unwrap();
    let (s24, b24, bk24) = build_chart_inputs(r24, &view24, true);
    chart.set_data(s24, b24, bk24, Metric::Cost, true).unwrap();
    assert_eq!(chart.bar_count(), 24);

    // 24h tokens
    let view24t = usage_view(&UsageReply::read(r24.as_object().unwrap()).unwrap(), &all, Metric::Tokens).unwrap();
    let (s24t, b24t, bk24t) = build_chart_inputs(r24, &view24t, true);
    chart.set_data(s24t, b24t, bk24t, Metric::Tokens, true).unwrap();
    round.set_arcs(
        build_ring_arcs(&view24t),
        format_tokens(view24t.total.float()).unwrap(),
        "processed tokens".into(),
        usage_ring_note(&view24t, false, 3, 3),
    );
    assert_eq!(round.center(), ("99.4M".into(), "processed tokens".into()));
    assert_eq!(round.note_text(), "");
    assert_eq!(chart.axis(), ["2.5M", "5M", "7.5M", "10M"]);

    // 90d tokens
    let r90 = &replies["90d"];
    let view90t = usage_view(&UsageReply::read(r90.as_object().unwrap()).unwrap(), &all, Metric::Tokens).unwrap();
    let (s90t, b90t, bk90t) = build_chart_inputs(r90, &view90t, true);
    chart.set_data(s90t, b90t, bk90t, Metric::Tokens, false).unwrap();
    round.set_arcs(
        build_ring_arcs(&view90t),
        format_tokens(view90t.total.float()).unwrap(),
        "processed tokens".into(),
        usage_ring_note(&view90t, false, 3, 3),
    );
    let val90 = round.center().0;
    assert!(val90.ends_with('M') || val90.ends_with('B'), "unexpected {val90}");
    assert_eq!(chart.bar_count(), 90);

    win.destroy();
}

/// Port of `UsageWindowCheck.test_a_chip_changes_every_number_and_the_last_stays_on` (`asb_native_test.py:5988`, P14 widgets).
pub fn a_chip_changes_every_number_and_the_last_stays_on() {
    let replies = load_sample_replies();
    let r30 = &replies["30d"];
    let parsed = UsageReply::read(r30.as_object().unwrap()).unwrap();
    let two: BTreeSet<String> = ["desk", "laptop"].into_iter().map(str::to_owned).collect();
    let view = usage_view(&parsed, &two, Metric::Cost).unwrap();

    let win = gtk::Window::builder().default_width(800).default_height(500).build();
    let round = UsageRound::new();
    round.set_palette(default_palette());
    round.set_arcs(
        build_ring_arcs(&view),
        format_cost(Some(view.total.float())),
        "if paid at API prices".into(),
        usage_ring_note(&view, false, 2, 3),
    );
    win.set_child(Some(&round));
    win.present();
    settle(&win);

    assert_eq!(round.center().0, "$2,096.01");
    assert_eq!(round.center().0, format_cost(Some(view.total.float())));
    assert_eq!(view.machines.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(), ["desk", "laptop"]);
    assert!(view.bars.iter().all(|bar| !bar.machines.contains_key("studio")));
    win.destroy();
}

/// Port of `UsageWindowCheck.test_a_split_switch_changes_only_the_chart` (`asb_native_test.py:6077`, P14 chart widget).
pub fn a_split_switch_changes_only_the_chart() {
    let replies = load_sample_replies();
    let r30 = &replies["30d"];
    let all: BTreeSet<String> = ["desk", "laptop", "studio"].into_iter().map(str::to_owned).collect();
    let view = usage_view(&UsageReply::read(r30.as_object().unwrap()).unwrap(), &all, Metric::Cost).unwrap();

    let win = gtk::Window::builder().default_width(900).default_height(300).build();
    let chart = UsageChart::new();
    chart.set_palette(default_palette(), false);
    let (s_app, b_app, bk_app) = build_chart_inputs(r30, &view, false);
    chart.set_data(s_app, b_app, bk_app, Metric::Cost, false).unwrap();
    win.set_child(Some(&chart));
    win.present();
    settle(&win);

    assert_eq!(chart.series_keys(), ["codex", "claude", "opencode"]);
    let (s_mach, b_mach, bk_mach) = build_chart_inputs(r30, &view, true);
    chart.set_data(s_mach, b_mach, bk_mach, Metric::Cost, true).unwrap();
    assert_eq!(chart.series_keys(), ["desk", "laptop", "studio"]);
    // The values of a bucket too, and not the sums
    chart.set_hover(Some(29));
    let values: Vec<_> = view.machines.iter().map(|machine| view.bars[29].machines.get(&machine.id)).collect();
    for (machine, value) in view.machines.iter().zip(values) {
        let line = format!("{} {}", machine.name, format_cost(Some(value.map_or(0.0, |value| value.float()))));
        assert!(spoken(&chart).contains(&line), "{line} in {}", spoken(&chart));
    }
    assert!(!spoken(&chart).contains("Codex"));
    let (s_app2, b_app2, bk_app2) = build_chart_inputs(r30, &view, false);
    chart.set_data(s_app2, b_app2, bk_app2, Metric::Cost, true).unwrap();
    assert_eq!(chart.series_keys(), ["codex", "claude", "opencode"]);
    chart.set_hover(Some(29));
    assert!(spoken(&chart).contains("Codex $") && !spoken(&chart).contains("Desk"));
    win.destroy();
}

/// Animations off in GNOME: `UsageRound` and `UsageChart` jump to end state immediately (`BUS-134`, `BUS-192`).
pub fn animations_off_jump_to_end() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(false);
    }
    let palette = default_palette();
    let win = gtk::Window::builder().default_width(800).default_height(400).build();
    let box_w = gtk::Box::new(gtk::Orientation::Vertical, 8);
    let round = UsageRound::new();
    let chart = UsageChart::new();
    round.set_palette(palette.clone());
    chart.set_palette(palette, false);
    box_w.append(&round);
    box_w.append(&chart);
    win.set_child(Some(&box_w));
    win.present();

    let base = js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64;
    let series = vec![ChartSeries { id: "a".into(), label: "A".into(), color: "#d97757".into() }];
    let buckets =
        Buckets { unit: "day".into(), starts_ms: vec![base, base + 86_400_000.0], first_ms: None, now_ms: None };
    let bars1 =
        vec![HashMap::from([("a".into(), Number::Float(10.0))]), HashMap::from([("a".into(), Number::Float(20.0))])];
    let bars2 =
        vec![HashMap::from([("a".into(), Number::Float(50.0))]), HashMap::from([("a".into(), Number::Float(90.0))])];
    chart.set_data(series.clone(), bars1, buckets.clone(), Metric::Cost, false).unwrap();
    settle(&win);
    chart.set_data(series, bars2, buckets, Metric::Cost, true).unwrap();
    assert_eq!(chart.progress(), 1.0);

    round.set_arcs(
        vec![RingArc {
            id: "m".into(),
            label: "M".into(),
            value: 10.0,
            value_text: "$10.00".into(),
            r0: 109.0,
            r1: 131.0,
            a0: -90.0,
            a1: 270.0,
            color: "#b692c3".into(),
            tip: "M: $10.00, 100.0% of total".into(),
            share: "100.0% of total".into(),
        }],
        "$10.00".into(),
        "if paid at API prices".into(),
        String::new(),
    );
    let raised = || raise_of(&node(&round).unwrap());
    assert_eq!(raised(), 0.0);
    round.set_hover(Some(0));
    assert_eq!(raised(), 4.0);
    settle(&win);
    assert_eq!((round.hover(), raised()), (Some(0), 4.0));

    win.destroy();
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
}

/// Freed widgets: chart during animation with tooltip on, ring during animation, FactsLabel with waiting idle, UsageRowLayout.
pub fn usage_widgets_are_freed() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
    let palette = default_palette();
    let (weak_chart, weak_round, weak_facts, weak_row) = {
        let win = gtk::Window::builder().default_width(800).default_height(500).build();
        let col = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let chart = UsageChart::new();
        let round = UsageRound::new();
        chart.set_palette(palette.clone(), false);
        round.set_palette(palette.clone());

        let facts = FactsLabel::new();
        facts.set_label("Offline · seen Oct 25, 14:30 · extra fact");

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        let name = gtk::Label::new(Some("Desk"));
        let bar = UsageBar::new(10, Some(&palette.track), -1, 0.0);
        bar.set_segments(
            [BarSegment { value: Number::Float(5.0), color: "#d97757".into(), tip: Some("tip".into()) }],
            0.5,
        );
        let value = gtk::Label::new(Some("$5.00"));
        let share = gtk::Label::new(Some("50.0%"));
        row.append(&slot);
        row.append(&name);
        row.append(&facts);
        row.append(&bar);
        row.append(&value);
        row.append(&share);
        let row_layout = UsageRowLayout::new(
            &UsageRowWidgets {
                slot: slot.upcast(),
                name: name.upcast(),
                state: Some(facts.clone().upcast()),
                bar: bar.upcast(),
                value: value.upcast(),
                share: share.upcast(),
            },
            false,
            1.0,
        );
        row_layout.set_value_width(60);
        row.set_layout_manager(Some(row_layout));

        col.append(&chart);
        col.append(&round);
        col.append(&row);
        win.set_child(Some(&col));
        win.present();

        let base = js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64;
        let series = vec![ChartSeries { id: "a".into(), label: "A".into(), color: "#d97757".into() }];
        let buckets =
            Buckets { unit: "day".into(), starts_ms: vec![base, base + 86_400_000.0], first_ms: None, now_ms: None };
        let bars1 = vec![
            HashMap::from([("a".into(), Number::Float(10.0))]),
            HashMap::from([("a".into(), Number::Float(20.0))]),
        ];
        let bars2 = vec![
            HashMap::from([("a".into(), Number::Float(40.0))]),
            HashMap::from([("a".into(), Number::Float(80.0))]),
        ];
        chart.set_data(series.clone(), bars1, buckets.clone(), Metric::Cost, false).unwrap();
        round.set_arcs(
            vec![RingArc {
                id: "m".into(),
                label: "M".into(),
                value: 10.0,
                value_text: "$10.00".into(),
                r0: 109.0,
                r1: 131.0,
                a0: -90.0,
                a1: 270.0,
                color: "#b692c3".into(),
                tip: "M: $10.00, 100.0% of total".into(),
                share: "100.0% of total".into(),
            }],
            "$10.00".into(),
            "if paid at API prices".into(),
            String::new(),
        );
        settle(&win);

        // Start animations, open chart tooltip, and force a narrow allocation so FactsLabel queues an idle
        chart.set_data(series, bars2, buckets, Metric::Cost, true).unwrap();
        chart.set_hover(Some(1));
        round.set_hover(Some(0));
        win.set_default_size(140, 500);
        let weak = (chart.downgrade(), round.downgrade(), facts.downgrade(), row.downgrade());
        win.destroy();
        weak
    };
    run_idle_work();
    assert!(weak_chart.upgrade().is_none(), "UsageChart leaked");
    assert!(weak_round.upgrade().is_none(), "UsageRound leaked");
    assert!(weak_facts.upgrade().is_none(), "FactsLabel leaked");
    assert!(weak_row.upgrade().is_none(), "UsageRow leaked");
}

/// Speed check: one draw of `UsageChart` with 60 buckets and 9 series, and hover draw (no path built).
pub fn chart_speed_60_by_9() {
    let palette = default_palette();
    let win = gtk::Window::builder().default_width(1000).default_height(300).build();
    let chart = UsageChart::new();
    chart.set_palette(palette, false);
    let base = js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64;
    let series: Vec<ChartSeries> = (0..9)
        .map(|i| ChartSeries { id: format!("s{i}"), label: format!("Series {i}"), color: MACHINE_HUES[i % 6].into() })
        .collect();
    let bars: Vec<HashMap<String, Number>> =
        (0..60).map(|i| (0..9).map(|j| (format!("s{j}"), Number::Int((i * 7 + j * 13) % 100 + 1))).collect()).collect();
    let buckets = Buckets {
        unit: "day".into(),
        starts_ms: (0..60).map(|i| base + i as f64 * 86_400_000.0).collect(),
        first_ms: None,
        now_ms: Some(base + 59.0 * 86_400_000.0 + 3_600_000.0),
    };
    chart.set_data(series.clone(), bars.clone(), buckets.clone(), Metric::Cost, false).unwrap();
    let clamp = adw::Clamp::builder().maximum_size(960).tightening_threshold(960).child(&chart).build();
    win.set_child(Some(&clamp));
    win.present();
    settle(&win);

    // Cold draw (invalidate paths_key and GTK's cached node, matching Python `chart.paths_key = None; chart.do_snapshot(snap)`)
    let builds_before = chart.path_builds();
    chart.clear_paths_cache();
    chart.queue_draw();
    let t0 = Instant::now();
    let _cold = node(&chart);
    let cold_ms = t0.elapsed().as_secs_f64() * 1000.0;
    assert_eq!(chart.path_builds(), builds_before + 1);

    // Hover draw (no path built, queue_draw forces real snapshot each time)
    chart.set_hover(Some(30));
    let builds_hover = chart.path_builds();
    let iters = 20;
    let t1 = Instant::now();
    for _ in 0..iters {
        chart.queue_draw();
        let _hover = node(&chart);
    }
    let hover_ms = t1.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);
    assert_eq!(chart.path_builds(), builds_hover);
    println!("rust chart 60x9: cold={cold_ms:.3} ms, hover={hover_ms:.3} ms (path_builds={builds_hover})");
    win.destroy();
}

/// Non-animated `set_data` while an animation is running must leave `progress == 1.0` (`Adw.TimedAnimation.reset()` order).
pub fn chart_non_animated_data_during_animation_sets_progress_1() {
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_enable_animations(true);
    }
    let win = gtk::Window::builder().default_width(800).default_height(300).build();
    let chart = UsageChart::new();
    chart.set_palette(default_palette(), false);
    win.set_child(Some(&chart));
    win.present();

    let base = js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64;
    let series = vec![ChartSeries { id: "a".into(), label: "A".into(), color: "#d97757".into() }];
    let buckets_a =
        Buckets { unit: "day".into(), starts_ms: vec![base, base + 86_400_000.0], first_ms: None, now_ms: None };
    let buckets_b = Buckets {
        unit: "day".into(),
        starts_ms: vec![base, base + 86_400_000.0, base + 2.0 * 86_400_000.0],
        first_ms: None,
        now_ms: None,
    };
    let bars1 =
        vec![HashMap::from([("a".into(), Number::Float(10.0))]), HashMap::from([("a".into(), Number::Float(20.0))])];
    let bars2 =
        vec![HashMap::from([("a".into(), Number::Float(50.0))]), HashMap::from([("a".into(), Number::Float(90.0))])];
    let bars3 = vec![
        HashMap::from([("a".into(), Number::Float(15.0))]),
        HashMap::from([("a".into(), Number::Float(25.0))]),
        HashMap::from([("a".into(), Number::Float(35.0))]),
    ];

    chart.set_data(series.clone(), bars1.clone(), buckets_a.clone(), Metric::Cost, false).unwrap();
    settle(&win);
    assert_eq!(chart.progress(), 1.0);

    // Start animation, then immediately send non-animated data with the same buckets.
    chart.set_data(series.clone(), bars2.clone(), buckets_a.clone(), Metric::Cost, true).unwrap();
    assert_eq!(chart.progress(), 0.0);
    chart.set_data(series.clone(), bars1.clone(), buckets_a.clone(), Metric::Cost, false).unwrap();
    assert_eq!(chart.progress(), 1.0);
    settle(&win);
    assert_eq!(chart.progress(), 1.0);
    let _ = node(&chart);
    run_for(50);
    assert_eq!(chart.progress(), 1.0);

    // Start animation again, then immediately send new buckets (which disables animation even with animate=true).
    chart.set_data(series.clone(), bars2, buckets_a, Metric::Cost, true).unwrap();
    assert_eq!(chart.progress(), 0.0);
    chart.set_data(series, bars3, buckets_b, Metric::Cost, true).unwrap();
    assert_eq!(chart.progress(), 1.0);
    settle(&win);
    assert_eq!(chart.progress(), 1.0);
    let _ = node(&chart);
    run_for(50);
    assert_eq!(chart.progress(), 1.0);

    win.destroy();
}

/// Real-widget error recovery: a failing `set_data` does not panic on next draw, hover, or recovery.
pub fn chart_set_data_error_does_not_panic_on_draw_hover_or_recovery() {
    let win = gtk::Window::builder().default_width(800).default_height(300).build();
    let chart = UsageChart::new();
    chart.set_palette(default_palette(), false);
    win.set_child(Some(&chart));
    win.present();

    let base = js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64;
    let series = vec![ChartSeries { id: "a".into(), label: "A".into(), color: "#d97757".into() }];
    let buckets = Buckets {
        unit: "day".into(),
        starts_ms: vec![base, base + 86_400_000.0, base + 2.0 * 86_400_000.0],
        first_ms: None,
        now_ms: None,
    };
    let bars = vec![
        HashMap::from([("a".into(), Number::Float(10.0))]),
        HashMap::from([("a".into(), Number::Float(20.0))]),
        HashMap::from([("a".into(), Number::Float(30.0))]),
    ];
    chart.set_data(series.clone(), bars.clone(), buckets.clone(), Metric::Cost, false).unwrap();
    chart.set_hover(Some(2));
    settle(&win);

    // Trigger usage_axis error with a shorter bar list and infinity: set_data returns Err (leaving render_chart in P15).
    let bad_buckets = Buckets { unit: "day".into(), starts_ms: vec![base], first_ms: None, now_ms: None };
    let bad_bars = vec![HashMap::from([("a".into(), Number::Float(f64::INFINITY))])];
    assert!(chart.set_data(series.clone(), bad_bars, bad_buckets, Metric::Tokens, false).is_err());

    // set_now also returns Err when the current bucket unit is invalid.
    let bad_unit = Buckets { unit: "decade".into(), starts_ms: vec![base], first_ms: None, now_ms: None };
    assert!(
        chart
            .set_data(
                series.clone(),
                vec![HashMap::from([("a".into(), Number::Float(10.0))])],
                bad_unit,
                Metric::Cost,
                false
            )
            .is_err()
    );
    assert!(chart.set_now(Some(base + 1000.0)).is_err());

    // Restore bad-axis partial state, then check next draw, hover, and leave do not panic.
    let bad_buckets2 = Buckets { unit: "day".into(), starts_ms: vec![base], first_ms: None, now_ms: None };
    let bad_bars2 = vec![HashMap::from([("a".into(), Number::Float(f64::INFINITY))])];
    assert!(chart.set_data(series.clone(), bad_bars2, bad_buckets2, Metric::Tokens, false).is_err());
    let _ = node(&chart);
    chart.pointer_motion_at(200.0, 80.0);
    chart.pointer_leave_now();
    let _ = node(&chart);

    // Subsequent valid set_data and set_now recover cleanly.
    chart.set_data(series, bars, buckets, Metric::Cost, false).unwrap();
    chart.set_now(Some(base + 2.0 * 86_400_000.0 + 3_600_000.0)).unwrap();
    settle(&win);
    assert_eq!(chart.bar_count(), 3);
    assert_eq!(chart.progress(), 1.0);
    let _ = node(&chart);

    win.destroy();
}

const DAY_MS: f64 = 86_400_000.0;

/// A window with a ring of two arcs over a chart with one value for each series and day
struct Pair {
    window: gtk::Window,
    round: UsageRound,
    chart: UsageChart,
    other: gtk::Button,
}

impl Pair {
    fn new(width: i32, has_animations: bool) -> Self {
        gtk::Settings::default().unwrap().set_gtk_enable_animations(has_animations);
        let window = gtk::Window::builder().default_width(width).default_height(700).build();
        let column = gtk::Box::new(gtk::Orientation::Vertical, 8);
        let (round, chart) = (UsageRound::new(), UsageChart::new());
        round.set_palette(default_palette());
        chart.set_palette(default_palette(), false);
        let other = gtk::Button::with_label("Other");
        column.append(&round);
        column.append(&chart);
        column.append(&other);
        window.set_child(Some(&column));
        let arc = |id: &str, a0: f64, a1: f64| RingArc {
            id: id.into(),
            label: id.into(),
            value: 10.0,
            value_text: "$10.00".into(),
            r0: 109.0,
            r1: 131.0,
            a0,
            a1,
            color: "#b692c3".into(),
            tip: format!("{id}: $10.00, 50.0% of total"),
            share: "50.0% of total".into(),
        };
        let arcs = vec![arc("one", -90.0, 88.5), arc("two", 90.0, 268.5)];
        round.set_arcs(arcs, "$20.00".into(), "if paid at API prices".into(), String::new());
        let pair = Self { window, round, chart, other };
        pair.set_values(1, 10.0, false);
        pair.window.present();
        settle(&pair.window);
        // The pointer of the display can be over a widget.
        pair.round.pointer_leave_now();
        pair.chart.pointer_leave_now();
        settle(&pair.window);
        pair
    }

    fn first_day() -> f64 {
        js::utc_ms(2026, 6, 13, 4, 0, 0, 0) as f64
    }

    fn set_values(&self, count: usize, value: f64, animate: bool) {
        let ids = || (0..count).map(|index| format!("series {index}"));
        let series = ids().map(|id| ChartSeries { label: id.clone(), id, color: "#d97757".into() }).collect();
        let bar = |share: f64| ids().map(|id| (id, Number::Float(value * share))).collect::<HashMap<_, _>>();
        let starts_ms = (0..4).map(|day| Self::first_day() + f64::from(day) * DAY_MS).collect();
        let buckets = Buckets { unit: "day".into(), starts_ms, first_ms: None, now_ms: None };
        let bars = vec![bar(1.0), bar(0.5), bar(2.0), bar(1.5)];
        self.chart.set_data(series, bars, buckets, Metric::Cost, animate).unwrap();
    }

    /// The time from the start of the work and a value, for each frame
    fn frames(&self, work: impl Fn(), value: impl Fn(&Self) -> f64) -> Vec<(f64, f64)> {
        let clock = self.window.frame_clock().unwrap();
        let (start, mut found) = (clock.frame_time() / 1000, Vec::new());
        work();
        while found.last().is_none_or(|(time, _)| *time < 300.0) {
            draw_frames(&self.window, 1);
            found.push(((clock.frame_time() / 1000 - start) as f64, value(self)));
            assert!(found.len() < 2000, "the clock stands still");
        }
        found
    }
}

impl Drop for Pair {
    fn drop(&mut self) {
        self.window.destroy();
        gtk::Settings::default().unwrap().set_gtk_enable_animations(true);
    }
}

/// GTK keeps the drawing and the size of a widget until the widget asks for new ones.
pub fn a_change_of_a_usage_widget_draws_and_measures_it_again() {
    let pair = Pair::new(300, false);
    let Pair { window, round, chart, .. } = &pair;
    let drawing = |widget: &gtk::Widget| node(widget).map(|node| node.serialize().to_vec());
    let assert_drawn = |name: &str, widget: &gtk::Widget, change: &dyn Fn()| {
        settle(window);
        let before = drawing(widget);
        change();
        settle(window);
        assert_ne!(drawing(widget), before, "{name}");
    };
    let bar = UsageBar::new(10, Some("#444444"), -1, 0.0);
    window.child().and_downcast::<gtk::Box>().unwrap().append(&bar);
    let segment = BarSegment { value: Number::Int(1), color: "#d97757".into(), tip: None };
    assert_drawn("segments", bar.upcast_ref(), &|| bar.set_segments([segment.clone()], 0.5));
    let now = Pair::first_day() + 3.5 * DAY_MS;
    assert_drawn("reply time", chart.upcast_ref(), &|| chart.set_now(Some(now)).unwrap());
    assert_drawn("chart hover", chart.upcast_ref(), &|| chart.set_hover(Some(1)));
    assert_drawn("chart values", chart.upcast_ref(), &|| pair.set_values(1, 30.0, false));
    assert_drawn("ring hover", round.upcast_ref(), &|| round.set_hover(Some(1)));
    // The chart draws its focus ring itself.
    pair.other.grab_focus();
    assert_drawn("focus", chart.upcast_ref(), &|| {
        chart.set_state_flags(gtk::StateFlags::FOCUSED | gtk::StateFlags::FOCUS_VISIBLE, false);
    });
    chart.unset_state_flags(gtk::StateFlags::FOCUSED | gtk::StateFlags::FOCUS_VISIBLE);

    let height = |widget: &gtk::Widget| {
        settle(window);
        widget.height()
    };
    let ring_height = height(round.upcast_ref());
    round.set_halign(gtk::Align::Fill);
    round.set_fill(200.0);
    assert_eq!((ring_height, height(round.upcast_ref())), (320, 200));
    round.set_size(260.0);
    assert_eq!(height(round.upcast_ref()), 260);
    // More series need more lines of the key under a narrow chart.
    let chart_height = height(chart.upcast_ref());
    pair.set_values(9, 30.0, false);
    assert!(height(chart.upcast_ref()) > chart_height);
}

/// The focus takes the cursor of the keyboard with it, and never the one of the pointer.
pub fn a_focus_leave_keeps_the_cursor_of_the_pointer() {
    let pair = Pair::new(800, false);
    let Pair { window, round, chart, other } = &pair;
    let hovers = || (round.hover(), chart.hover());
    round.grab_focus();
    round.pointer_motion_at(160.0 + 120.0, 160.0);
    assert_eq!(hovers(), (Some(0), None));
    chart.grab_focus();
    chart.pointer_motion_at(f64::from(chart.width()) / 2.0, 60.0);
    assert_eq!(hovers().0, Some(0));
    assert!(hovers().1.is_some());
    other.grab_focus();
    settle(window);
    assert_eq!(hovers().0, Some(0));
    assert!(hovers().1.is_some());
    round.pointer_leave_now();
    chart.pointer_leave_now();
    assert_eq!(hovers(), (None, None));
    round.grab_focus();
    assert!(round.key_press(NavKey::Right));
    assert_eq!(hovers(), (Some(0), None));
    chart.grab_focus();
    assert!(chart.key_press(NavKey::Right));
    assert_eq!(hovers(), (None, Some(3)));
    other.grab_focus();
    assert_eq!(hovers(), (None, None));
}

/// The raise of an arc takes 150 ms with `ease-out-cubic`, and the growth of the chart 220 ms with its own curve.
pub fn the_animations_have_their_time_and_their_curve() {
    let pair = Pair::new(800, true);
    let check = |name: &str, length: f64, ease: &dyn Fn(f64) -> f64, frames: Vec<(f64, f64)>| {
        let wanted = |time: f64| ease((time / length).clamp(0.0, 1.0));
        let middle = frames.iter().filter(|(time, _)| (10.0..length - 20.0).contains(time)).count();
        assert!(middle > 2, "{name}: {frames:?}");
        for (time, value) in &frames {
            // The clock counts whole ms.
            let range = wanted(time - 2.0) - 0.002..=wanted(time + 2.0) + 0.002;
            assert!(range.contains(value), "{name} at {time} ms: {value} is not in {range:?}");
        }
    };
    let raise = pair.frames(|| pair.round.set_hover(Some(0)), |pair| raise_of(&node(&pair.round).unwrap()) / 4.0);
    check("raise", 150.0, &|share| 1.0 - (1.0 - share).powi(3), raise);
    let growth = pair.frames(|| pair.set_values(1, 40.0, true), |pair| pair.chart.progress());
    check("growth", 220.0, &ease_bars, growth);
}
