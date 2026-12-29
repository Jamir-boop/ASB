//! The time chart widget (`UsageChart`, CSS name `asb-usage-chart`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, pango};

use super::default_palette;
use super::round::nav_key;
use crate::activity::shapes::{activity_layout, alpha_color, snapshot_layout, snapshot_stroke, usage_rect};
use crate::logic::activity_text::{
    ActivityPalette, AxisLayout, Buckets, format_cost, format_tokens, usage_axis_labels,
};
use crate::logic::row::BadReply;
use crate::logic::usage::Metric;
use crate::logic::usage::chart::{
    CHART_KEY_WIDTH, CHART_LABEL, CHART_PLOT, CHART_RING, CHART_TOTAL, ChartHoverChange, ChartSeries, ChartState,
    ChartTextSize, ChartTip, ChartViewport, ChartWeight, CurrentSegmentPlan, SeriesPathPlan,
};
use crate::logic::usage::number::Number;
use crate::logic::usage::round::NavKey;
use crate::ui::callback::{guard, print_error};
use crate::ui::helpers::set_accessible_label;

/// Built `gsk::Path`s mirrored from `ChartPathsPlan`, cached alongside `paths_key`.
#[derive(Default)]
struct BuiltPaths {
    builds: usize,
    paths: Vec<(String, gdk::RGBA, Option<gsk::Path>, Option<gsk::Path>)>,
    current: Vec<(String, gdk::RGBA, gsk::Path, gsk::Path, Option<gsk::Path>)>,
    first_rings: Vec<(String, gdk::RGBA, gsk::Path)>,
    dots: Option<gsk::Path>,
}

/// Built tooltip Pango layouts kept alongside `ChartTip`.
struct BuiltTipLayouts {
    title: pango::Layout,
    names: Vec<pango::Layout>,
    values: Vec<pango::Layout>,
}

/// Value formatter stored on `UsageChart`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChartFormat {
    Cost,
    Tokens,
}

impl ChartFormat {
    pub fn format(self, value: f64) -> Result<String, BadReply> {
        match self {
            Self::Cost => Ok(format_cost(Some(value))),
            Self::Tokens => format_tokens(value),
        }
    }
}

glib::wrapper! {
    /// The time chart: monotone curves, gridlines, end labels or narrow key, hover line, tooltip box, and focus ring.
    pub struct UsageChart(ObjectSubclass<imp::UsageChart>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

mod imp {
    use super::*;

    pub struct UsageChart {
        pub state: RefCell<ChartState>,
        pub format: Cell<ChartFormat>,
        pub palette: RefCell<Rc<ActivityPalette>>,
        pub has_custom_colors: Cell<bool>,
        pub animation: RefCell<Option<adw::TimedAnimation>>,
        pub(super) built_paths: RefCell<BuiltPaths>,
        pub(super) tip_layouts: RefCell<Option<BuiltTipLayouts>>,
        pub drawn: RefCell<Vec<[f64; 4]>>,
    }

    impl Default for UsageChart {
        fn default() -> Self {
            Self {
                state: RefCell::new(ChartState::default()),
                format: Cell::new(ChartFormat::Cost),
                palette: RefCell::new(default_palette()),
                has_custom_colors: Cell::new(false),
                animation: RefCell::new(None),
                built_paths: RefCell::new(BuiltPaths::default()),
                tip_layouts: RefCell::new(None),
                drawn: RefCell::new(Vec::new()),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for UsageChart {
        const NAME: &'static str = "AsbUsageChart";
        type Type = super::UsageChart;
        type ParentType = gtk::Widget;

        fn class_init(class: &mut Self::Class) {
            class.set_css_name("asb-usage-chart");
        }
    }

    impl ObjectImpl for UsageChart {
        fn dispose(&self) {
            if let Some(animation) = self.animation.take() {
                animation.reset();
            }
        }
    }

    impl WidgetImpl for UsageChart {
        fn request_mode(&self) -> gtk::SizeRequestMode {
            gtk::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            guard((0, 0, -1, -1), || {
                if orientation == gtk::Orientation::Horizontal {
                    return (0, 0, -1, -1);
                }
                let height = self.obj().height_for(for_size);
                // PyGObject truncates float return values from do_measure to int (BUS-070).
                let h = height as i32;
                (h, h, -1, -1)
            })
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            guard((), || {
                let obj = self.obj();
                let viewport = ChartViewport { width, height, scale_factor: obj.scale_factor() };
                let fmt = self.format.get();
                let format = |v: f64| fmt.format(v);
                let mut measure = obj.measurer();
                let changed = self.state.borrow_mut().size_allocate(viewport, &format, &mut measure);
                match changed {
                    Ok(true) => {
                        obj.rebuild_tip_layouts();
                        obj.queue_draw();
                    }
                    Ok(false) => {}
                    Err(error) => print_error(error),
                }
            });
        }

        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            guard((), || self.obj().snapshot_all(snapshot));
        }
    }
}

impl UsageChart {
    pub const PLOT: f64 = CHART_PLOT;
    pub const RING: f64 = CHART_RING;
    pub const TOTAL: &'static str = CHART_TOTAL;
    pub const LABEL: &'static str = CHART_LABEL;
    pub const KEY_WIDTH: f64 = CHART_KEY_WIDTH;

    pub fn new() -> Self {
        let chart: Self = glib::Object::builder()
            .property("accessible-role", gtk::AccessibleRole::Img)
            .property("hexpand", true)
            .property("focusable", true)
            .build();
        set_accessible_label(&chart, CHART_LABEL);
        chart.set_text_scale(1.0);

        let motion = gtk::EventControllerMotion::new();
        let weak_move = chart.downgrade();
        motion.connect_motion(move |_ctrl, x, y| {
            guard((), || {
                if let Some(chart) = weak_move.upgrade() {
                    chart.pointer_motion_at(x, y);
                }
            });
        });
        let weak_leave = chart.downgrade();
        motion.connect_leave(move |_ctrl| {
            guard((), || {
                if let Some(chart) = weak_leave.upgrade() {
                    chart.pointer_leave_now();
                }
            });
        });
        chart.add_controller(motion);

        // From the keyboard: Left and Right move the cursor one bucket, Home and End go to the first and the last bucket.
        let keys = gtk::EventControllerKey::new();
        let weak_keys = chart.downgrade();
        keys.connect_key_pressed(move |_ctrl, keyval, _code, _state| {
            guard(glib::Propagation::Proceed, || {
                let Some(chart) = weak_keys.upgrade() else { return glib::Propagation::Proceed };
                let Some(nav) = nav_key(keyval) else { return glib::Propagation::Proceed };
                if chart.key_press(nav) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
            })
        });
        chart.add_controller(keys);

        let focus = gtk::EventControllerFocus::new();
        let weak_focus = chart.downgrade();
        focus.connect_leave(move |_ctrl| {
            guard((), || {
                if let Some(chart) = weak_focus.upgrade() {
                    chart.focus_leave_now();
                }
            });
        });
        chart.add_controller(focus);

        // The chart draws its own focus ring.
        let weak_flags = chart.downgrade();
        chart.connect_state_flags_changed(move |_widget, _previous| {
            guard((), || {
                if let Some(chart) = weak_flags.upgrade() {
                    chart.queue_draw();
                }
            });
        });

        let weak_anim = chart.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            guard((), || {
                if let Some(chart) = weak_anim.upgrade() {
                    chart.imp().state.borrow_mut().advance(value);
                    chart.queue_draw();
                }
            });
        });
        let animation = adw::TimedAnimation::new(&chart, 0.0, 1.0, 220, target);
        animation.set_easing(adw::Easing::Linear);
        chart.imp().animation.replace(Some(animation));
        chart
    }

    pub fn set_palette(&self, palette: Rc<ActivityPalette>, has_custom_colors: bool) {
        self.imp().palette.replace(palette);
        self.imp().has_custom_colors.set(has_custom_colors);
        self.queue_draw();
    }

    fn viewport(&self) -> ChartViewport {
        ChartViewport { width: self.width(), height: self.height(), scale_factor: self.scale_factor() }
    }

    fn text_layout(&self, text: &str, size_pt: f64, weight: ChartWeight, mono: bool) -> pango::Layout {
        let weight = match weight {
            ChartWeight::Normal => pango::Weight::Normal,
            ChartWeight::Semibold => pango::Weight::Semibold,
            ChartWeight::Bold => pango::Weight::Bold,
        };
        activity_layout(self, text, size_pt, weight, mono)
    }

    fn measurer(&self) -> impl FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize + '_ {
        move |text, size_px, weight, mono| {
            let logical = self.text_layout(text, size_px, weight, mono).pixel_extents().1;
            ChartTextSize { width: logical.width(), height: logical.height() }
        }
    }

    pub fn set_text_scale(&self, scale: f64) {
        let viewport = self.viewport();
        let fmt = self.imp().format.get();
        let format = |v: f64| fmt.format(v);
        let mut measure = self.measurer();
        let result = self.imp().state.borrow_mut().set_text_scale(scale, viewport, &format, &mut measure);
        match result {
            Ok(()) => {
                let height = self.imp().state.borrow().height as i32;
                self.rebuild_tip_layouts();
                self.set_size_request(-1, height);
                self.queue_resize();
                self.queue_draw();
            }
            Err(error) => print_error(error),
        }
    }

    pub fn set_data(
        &self,
        series: Vec<ChartSeries>,
        bars: Vec<HashMap<String, Number>>,
        buckets: Buckets,
        metric: Metric,
        animate: bool,
    ) -> Result<(), BadReply> {
        let chart_fmt = match metric {
            Metric::Cost => ChartFormat::Cost,
            Metric::Tokens => ChartFormat::Tokens,
        };
        self.imp().format.set(chart_fmt);
        let has_focus = self.has_focus();
        let viewport = self.viewport();
        let format = |v: f64| chart_fmt.format(v);
        let mut measure = self.measurer();
        let pending = self.imp().state.borrow_mut().prepare_data(
            series,
            bars,
            buckets,
            metric,
            animate,
            has_focus,
            viewport,
            &format,
            &mut measure,
        )?;
        self.rebuild_tip_layouts();
        self.queue_resize();
        let animation = self.imp().animation.borrow().clone();
        // reset() invokes its target with 0.0 when running, so it must run before progress is set (as in Python).
        if let Some(animation) = &animation {
            animation.reset();
        }
        self.imp().state.borrow_mut().progress = if pending.animate { 0.0 } else { 1.0 };
        if pending.animate
            && let Some(animation) = &animation
        {
            animation.play();
        }
        let mut measure = self.measurer();
        let hover_changed =
            self.imp().state.borrow_mut().restore_hover(pending.cursor, viewport, &format, &mut measure)?;
        if hover_changed {
            self.rebuild_tip_layouts();
            let label = self.imp().state.borrow().accessible_label.clone();
            set_accessible_label(self, &label);
        }
        self.queue_draw();
        Ok(())
    }

    pub fn set_now(&self, now_ms: Option<f64>) -> Result<(), BadReply> {
        let viewport = self.viewport();
        let fmt = self.imp().format.get();
        let format = |v: f64| fmt.format(v);
        let mut measure = self.measurer();
        let changed = self.imp().state.borrow_mut().set_now(now_ms, viewport, &format, &mut measure)?;
        if changed {
            self.rebuild_tip_layouts();
            self.queue_resize();
            self.queue_draw();
        }
        Ok(())
    }

    fn update_hover<F>(&self, step: F) -> bool
    where
        F: FnOnce(
            &mut ChartState,
            ChartViewport,
            &dyn Fn(f64) -> Result<String, BadReply>,
            &mut dyn FnMut(&str, f64, ChartWeight, bool) -> ChartTextSize,
        ) -> Result<Option<ChartHoverChange>, BadReply>,
    {
        let viewport = self.viewport();
        let fmt = self.imp().format.get();
        let format = |v: f64| fmt.format(v);
        let mut measure = self.measurer();
        let result = step(&mut self.imp().state.borrow_mut(), viewport, &format, &mut measure);
        match result {
            Ok(Some(change)) => {
                if change.changed {
                    self.rebuild_tip_layouts();
                    let label = self.imp().state.borrow().accessible_label.clone();
                    set_accessible_label(self, &label);
                    self.queue_draw();
                }
                true
            }
            Ok(None) => false,
            Err(error) => {
                print_error(error);
                false
            }
        }
    }

    pub fn set_hover(&self, index: Option<usize>) {
        self.update_hover(|state, viewport, format, measure| {
            state.set_hover(index, viewport, format, measure).map(Some)
        });
    }

    pub fn pointer_motion_at(&self, x: f64, y: f64) {
        self.update_hover(|state, viewport, format, measure| {
            state.pointer_motion(x, y, viewport, format, measure).map(Some)
        });
    }

    pub fn pointer_leave_now(&self) {
        self.update_hover(|state, viewport, format, measure| state.pointer_leave(viewport, format, measure).map(Some));
    }

    pub fn focus_leave_now(&self) {
        self.update_hover(|state, viewport, format, measure| state.focus_leave(viewport, format, measure).map(Some));
    }

    pub fn key_press(&self, key: NavKey) -> bool {
        self.update_hover(|state, viewport, format, measure| state.key_step(key, viewport, format, measure))
    }

    pub fn set_progress_for_test(&self, progress: f64) {
        self.imp().state.borrow_mut().progress = progress;
        self.queue_draw();
    }

    pub fn height_for(&self, width: i32) -> f64 {
        let mut measure = self.measurer();
        match self.imp().state.borrow().height_for(width, &mut measure) {
            Ok(height) => height,
            Err(error) => {
                print_error(error);
                self.imp().state.borrow().height
            }
        }
    }

    pub fn bar_count(&self) -> usize {
        self.imp().state.borrow().bars.len()
    }

    pub fn series_keys(&self) -> Vec<String> {
        self.imp().state.borrow().series.iter().map(|s| s.id.clone()).collect()
    }

    pub fn axis(&self) -> Vec<String> {
        self.imp().state.borrow().axis.clone()
    }

    pub fn sums(&self) -> Vec<Number> {
        self.imp().state.borrow().sums.clone()
    }

    pub fn progress(&self) -> f64 {
        self.imp().state.borrow().progress
    }

    pub fn path_builds(&self) -> usize {
        self.imp().state.borrow().path_builds
    }

    pub fn clear_paths_cache(&self) {
        self.imp().state.borrow_mut().paths_key = None;
    }

    pub fn hover(&self) -> Option<usize> {
        self.imp().state.borrow().hover
    }

    pub fn chart_height(&self) -> f64 {
        self.imp().state.borrow().height
    }

    pub fn bottom(&self) -> f64 {
        self.imp().state.borrow().bottom
    }

    pub fn label_height(&self) -> f64 {
        self.imp().state.borrow().label_height
    }

    pub fn text_scale(&self) -> f64 {
        self.imp().state.borrow().text_scale
    }

    fn rebuild_tip_layouts(&self) {
        let tip = self.imp().state.borrow().tip.clone();
        let text_scale = self.imp().state.borrow().text_scale;
        let layouts = tip.map(|tip| {
            let size12 = 12.0 * text_scale;
            let title = self.text_layout(&tip.title, size12, ChartWeight::Semibold, false);
            let mut names = Vec::with_capacity(tip.rows.len() + 1);
            let mut values = Vec::with_capacity(tip.rows.len() + 1);
            names.push(self.text_layout("Total", size12, ChartWeight::Normal, false));
            values.push(self.text_layout(&tip.total_text, size12, ChartWeight::Normal, true));
            for (label, text) in &tip.rows {
                names.push(self.text_layout(label, size12, ChartWeight::Normal, false));
                values.push(self.text_layout(text, size12, ChartWeight::Normal, true));
            }
            BuiltTipLayouts { title, names, values }
        });
        self.imp().tip_layouts.replace(layouts);
    }

    fn ensure_built_paths(&self, width: i32, accent: &str) -> Result<(), BadReply> {
        let mut measure = self.measurer();
        let rebuilt = self.imp().state.borrow_mut().ensure_paths(width, accent, &mut measure)?;
        let state = self.imp().state.borrow();
        if !rebuilt && state.path_builds == self.imp().built_paths.borrow().builds {
            return Ok(());
        }
        let plan = &state.cached_paths;
        let paths = plan.paths.iter().map(build_series_path).collect();
        let current = plan.current.iter().map(build_current_path).collect();
        let first_rings = plan
            .first_rings
            .iter()
            .map(|r| {
                let b = gsk::PathBuilder::new();
                b.add_circle(&graphene::Point::new(r.point.0 as f32, r.point.1 as f32), 3.0);
                (r.key.clone(), alpha_color(&r.color, 1.0), b.to_path())
            })
            .collect();
        let dots = (!plan.dots.is_empty()).then(|| {
            let b = gsk::PathBuilder::new();
            for &(x, y) in &plan.dots {
                b.add_circle(&graphene::Point::new(x as f32, y as f32), 3.0);
            }
            b.to_path()
        });
        self.imp().built_paths.replace(BuiltPaths { builds: state.path_builds, paths, current, first_rings, dots });
        Ok(())
    }

    fn draw_label(&self, snapshot: &gtk::Snapshot, layout: &pango::Layout, x: f64, y: f64, color: &gdk::RGBA) {
        let extents = layout.pixel_extents().1;
        let lx = x + f64::from(extents.x());
        let ly = y + f64::from(extents.y());
        self.imp().drawn.borrow_mut().push([lx, ly, lx + f64::from(extents.width()), ly + f64::from(extents.height())]);
        snapshot_layout(snapshot, layout, x, y, color);
    }

    fn snapshot_all(&self, snapshot: &gtk::Snapshot) {
        self.imp().drawn.borrow_mut().clear();
        let has_bars = !self.imp().state.borrow().bars.is_empty();
        if has_bars && let Err(error) = self.snapshot_chart(snapshot) {
            print_error(error);
        }
        if self.state_flags().contains(gtk::StateFlags::FOCUS_VISIBLE) {
            // The 2 px accent focus ring with 6 px corners, its inner edge 6 px outside the plot and every label.
            let drawn = self.imp().drawn.borrow();
            let [left, top, right, bottom] = self.imp().state.borrow().ring_box(self.width(), &drawn);
            let rounded = gsk::RoundedRect::from_rect(
                graphene::Rect::new(
                    (left - 2.0) as f32,
                    (top - 2.0) as f32,
                    (right - left + 4.0) as f32,
                    (bottom - top + 4.0) as f32,
                ),
                6.0,
            );
            let accent = alpha_color(&self.imp().palette.borrow().accent, 1.0);
            snapshot.append_border(&rounded, &[2.0; 4], &[accent; 4]);
        }
    }

    fn snapshot_chart(&self, snapshot: &gtk::Snapshot) -> Result<(), crate::logic::row::BadReply> {
        let palette = self.imp().palette.borrow().clone();
        let chart_width = self.width();
        let dim = alpha_color(&palette.dim, 1.0);
        let rule = alpha_color(&palette.rule, 1.0);
        let text = alpha_color(&palette.text, 1.0);

        self.ensure_built_paths(chart_width, &palette.accent)?;

        let state = self.imp().state.borrow();
        let right = state.plot_right(chart_width);
        let s = state.text_scale;

        for line in 0..=state.axis.len() {
            let y = state.y(state.step * line as f64);
            usage_rect(snapshot, state.left, y.floor(), right - state.left, 1.0, &rule, 0.0);
            if line > 0 {
                let layout = self.text_layout(&state.axis[line - 1], 11.0 * s, ChartWeight::Normal, false);
                let extents = layout.pixel_extents().1;
                self.draw_label(
                    snapshot,
                    &layout,
                    state.left - 8.0 - f64::from(extents.width()),
                    y - f64::from(extents.height()) / 2.0,
                    &dim,
                );
            }
        }

        let built = self.imp().built_paths.borrow();
        let background = alpha_color(&palette.win, 1.0);
        for (_key, color, line, area) in &built.paths {
            if line.is_none() {
                if let Some(area) = area {
                    snapshot.append_fill(area, gsk::FillRule::Winding, &background);
                    snapshot_stroke(snapshot, area, 1.5, color, None, gsk::LineCap::Round);
                }
            } else if let Some(area) = area {
                // The Total area: 16% of the accent at the plot top to nothing at the baseline.
                let top_color = color.with_alpha((f64::from(color.alpha()) * 0.16) as f32);
                let bottom_color = color.with_alpha(0.0);
                let stops = [gsk::ColorStop::new(0.0, top_color), gsk::ColorStop::new(1.0, bottom_color)];
                snapshot.push_fill(area, gsk::FillRule::Winding);
                snapshot.append_linear_gradient(
                    &graphene::Rect::new(0.0, state.top as f32, chart_width as f32, (state.bottom - state.top) as f32),
                    &graphene::Point::new(0.0, state.top as f32),
                    &graphene::Point::new(0.0, state.bottom as f32),
                    &stops,
                );
                snapshot.pop();
            }
        }

        // The series are 1.5 px lines and the Total a 2 px line; the current bucket is a dashed segment into a hollow last point.
        let make_stroke = |width: f32| {
            let stroke = gsk::Stroke::new(width);
            stroke.set_line_join(gsk::LineJoin::Round);
            stroke.set_line_cap(gsk::LineCap::Round);
            stroke
        };
        let make_dash = |width: f32| {
            let stroke = gsk::Stroke::new(width);
            stroke.set_dash(&[4.0, 3.0]);
            stroke
        };
        let (stroke_thin, stroke_bold) = (make_stroke(1.5), make_stroke(2.0));
        let (dash_thin, dash_bold) = (make_dash(1.5), make_dash(2.0));
        let ring_stroke = gsk::Stroke::new(1.5);

        let current_map: HashMap<&str, (&gsk::Path, &gsk::Path, Option<&gsk::Path>)> = built
            .current
            .iter()
            .map(|(key, _color, dash, ring, casing)| (key.as_str(), (dash, ring, casing.as_ref())))
            .collect();

        for (key, color, line, _area) in &built.paths {
            let Some(line) = line else { continue };
            let is_total = key == CHART_TOTAL;
            if !line.is_empty() {
                snapshot.append_stroke(line, if is_total { &stroke_bold } else { &stroke_thin }, color);
            }
            if let Some(&(dash, ring, casing)) = current_map.get(key.as_str()) {
                snapshot.append_stroke(dash, if is_total { &dash_bold } else { &dash_thin }, color);
                if is_total && let Some(dots) = &built.dots {
                    snapshot.append_fill(dots, gsk::FillRule::Winding, color);
                }
                if let Some(casing) = casing {
                    snapshot.append_fill(casing, gsk::FillRule::Winding, &background);
                }
                snapshot.append_fill(ring, gsk::FillRule::Winding, &background);
                snapshot.append_stroke(ring, &ring_stroke, color);
            }
        }
        for (_key, color, ring) in &built.first_rings {
            snapshot.append_fill(ring, gsk::FillRule::Winding, &background);
            snapshot.append_stroke(ring, &ring_stroke, color);
        }
        drop(built);

        self.snapshot_labels(snapshot, &state, &palette, chart_width, &dim, &text)?;

        let centers = state.centers(chart_width);
        let mut layouts: HashMap<String, pango::Layout> = HashMap::new();
        let axis_layout = AxisLayout {
            centers: &centers,
            chart_width: f64::from(chart_width) - 8.0 * s,
            step: state.label_step(),
            ends: state.narrow,
            end_gap: 16.0 * s,
        };
        let mut measure_axis = |label: &str| -> f64 {
            let layout = layouts
                .entry(label.to_owned())
                .or_insert_with(|| self.text_layout(label, 11.0 * s, ChartWeight::Normal, false));
            f64::from(layout.pixel_extents().1.width())
        };
        let axis_labels = usage_axis_labels(&state.buckets, &axis_layout, &mut measure_axis)?;
        for item in axis_labels {
            if let Some(layout) = layouts.get(&item.text) {
                let left = (8.0 * s).max(item.left);
                self.draw_label(snapshot, layout, left, state.bottom + 6.0, &dim);
            }
        }

        if let Some(tip) = &state.tip {
            let index = tip.index;
            if let Some(&cx) = centers.get(index) {
                usage_rect(snapshot, cx.floor(), state.top, 1.0, state.bottom - state.top, &dim, 0.0);
                // A 3 px dot on each drawn line at the cursor, over a 1 px casing in the window color.
                let colors = state.colors(&palette.accent);
                for key in state.lines() {
                    let pt = graphene::Point::new(cx as f32, state.value_y(index, key) as f32);
                    let line_color = colors.get(key).copied().unwrap_or(&palette.accent);
                    for (radius, color) in [(4.0f32, palette.win.as_str()), (3.0f32, line_color)] {
                        let dot = gsk::PathBuilder::new();
                        dot.add_circle(&pt, radius);
                        snapshot.append_fill(&dot.to_path(), gsk::FillRule::Winding, &alpha_color(color, 1.0));
                    }
                }
            }
            self.snapshot_tip(snapshot, &state, tip, &palette, &text, &rule);
        }
        Ok(())
    }

    fn snapshot_labels(
        &self,
        snapshot: &gtk::Snapshot,
        state: &ChartState,
        palette: &ActivityPalette,
        chart_width: i32,
        dim: &gdk::RGBA,
        text: &gdk::RGBA,
    ) -> Result<(), crate::logic::row::BadReply> {
        let colors = state.colors(&palette.accent);
        let centers = state.centers(chart_width);
        let right = centers.last().copied().unwrap_or(0.0);
        let last = state.bars.len().saturating_sub(1);
        let mut measure = self.measurer();
        let labels = state.end_labels(chart_width, &mut measure)?;
        let entries = state.key_entries(chart_width, &mut measure)?;
        let place = state.header_place(chart_width, &mut measure)?;
        let dotted = state.dotted_ends(chart_width, &mut measure)?;
        let s = state.text_scale;

        if let Some(place) = place {
            for (line, text_line) in place.lines.iter().enumerate() {
                let layout = self.text_layout(text_line, 11.0 * s, ChartWeight::Normal, false);
                self.draw_label(snapshot, &layout, place.left, place.top + line as f64 * state.label_height, dim);
            }
        }

        let leader = gsk::Stroke::new(1.0);
        for item in &labels {
            let end = state.value_y(last, &item.key);
            let middle = item.top + item.height / 2.0;
            let color = alpha_color(colors.get(item.key.as_str()).copied().unwrap_or(&palette.accent), 1.0);
            if dotted {
                usage_rect(snapshot, item.left - state.dot_room(), middle - 3.0 * s, 6.0 * s, 6.0 * s, &color, 3.0 * s);
            } else if (middle - end).abs() >= 6.0 {
                let builder = gsk::PathBuilder::new();
                builder.move_to((right + 3.75) as f32, end as f32);
                builder.line_to((item.left - 2.0) as f32, middle as f32);
                snapshot.append_stroke(&builder.to_path(), &leader, &color);
            }
            let weight = if item.key == CHART_TOTAL { ChartWeight::Bold } else { ChartWeight::Normal };
            let layout = self.text_layout(&item.text, 11.0 * s, weight, false);
            self.draw_label(snapshot, &layout, item.left, item.top, text);
        }

        let row = state.row_height() as f64;
        for entry in &entries {
            let middle = entry.top + (row - state.label_height) / 2.0;
            let color = alpha_color(colors.get(entry.key.as_str()).copied().unwrap_or(&palette.accent), 1.0);
            usage_rect(snapshot, entry.left, entry.top + (row - 8.0 * s) / 2.0, 8.0 * s, 8.0 * s, &color, 4.0 * s);
            let weight = if entry.key == CHART_TOTAL { ChartWeight::Bold } else { ChartWeight::Normal };
            let figure = self.text_layout(&entry.value, 11.0 * s, weight, true);
            let figure_width = f64::from(figure.pixel_extents().1.width());
            let end = entry.left + entry.width;
            self.draw_label(snapshot, &figure, end - figure_width, middle, text);
            let title = self.text_layout(&entry.name, 11.0 * s, weight, false);
            let avail = 1.0f64.max(end - figure_width - 8.0 - (entry.left + 14.0 * s));
            title.set_width((avail * f64::from(pango::SCALE)) as i32);
            title.set_ellipsize(pango::EllipsizeMode::Middle);
            self.draw_label(snapshot, &title, entry.left + 14.0 * s, middle, text);
        }
        Ok(())
    }

    fn snapshot_tip(
        &self,
        snapshot: &gtk::Snapshot,
        state: &ChartState,
        tip: &ChartTip,
        palette: &ActivityPalette,
        text: &gdk::RGBA,
        rule: &gdk::RGBA,
    ) {
        let [left, top, box_width, box_height] = tip.bounds;
        let bounds = graphene::Rect::new(left as f32, top as f32, box_width as f32, box_height as f32);
        let box_rect = gsk::RoundedRect::from_rect(bounds, 4.0);
        snapshot.append_outset_shadow(&box_rect, &alpha_color("#000000", 0.45), 0.0, 6.0, 0.0, 16.0);
        snapshot.push_rounded_clip(&box_rect);
        // One rule with the menus and popovers in a custom palette; with GNOME colors the tooltip keeps the window color.
        let fill = if self.imp().has_custom_colors.get() { &palette.float } else { &palette.win };
        snapshot.append_color(&alpha_color(fill, 1.0), &bounds);
        snapshot.pop();
        let popup = alpha_color(&palette.popup, 1.0);
        snapshot.append_border(&box_rect, &[1.0; 4], &[popup; 4]);

        let tip_layouts = self.imp().tip_layouts.borrow();
        let Some(layouts) = tip_layouts.as_ref() else { return };
        snapshot_layout(snapshot, &layouts.title, left + 11.0, top + 9.0, text);
        let mut y = top + 9.0 + f64::from(layouts.title.pixel_extents().1.height()) + 4.0;
        let right = left + box_width - 11.0;
        let row = state.row_height() as f64;
        let s = state.text_scale;
        let square = 8.0 * s;
        let start = left + 11.0 + 16.0 * s;
        for (position, (name, value)) in layouts.names.iter().zip(&layouts.values).enumerate() {
            // Total has the accent swatch; each series its color.
            let color = if position == 0 {
                palette.accent.as_str()
            } else {
                tip.colors.get(position - 1).map_or(palette.accent.as_str(), String::as_str)
            };
            usage_rect(snapshot, left + 11.0, y + (row - square) / 2.0, square, square, &alpha_color(color, 1.0), 2.0);
            let name_h = f64::from(name.pixel_extents().1.height());
            snapshot_layout(snapshot, name, start, y + (row - name_h) / 2.0, text);
            let val_ext = value.pixel_extents().1;
            snapshot_layout(
                snapshot,
                value,
                right - f64::from(val_ext.width()),
                y + (row - f64::from(val_ext.height())) / 2.0,
                text,
            );
            y += row;
            if position == 0 {
                // A rule under the Total.
                usage_rect(snapshot, left + 11.0, y + 4.0, box_width - 22.0, 1.0, rule, 0.0);
                y += 9.0;
            }
        }
    }
}

impl Default for UsageChart {
    fn default() -> Self {
        Self::new()
    }
}

fn build_series_path(plan: &SeriesPathPlan) -> (String, gdk::RGBA, Option<gsk::Path>, Option<gsk::Path>) {
    let color = alpha_color(&plan.color, 1.0);
    if let Some((x, y)) = plan.single_point {
        let b = gsk::PathBuilder::new();
        b.add_circle(&graphene::Point::new(x as f32, y as f32), 3.0);
        return (plan.key.clone(), color, None, Some(b.to_path()));
    }
    let Some((sx, sy)) = plan.solid_start else {
        return (plan.key.clone(), color, Some(gsk::PathBuilder::new().to_path()), None);
    };
    let line = gsk::PathBuilder::new();
    let area = gsk::PathBuilder::new();
    line.move_to(sx as f32, sy as f32);
    area.move_to(sx as f32, sy as f32);
    for seg in &plan.solid_segments {
        line.cubic_to(
            seg[1].0 as f32,
            seg[1].1 as f32,
            seg[2].0 as f32,
            seg[2].1 as f32,
            seg[3].0 as f32,
            seg[3].1 as f32,
        );
        area.cubic_to(
            seg[1].0 as f32,
            seg[1].1 as f32,
            seg[2].0 as f32,
            seg[2].1 as f32,
            seg[3].0 as f32,
            seg[3].1 as f32,
        );
    }
    area.line_to(plan.area_end_x as f32, plan.area_bottom as f32);
    area.line_to(plan.area_start_x as f32, plan.area_bottom as f32);
    area.close();
    (plan.key.clone(), color, Some(line.to_path()), plan.has_area.then(|| area.to_path()))
}

fn build_current_path(cur: &CurrentSegmentPlan) -> (String, gdk::RGBA, gsk::Path, gsk::Path, Option<gsk::Path>) {
    let color = alpha_color(&cur.color, 1.0);
    let seg = cur.dash_segment;
    let dash = gsk::PathBuilder::new();
    dash.move_to(seg[0].0 as f32, seg[0].1 as f32);
    dash.cubic_to(seg[1].0 as f32, seg[1].1 as f32, seg[2].0 as f32, seg[2].1 as f32, seg[3].0 as f32, seg[3].1 as f32);
    let end = graphene::Point::new(cur.end_point.0 as f32, cur.end_point.1 as f32);
    let ring = gsk::PathBuilder::new();
    ring.add_circle(&end, cur.ring_radius as f32);
    let casing = cur.casing_radius.map(|radius| {
        let b = gsk::PathBuilder::new();
        b.add_circle(&end, radius as f32);
        b.to_path()
    });
    (cur.key.clone(), color, dash.to_path(), ring.to_path(), casing)
}
