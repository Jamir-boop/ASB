//! The Usage window next to 1.26.0: the programs of `tests/fixtures/make-board-usage-window.py`, step by step.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use asb_board::activity::window::{ActivityStart, SyncFetch};
use asb_board::logic::row::Row;
use asb_board::logic::usage::number::Number;
use asb_board::logic::usage::parts::BarSegment;
use asb_board::logic::usage::tables::model_plan;
use asb_board::logic::usage::usage_round_arcs;
use asb_board::logic::usage::window::{
    RowPlan, chart_bars, chart_series, overview_rows, ring_plan, scan_plan, totals_plan,
};
use asb_board::usage::window::UsageWindow;
use gtk::glib::translate::IntoGlib;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::comparison::{accessible_text, clear_style, is_same_environment, short_hash};
use crate::harness::{node, run_idle_work, settle};
use crate::messages_scenes::{NOW_MS, NoBoard, colors, map_of, number, quoted, set_text_scale};

const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
const MIDNIGHT: i64 = NOW_MS - 11 * HOUR - 30 * 60_000;
const PARTS: [&str; 4] = ["cacheRead", "cacheWrite", "uncached", "output"];
const APPS: [&str; 8] = ["codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode", "mystery"];
const MAKERS: [Option<&str>; 8] = [
    Some("OpenAI"),
    Some("Anthropic"),
    Some("Google"),
    Some("MiniMax"),
    Some("Z.ai & <co>"),
    Some("Other"),
    Some(""),
    None,
];
const MODELS: [&str; 7] = [
    "gpt-6.1-codex",
    "claude-opus-5-5",
    "vendor/model:free",
    "a-very-long-model-name-that-does-not-fit-its-column",
    "gemini-3.5-pro",
    "<b>model</b>",
    "x",
];
const TITLES: [&str; 8] = [
    "docs",
    "release-plan",
    "a very long session title that no column can hold in one line",
    "emoji \u{1f600} title",
    "<b>markup</b> & more",
    "",
    "two  spaces",
    "日本語のセッション",
];

/// The numbers of the generator
struct Numbers(u64);

impl Numbers {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 = (self.0 * 1_103_515_245 + 12_345) % (1 << 31);
        (self.0 >> 8) % limit
    }
}

fn reply_starts(reply: &Value, period: &str) -> (Value, Vec<i64>) {
    let (unit, count, size) = match period {
        "all" => return (reply["unit"].clone(), serde_json::from_value(reply["startsMs"].clone()).unwrap()),
        "24h" => {
            let last = NOW_MS - NOW_MS % HOUR;
            return (json!("hour"), (0..24).map(|index| last - (23 - index) * HOUR).collect());
        }
        "7d" => ("day", 7, DAY),
        "30d" => ("day", 30, DAY),
        _ => ("week", 13, 7 * DAY),
    };
    (json!(unit), (0..count).map(|index| MIDNIGHT - (count - 1 - index) * size).collect())
}

/// The tokens and the cost of a record or a session
fn make_amount(numbers: &mut Numbers, model: u64, is_priced: bool, size: u64) -> (Value, Value) {
    let tokens = PARTS.map(|_| {
        let digits = numbers.below(size);
        numbers.below(10_u64.pow(digits as u32))
    });
    let row = |values: [Value; 4]| Row::from_iter(PARTS.map(String::from).into_iter().zip(values));
    let token_row = Value::Object(row(tokens.map(Value::from)));
    if !is_priced {
        return (token_row, if model % 13 == 5 { json!({}) } else { Value::Null });
    }
    let rate = model % 7 + 1;
    let savings = (tokens[0] * 3) as f64 / 1_000_000.0;
    let mut cost;
    if model % 11 == 1 {
        let costs = tokens.map(|count| count * rate);
        cost = row(costs.map(Value::from));
        cost.insert("total".into(), json!(costs.iter().sum::<u64>()));
    } else {
        let costs = tokens.map(|count| (count * rate) as f64 / 100_000.0);
        cost = row(costs.map(Value::from));
        cost.insert("total".into(), json!(costs[0] + costs[1] + costs[2] + costs[3]));
    }
    cost.insert("savings".into(), json!(savings));
    (token_row, Value::Object(cost))
}

/// The reply of the made-up engine
pub fn make_reply(reply: &Value, period: &str, later: i64) -> Row {
    let count = |key: &str| reply[key].as_u64().unwrap();
    let (unit, starts) = reply_starts(reply, period);
    let mut ids: Vec<&str> =
        reply["machines"].as_array().unwrap().iter().map(|machine| machine["machineId"].as_str().unwrap()).collect();
    ids.push("ffffffffffffffff");
    let mut numbers = Numbers(count("seed"));
    let keep = match period {
        "24h" => 30,
        "7d" => 60,
        "30d" => 80,
        "90d" => 95,
        _ => 100,
    };
    let is_priced = |model: u64| (model * 37 + count("seed")) % 100 < count("priced");
    let (mut records, mut sessions) = (Vec::new(), Vec::new());
    for index in 0..count("records") {
        let model = if index < count("models") { index } else { numbers.below(count("models")) };
        let machine = ids[numbers.below(ids.len() as u64) as usize];
        let bucket = numbers.below(1 << 20) % (starts.len() as u64 + 1);
        let app = APPS[numbers.below(count("apps")) as usize];
        let maker = MAKERS[numbers.below(8) as usize];
        let (tokens, cost) = make_amount(&mut numbers, model, is_priced(model), count("size"));
        if numbers.below(100) < keep {
            let name = format!("{}-{model}", MODELS[(model % 7) as usize]);
            records.push(json!({
                "machineId": machine, "bucket": bucket, "app": app, "model": name, "maker": maker, "tokens": tokens, "cost": cost,
            }));
        }
    }
    if reply["hasBadRecord"] == true
        && let Some(record) = records.last_mut()
    {
        record["tokens"]["output"] = Value::Null;
    }
    for index in 0..count("sessions") {
        let model = numbers.below(50);
        let machine = ids[numbers.below(ids.len() as u64) as usize];
        let app = APPS[numbers.below(8) as usize];
        let (tokens, cost) = make_amount(&mut numbers, model, is_priced(model), count("size"));
        let end = if index % 5 == 0 { String::new() } else { format!(" {index}") };
        let title = format!("{}{end}", TITLES[numbers.below(8) as usize]);
        let total = cost.get("total").cloned().unwrap_or_default();
        let mut row = json!({
            "id": format!("s{index}"), "machineId": machine, "app": app, "title": title, "tokens": tokens, "cost": total,
        });
        if total.is_null() {
            row["unpriced"] = json!(true);
        }
        if numbers.below(100) < keep {
            sessions.push(row);
        }
    }
    let of_machine = |id: &str| sessions.iter().filter(|row| row["machineId"] == id).count() as u64;
    let counts = ids.iter().map(|id| (String::from(*id), json!(of_machine(id) + count("moreSessions"))));
    let counts = Value::Object(counts.collect());
    let mut data = json!({
        "period": period, "nowMs": reply["nowMs"].as_i64().unwrap() + later, "buckets": {"unit": unit, "startsMs": starts},
        "machines": reply["machines"], "records": records, "sessions": {"rows": sessions, "counts": counts}, "scan": reply["scan"],
        "prices": reply["prices"],
    });
    if period == "all" {
        data["buckets"]["firstMs"] = reply["firstMs"].clone();
    }
    if reply["hasUntied"] == true {
        data["sessions"]["none"] = json!({ids[0]: {"tokens": {"cacheRead": 5, "output": 7}}});
    }
    let mut data = map_of(data);
    if count("sessions") == 0 {
        data.remove("sessions");
    }
    data
}

/// The made-up engine of the generator
struct State {
    program: Value,
    reply: usize,
    later: i64,
    routes: Vec<String>,
    error: Option<String>,
}

fn fetch_reply(state: &mut State, route: &str) -> Result<Row, String> {
    state.routes.push(route.into());
    if let Some(error) = &state.error {
        return Err(error.clone());
    }
    let (_, period) = route.split_once("?period=").unwrap();
    Ok(make_reply(&state.program["replies"][state.reply], period, state.later))
}

/// An empty name is the same as none for a screen reader.
fn spoken(widget: &gtk::Widget, property: gtk::AccessibleProperty) -> String {
    quoted(accessible_text(widget, property.into_glib()).filter(|text| !text.is_empty()).as_deref())
}

/// One line for each widget. The scrollbars fade by themselves, so they have none.
fn dump(widget: &gtk::Widget, is_mapped: bool, depth: usize, lines: &mut Vec<String>) {
    if widget.is::<gtk::Scrollbar>() {
        return;
    }
    let parent = widget.parent().unwrap();
    let mut classes: Vec<String> = widget.css_classes().iter().map(ToString::to_string).collect();
    for class in &mut classes {
        if class.strip_prefix("asb-activity-").is_some_and(|end| end.bytes().all(|byte| byte.is_ascii_digit())) {
            *class = "asb-activity-N".into();
        }
    }
    classes.sort();
    // A popover has a surface of its own, and the window system chooses its place.
    let has_place = is_mapped && !widget.is::<gtk::Popover>();
    let bounds = has_place.then(|| widget.compute_bounds(&parent)).flatten().map_or_else(
        || "-".into(),
        |place| [place.x(), place.y(), place.width(), place.height()].map(number).join(" "),
    );
    let flag = i32::from;
    let is_new = widget.widget_name() != "old";
    widget.set_widget_name("old");
    let mut parts = vec![
        format!("{}{} [{}] {bounds}", "  ".repeat(depth), widget.css_name(), classes.join(" ")),
        format!(
            "n{}v{}m{}s{}t{}f{}r{}",
            flag(is_new),
            flag(widget.get_visible()),
            flag(widget.is_mapped()),
            flag(widget.get_sensitive()),
            flag(widget.can_target()),
            flag(widget.is_focusable()),
            widget.accessible_role().into_glib()
        ),
        format!(
            "{},{},{},{}",
            widget.halign().into_glib(),
            widget.valign().into_glib(),
            flag(widget.hexpands()),
            flag(widget.vexpands())
        ),
        format!("{},{},{},{}", widget.margin_start(), widget.margin_end(), widget.margin_top(), widget.margin_bottom()),
        format!("{},{}", widget.size_request().0, widget.size_request().1),
        quoted(widget.tooltip_text().as_deref()),
        spoken(widget, gtk::AccessibleProperty::Label),
        spoken(widget, gtk::AccessibleProperty::Description),
    ];
    if let Some(label) = widget.downcast_ref::<gtk::Label>() {
        parts.push(format!(
            "{} {},{},{},{},{},{},{},{},{} {}",
            quoted(Some(&label.label())),
            label.ellipsize().into_glib(),
            flag(label.wraps()),
            label.wrap_mode().into_glib(),
            label.natural_wrap_mode().into_glib(),
            label.width_chars(),
            label.max_width_chars(),
            label.justify().into_glib(),
            number(label.xalign()),
            flag(label.is_selectable()),
            label.attributes().map_or_else(|| "-".into(), |attributes| attributes.to_str())
        ));
    }
    if let Some(image) = widget.downcast_ref::<gtk::Image>() {
        parts.push(format!("{} {}", image.icon_name().unwrap_or("None".into()), image.pixel_size()));
    }
    if let Some(row) = widget.downcast_ref::<gtk::Box>()
        && widget.layout_manager().is_some_and(|manager| manager.is::<gtk::BoxLayout>())
    {
        parts.push(format!("{},{},{}", row.orientation().into_glib(), row.spacing(), flag(row.is_homogeneous())));
    }
    let toggle = widget.downcast_ref::<gtk::ToggleButton>().map(|button| button.is_active());
    let check = widget.downcast_ref::<gtk::CheckButton>().map(|button| button.is_active());
    let expander = widget.downcast_ref::<gtk::Expander>().map(|expander| expander.is_expanded());
    parts.extend(toggle.or(check).or(expander).map(|is_on| flag(is_on).to_string()));
    parts.extend(widget.downcast_ref::<gtk::ProgressBar>().map(|bar| number(bar.fraction())));
    if let Some(flow) = widget.downcast_ref::<gtk::FlowBox>() {
        let (least, most) = (flow.min_children_per_line(), flow.max_children_per_line());
        parts.push(format!("{least},{most},{},{}", flow.column_spacing(), flow.row_spacing()));
    }
    if let Some(clamp) = widget.downcast_ref::<adw::Clamp>() {
        parts.push(format!("{},{}", clamp.maximum_size(), clamp.tightening_threshold()));
    }
    if parent.is::<gtk::Grid>() {
        let cell = parent.layout_manager().unwrap().layout_child(widget).downcast::<gtk::GridLayoutChild>().unwrap();
        parts.push(format!("{},{}", cell.column(), cell.row()));
    }
    lines.push(parts.join(" | "));
    let mut child = widget.first_child();
    while let Some(widget) = child {
        dump(&widget, is_mapped, depth + 1, lines);
        child = widget.next_sibling();
    }
}

fn node_hash(widget: &impl IsA<gtk::Widget>) -> String {
    let drawing = widget.is_mapped().then(|| node(widget)).flatten();
    drawing.map_or_else(|| "-".into(), |drawing| short_hash(&drawing.serialize()))
}

fn bar_line(segments: &[BarSegment], fraction: f64, track: &str) -> String {
    let shown = segments.iter().filter(|segment| segment.value > Number::ZERO).map(|segment| {
        format!("{:.6}{}{}", segment.value.float(), segment.color, segment.tip.as_deref().unwrap_or_default())
    });
    format!("bar {:.6} {track} {}", fraction.clamp(0.0, 1.0), shown.collect::<Vec<_>>().join(" "))
}

/// What the ring, the chart, and the bars get
fn drawn_lines(window: &UsageWindow) -> Vec<String> {
    let (base, shown) = (window.base(), window.shown_view().unwrap());
    let (view, palette, data) = (&shown.view, base.palette(), base.data().unwrap());
    let is_scanning = !scan_plan(&data).text.is_empty();
    let machine_count = data["machines"].as_array().unwrap().len();
    let ring = ring_plan(view, &palette, is_scanning, machine_count, view.machines.len()).unwrap();
    let mut lines = vec![format!("ring {} | {} | {}", ring.total, ring.sub, ring.note)];
    lines.extend(ring.arcs.iter().map(|arc| {
        format!(
            "arc {} {} {:.6} {} {:.6} {:.6} {:.6} {:.6} {} {} {}",
            arc.id, arc.label, arc.value, arc.value_text, arc.r0, arc.r1, arc.a0, arc.a1, arc.color, arc.tip, arc.share
        )
    }));
    let series = chart_series(view, window.split(), &palette);
    lines.extend(series.iter().map(|series| format!("series {} {} {}", series.id, series.label, series.color)));
    for bar in chart_bars(view, window.split()) {
        let mut values: Vec<_> = bar.iter().collect();
        values.sort_by_key(|(id, _)| id.as_str());
        let values: Vec<_> = values.iter().map(|(id, value)| format!("{id}={:.6}", value.float())).collect();
        lines.push(format!("chart {}", values.join(" ")));
    }
    let now = data["nowMs"].as_f64().unwrap();
    lines.push(format!("time {} {} {now:.0}", shown.buckets.unit, shown.buckets.starts_ms.len()));
    lines.push(window.page.chart.axis().join(" "));
    let row_line = |row: &RowPlan| bar_line(&row.segments, row.fraction, &palette.track);
    lines.extend(overview_rows(view, &palette).unwrap().iter().flatten().map(row_line));
    lines.extend(totals_plan(view, &palette).unwrap().blocks.iter().map(|block| bar_line(&block.segments, 1.0, "-")));
    if !window.width().is_small() {
        let shares = view.models.iter().filter_map(|model| model_plan(model, view).unwrap().share);
        let whole = [BarSegment { value: Number::Int(1), color: palette.accent.clone(), tip: None }];
        lines.extend(shares.map(|share| bar_line(&whole, share.fraction, &palette.track)));
    }
    lines
}

fn run_step(window: &UsageWindow, state: &RefCell<State>, action: &Value) {
    let (base, page) = (window.base(), &window.page);
    let text = |index: usize| action[index].as_str().map(String::from);
    let integer = |index: usize| action[index].as_i64().unwrap();
    let place = |index: usize, count: usize| (action[index].as_f64().unwrap() * count as f64) as usize;
    match action[0].as_str().unwrap() {
        "refresh" => {
            state.borrow_mut().reply = integer(1) as usize;
            base.refresh();
        }
        "later" => {
            state.borrow_mut().later += integer(1);
            base.refresh();
        }
        "period" => base.set_period(&text(1).unwrap()).unwrap(),
        "error" => {
            state.borrow_mut().error = text(1);
            base.refresh();
        }
        "metric" => window.toolbar.metrics[usize::from(action[1] == "tokens")].set_active(true),
        "split" => page.splits[usize::from(action[1] == "machine")].set_active(true),
        "machine" => {
            let mut checks = window.chips();
            checks.retain(|(_, check)| check.get_sensitive());
            if !checks.is_empty() {
                let check = &checks[place(1, checks.len())].1;
                check.set_active(!check.is_active());
            }
        }
        "show-all" => (if action[1] == true { &window.toolbar.show_all } else { &page.show_all }).emit_clicked(),
        "all-time" => window.empty.all_time.emit_clicked(),
        "fold" => {
            let expander = &page.folds[integer(1) as usize].expander;
            expander.set_expanded(!expander.is_expanded());
        }
        "more" => {
            if let Some(button) = window.tables.more_button() {
                if action[1] == true {
                    button.grab_focus();
                }
                button.emit_clicked();
            }
        }
        "hover" => {
            let view = window.shown_view();
            if action[1] == "ring" {
                let count = view.map_or(0, |shown| usage_round_arcs(&shown.view).len());
                page.round.set_hover((count > 0).then(|| place(2, count)));
            } else {
                let count = view.map_or(0, |shown| shown.view.bars.len());
                page.chart.set_hover((count > 0).then(|| place(2, count)));
            }
        }
        "escape" => {
            base.set_thread_closed_now();
            base.escape_pressed();
        }
        "scroll" => {
            let adjustment = page.scroll.vadjustment();
            adjustment.set_value(action[1].as_f64().unwrap() * (adjustment.upper() - adjustment.page_size()));
        }
        "filter" if action[1] == true => window.toolbar.filter.popup(),
        "filter" => window.toolbar.filter.popdown(),
        "size" => base.window().set_default_size(integer(1) as i32, integer(2) as i32),
        "scale" => set_text_scale(action[1].as_f64().unwrap()),
        "palette" => base.set_palette(colors(action[1].as_str().unwrap())),
        "hide" => {
            base.close_to_hidden();
            base.window().present();
            base.refresh();
        }
        name => panic!("unknown step {name}"),
    }
}

/// The widget with the focus: its name, its classes, and its accessible name
fn focus_text(window: &UsageWindow) -> Option<String> {
    let widget = gtk::prelude::GtkWindowExt::focus(window.base().window())?;
    let mut classes: Vec<String> = widget.css_classes().iter().map(ToString::to_string).collect();
    classes.sort();
    let name = spoken(&widget, gtk::AccessibleProperty::Label);
    Some(format!("{} [{}] {name}", widget.css_name(), classes.join(" ")))
}

fn play(program: &Value) -> Vec<String> {
    let name = program["name"].as_str().unwrap();
    let theme = program["theme"].as_str().unwrap();
    let scheme = if theme == "light" { adw::ColorScheme::ForceLight } else { adw::ColorScheme::ForceDark };
    adw::StyleManager::default().set_color_scheme(scheme);
    set_text_scale(program["scale"].as_f64().unwrap());
    let state = State { program: program.clone(), reply: 0, later: 0, routes: Vec::new(), error: None };
    let state = Rc::new(RefCell::new(state));
    let folder = TempDir::new().unwrap();
    let mut start =
        ActivityStart::new(None, Rc::new(NoBoard), "http://127.0.0.1:1".into(), folder.path().join("theme.json"));
    let shared = state.clone();
    let fetch: SyncFetch = Rc::new(move |route| fetch_reply(&mut shared.borrow_mut(), route));
    start.fetch = Some(fetch);
    start.clock = Some(Rc::new(|| NOW_MS));
    let window = UsageWindow::new(start);
    let base = window.base().clone();
    // The pointer of the display is somewhere: a window that grows under it gets a hover. No event finds a widget below the pages.
    base.stack().set_can_target(false);
    let size = |index: usize| program["size"][index].as_i64().unwrap() as i32;
    base.window().set_default_size(size(0), size(1));
    if let Some(colors) = colors(theme) {
        base.set_palette(Some(colors));
    }
    let is_mapped = program["mapped"] == true;
    let rest = || {
        if is_mapped {
            settle(base.window());
        }
        run_idle_work();
    };
    if is_mapped {
        base.window().present();
    }
    rest();
    let (mut faults, mut poll) = (Vec::new(), 15);
    for (step, action) in program["steps"].as_array().unwrap().iter().enumerate() {
        let offsets = Rc::new(RefCell::new(BTreeSet::new()));
        let offset = |window: &UsageWindow| number(window.page.scroll.vadjustment().value());
        let handler = base.window().frame_clock().map(|clock| {
            let (offsets, window) = (offsets.clone(), window.clone());
            let handler = clock.connect_after_paint(move |_| {
                offsets.borrow_mut().insert(offset(&window));
            });
            (clock, handler)
        });
        run_step(&window, &state, action);
        rest();
        if let Some((clock, handler)) = handler {
            clock.disconnect(handler);
        }
        let mut lines = Vec::new();
        dump(base.toolbar_view().upcast_ref(), is_mapped, 0, &mut lines);
        let wanted = &program["result"][step];
        let drawing = if wanted["drawing"].is_null() { Vec::new() } else { drawn_lines(&window) };
        if let Some(folder) = std::env::var_os("ASB_USAGE_DUMP") {
            let file = PathBuf::from(folder).join(format!("{name}-{step:02}-rs.txt"));
            let text = lines.iter().chain(&drawing).map(String::as_str).collect::<Vec<_>>().join("\n");
            std::fs::write(file, format!("{action}\n{text}\n")).unwrap();
        }
        let is_busy = base.data().is_some_and(|data| scan_plan(&data).is_busy);
        // Only a reply changes the period of the poll.
        poll = if base.data().is_some() { if is_busy { 2 } else { 15 } } else { poll };
        let (page, tables) = (&window.page, &window.tables);
        let side = page.folds[0].expander.parent().unwrap();
        let drawn: [&gtk::Widget; 11] = [
            base.toolbar().upcast_ref(),
            page.round.upcast_ref(),
            page.round_keys.upcast_ref(),
            &side,
            page.chart.upcast_ref(),
            page.figures.upcast_ref(),
            page.blocks.upcast_ref(),
            tables.models.upcast_ref(),
            tables.sessions.upcast_ref(),
            window.empty.root.upcast_ref(),
            window.toolbar.scan_bar.upcast_ref(),
        ];
        let shown = json!({
            "tree": short_hash(lines.join("\n").as_bytes()),
            "drawing": if drawing.is_empty() { Value::Null } else { json!(short_hash(drawing.join("\n").as_bytes())) },
            "routes": std::mem::take(&mut state.borrow_mut().routes),
            "poll": poll,
            "nodes": if is_mapped { json!(drawn.map(node_hash)) } else { Value::Null },
            "scroll": offset(&window),
            "frames": *offsets.borrow(),
            "focus": focus_text(&window),
        });
        for (key, value) in wanted.as_object().unwrap() {
            if shown[key] != *value {
                faults
                    .push(format!("{name} step {step} {action}: {key}\n    1.26.0 {value}\n    port   {}", shown[key]));
            }
        }
        if !faults.is_empty() {
            // The next steps start from another state.
            break;
        }
    }
    base.finish();
    base.window().destroy();
    run_idle_work();
    faults
}

fn play_all(fixture: &str) {
    clear_style();
    let settings = gtk::Settings::default().unwrap();
    settings.set_gtk_enable_animations(false);
    let fixture = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures")).join(fixture);
    let file = std::env::var_os("ASB_BOARD_USAGE_WINDOW").map_or(fixture, PathBuf::from);
    let data: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let wanted = std::env::var("ASB_USAGE_PROGRAM").ok();
    let is_wanted = |program: &&Value| wanted.as_ref().is_none_or(|name| program["name"] == *name);
    let (mut faults, mut count) = (Vec::new(), 0);
    for program in data["programs"].as_array().unwrap().iter().filter(is_wanted) {
        count += program["steps"].as_array().unwrap().len();
        faults.extend(play(program));
    }
    settings.set_gtk_xft_dpi(-1);
    settings.set_gtk_enable_animations(true);
    adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
    println!("{count} steps");
    assert!(faults.is_empty(), "{} faults\n{}", faults.len(), faults.join("\n"));
}

pub fn the_usage_window_is_equal_after_each_step() {
    if !is_same_environment() {
        return;
    }
    play_all("board-usage-window-scenes.json");
}

/// More programs in a window that is not on the screen: all texts, states, and routes, with no places. Some margins follow the font.
pub fn the_usage_window_has_the_same_texts_after_each_step() {
    if !is_same_environment() {
        return;
    }
    play_all("board-usage-window.json");
}
