#!/usr/bin/env python3
"""Makes the results of 1.26.0 for the Usage window: programs with what it shows after each step.

    scenes   board-usage-window-scenes.json: a window on the screen, with its places, its render nodes, and its scroll offset
    texts    board-usage-window.json: more programs in a window that is never on the screen, and the CSS of random palettes
    speed    how long 1.26.0 needs for a reply with 60 models and 200 sessions (only prints)

A program has made-up machines and the seeds of its replies, a size, a text scale, a theme, and a list of steps. The Rust test makes the same
replies from the same seeds. The result of a step has the hash of the widget tree of the window (names, classes, texts, places, accessible values,
and which widgets are new since the step before), and the hash of what the ring, the chart, and the bars get. A program that does not give the same
result two times is left out: 1.26.0 has a race there.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-usage-window.py scenes [<programs> [<seed>]] > <file>

`ASB_USAGE_DUMP=<folder>` writes the whole tree of each step into a file, as the Rust test does.
"""
import ctypes
from datetime import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import random
import re
import sys
import tempfile
import time
from types import SimpleNamespace

if os.environ.get("DISPLAY") not in [f":{n}" for n in range(9, 14)]:
    sys.exit("Run on a hidden display.")
os.environ.update(GTK_A11Y="test", GSK_RENDERER="cairo", GSETTINGS_BACKEND="memory", ADW_DISABLE_PORTAL="1", LC_ALL="C.UTF-8", TZ="America/New_York",
                  GDK_BACKEND="x11")
time.tzset()
for name in ("DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "GTK_THEME", "GTK_DEBUG", "GDK_SCALE", "GDK_DPI_SCALE"):
    os.environ.pop(name, None)

SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
SPEC = importlib.util.spec_from_file_location("asb_native", SOURCE)
asb = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(asb)
Adw, Gdk, GLib, Gtk = asb.Adw, asb.Gdk, asb.GLib, asb.Gtk
Adw.init()
HOME = tempfile.TemporaryDirectory(prefix="asb-usage-")
asb.THEME_PATH = Path(HOME.name) / "theme.json"
LIB = ctypes.CDLL("libgtk-4.so.1")
LIB.gtk_test_accessible_check_property.restype = ctypes.c_char_p
SETTINGS = Gtk.Settings.get_default()
SETTINGS.set_property("gtk-enable-animations", False)
DUMP = os.environ.get("ASB_USAGE_DUMP")

NOW = 1_784_028_600_000
HOUR, DAY = 3_600_000, 86_400_000
MIDNIGHT = NOW - 11 * HOUR - 30 * 60_000
CUSTOM = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}
BLACK = {"background": "#000000", "text": "#d0d0d0", "accent": "#e0474c", "muted": "#a0a0a0", "divider": "#303030"}
PARTS = ("cacheRead", "cacheWrite", "uncached", "output")
APPS = ("codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode", "mystery")
MAKERS = ("OpenAI", "Anthropic", "Google", "MiniMax", "Z.ai & <co>", "Other", "", None)
MODELS = ("gpt-6.1-codex", "claude-opus-5-5", "vendor/model:free", "a-very-long-model-name-that-does-not-fit-its-column", "gemini-3.5-pro", "<b>model</b>", "x")
TITLES = ("docs", "release-plan", "a very long session title that no column can hold in one line", "emoji \U0001f600 title", "<b>markup</b> & more", "",
          "two  spaces", "日本語のセッション")


# The made-up engine: the Rust test has the same one.
class Numbers:
    def __init__(self, seed):
        self.state = seed

    def below(self, limit):
        self.state = (self.state * 1_103_515_245 + 12_345) % 2 ** 31
        return (self.state >> 8) % limit


def reply_starts(reply, period):
    if period == "all":
        return reply["unit"], reply["startsMs"]
    unit, count = {"24h": ("hour", 24), "7d": ("day", 7), "30d": ("day", 30), "90d": ("week", 13)}[period]
    if unit == "hour":
        return unit, [NOW - NOW % HOUR - (count - 1 - index) * HOUR for index in range(count)]
    size = DAY if unit == "day" else 7 * DAY
    return unit, [MIDNIGHT - (count - 1 - index) * size for index in range(count)]


def make_amount(numbers, model, is_priced, size):
    tokens = [numbers.below(10 ** numbers.below(size)) for _part in PARTS]
    if not is_priced:
        return tokens, {} if model % 13 == 5 else None
    rate = model % 7 + 1
    # Some prices are whole numbers: Python keeps them as int.
    costs = [count * rate if model % 11 == 1 else count * rate / 100_000 for count in tokens]
    cost = dict(zip(PARTS, costs), total=costs[0] + costs[1] + costs[2] + costs[3], savings=tokens[0] * 3 / 1_000_000)
    return tokens, cost


def fetch_reply(state, route):
    state["routes"].append(route)
    if state["error"] is not None:
        raise RuntimeError(state["error"])
    period, reply = route.partition("?period=")[2], state["program"]["replies"][state["reply"]]
    unit, starts = reply_starts(reply, period)
    machines = reply["machines"]
    ids = [machine["machineId"] for machine in machines] + ["ffffffffffffffff"]
    numbers, records, sessions = Numbers(reply["seed"]), [], []
    keep = {"24h": 30, "7d": 60, "30d": 80, "90d": 95, "all": 100}[period]
    is_priced = lambda model: (model * 37 + reply["seed"]) % 100 < reply["priced"]
    for index in range(reply["records"]):
        # The first records name each model one time.
        model = index if index < reply["models"] else numbers.below(reply["models"])
        machine, bucket = ids[numbers.below(len(ids))], numbers.below(1 << 20) % (len(starts) + 1)
        app, maker = APPS[numbers.below(reply["apps"])], MAKERS[numbers.below(len(MAKERS))]
        tokens, cost = make_amount(numbers, model, is_priced(model), reply["size"])
        if numbers.below(100) < keep:
            records.append({"machineId": machine, "bucket": bucket, "app": app, "model": f"{MODELS[model % len(MODELS)]}-{model}", "maker": maker,
                            "tokens": dict(zip(PARTS, tokens)), "cost": cost})
    if reply["hasBadRecord"] and records:
        records[-1]["tokens"]["output"] = None
    for index in range(reply["sessions"]):
        model = numbers.below(50)
        machine, app = ids[numbers.below(len(ids))], APPS[numbers.below(len(APPS))]
        tokens, cost = make_amount(numbers, model, is_priced(model), reply["size"])
        row = {"id": f"s{index}", "machineId": machine, "app": app, "title": TITLES[numbers.below(len(TITLES))] + ("" if index % 5 == 0 else f" {index}"),
               "tokens": dict(zip(PARTS, tokens)), "cost": cost["total"] if cost else None}
        if not cost:
            row["unpriced"] = True
        if numbers.below(100) < keep:
            sessions.append(row)
    counts = {machine: sum(row["machineId"] == machine for row in sessions) + reply["moreSessions"] for machine in ids}
    data = {"period": period, "nowMs": reply["nowMs"] + state["later"], "buckets": {"unit": unit, "startsMs": starts}, "machines": machines,
            "records": records, "sessions": {"rows": sessions, "counts": counts}, "scan": reply["scan"], "prices": reply["prices"]}
    if period == "all":
        data["buckets"]["firstMs"] = reply["firstMs"]
    if reply["hasUntied"]:
        data["sessions"]["none"] = {ids[0]: {"tokens": {"cacheRead": 5, "output": 7}}}
    if reply["sessions"] == 0:
        del data["sessions"]
    return data


def wait_until(is_done):
    limit = time.monotonic() + 30
    tick = GLib.timeout_add(5, lambda: True)
    while not is_done():
        assert time.monotonic() < limit, "timed out"
        GLib.MainContext.default().iteration(True)
    GLib.source_remove(tick)


def settle(window):
    frames = [0]

    def tick(_widget, _clock):
        frames[0] += 1
        window.queue_draw()
        return frames[0] < 6
    window.add_tick_callback(tick)
    wait_until(lambda: frames[0] >= 6)
    settle_idle()


def settle_idle():
    done = []
    GLib.idle_add(lambda: done.append(1))
    wait_until(lambda: done)


def accessible(widget, prop):
    """An empty name is the same as none for a screen reader."""
    value = LIB.gtk_test_accessible_check_property(ctypes.c_void_p(hash(widget)), int(prop), b"\x01")
    return None if value in (None, b"", b"undefined") else value.decode()


def number(value):
    return f"{value:.3f}"


def dump(widget, is_mapped, depth=0, lines=None):
    """One line for each widget. The scrollbars fade by themselves, so they have none. The line for a GTK before 4.14 is not in the port."""
    lines = [] if lines is None else lines
    if isinstance(widget, Gtk.Scrollbar) or widget.has_css_class("asb-paths-note"):
        return lines
    parent = widget.get_parent()
    classes = " ".join(sorted(re.sub(r"^asb-activity-\d+$", "asb-activity-N", name) for name in widget.get_css_classes()))
    # A popover has a surface of its own, and the window system chooses its place.
    found, place = widget.compute_bounds(parent) if is_mapped and not isinstance(widget, Gtk.Popover) else (False, None)
    bounds = " ".join(number(value) for value in (place.get_x(), place.get_y(), place.get_width(), place.get_height())) if found else "-"
    is_new = widget.get_name() != "old"
    widget.set_name("old")
    parts = [f"{'  ' * depth}{widget.get_css_name()} [{classes}] {bounds}", f"n{int(is_new)}v{int(widget.get_visible())}m{int(widget.get_mapped())}"
             f"s{int(widget.get_sensitive())}t{int(widget.get_can_target())}f{int(widget.get_focusable())}r{int(widget.get_accessible_role())}",
             f"{int(widget.get_halign())},{int(widget.get_valign())},{int(widget.get_hexpand())},{int(widget.get_vexpand())}",
             f"{widget.get_margin_start()},{widget.get_margin_end()},{widget.get_margin_top()},{widget.get_margin_bottom()}",
             ",".join(str(value) for value in widget.get_size_request()), repr_text(widget.get_tooltip_text()),
             repr_text(accessible(widget, Gtk.AccessibleProperty.LABEL)), repr_text(accessible(widget, Gtk.AccessibleProperty.DESCRIPTION))]
    if isinstance(widget, Gtk.Label):
        attributes = widget.get_attributes()
        parts.append(f"{repr_text(Gtk.Label.get_label(widget))} {int(widget.get_ellipsize())},{int(widget.get_wrap())},{int(widget.get_wrap_mode())},"
                     f"{int(widget.get_natural_wrap_mode())},{widget.get_width_chars()},{widget.get_max_width_chars()},{int(widget.get_justify())},"
                     f"{number(widget.get_xalign())},{int(widget.get_selectable())} {attributes.to_string() if attributes else '-'}")
    if isinstance(widget, Gtk.Image):
        parts.append(f"{widget.get_icon_name()} {widget.get_pixel_size()}")
    if isinstance(widget, Gtk.Box) and type(widget.get_layout_manager()) is Gtk.BoxLayout:
        parts.append(f"{int(widget.get_orientation())},{widget.get_spacing()},{int(widget.get_homogeneous())}")
    if isinstance(widget, (Gtk.ToggleButton, Gtk.CheckButton)):
        parts.append(f"{int(widget.get_active())}")
    if isinstance(widget, Gtk.Expander):
        parts.append(f"{int(widget.get_expanded())}")
    if isinstance(widget, Gtk.ProgressBar):
        parts.append(number(widget.get_fraction()))
    if isinstance(widget, Gtk.FlowBox):
        parts.append(f"{widget.get_min_children_per_line()},{widget.get_max_children_per_line()},{widget.get_column_spacing()},{widget.get_row_spacing()}")
    if isinstance(widget, Adw.Clamp):
        parts.append(f"{widget.get_maximum_size()},{widget.get_tightening_threshold()}")
    if isinstance(parent, Gtk.Grid):
        cell = parent.get_layout_manager().get_layout_child(widget)
        parts.append(f"{cell.get_column()},{cell.get_row()}")
    lines.append(" | ".join(parts))
    child = widget.get_first_child()
    while child is not None:
        dump(child, is_mapped, depth + 1, lines)
        child = child.get_next_sibling()
    return lines


def repr_text(text):
    return "-" if text is None else json.dumps(text, ensure_ascii=False)


def short_hash(data):
    return hashlib.sha256(data).hexdigest()[:16]


def node_hash(widget):
    if not widget.get_mapped():
        return "-"
    snapshot = Gtk.Snapshot()
    widget.get_parent().snapshot_child(widget, snapshot)
    node = snapshot.to_node()
    return "-" if node is None else short_hash(node.serialize().get_data())


def children(widget):
    child, found = widget.get_first_child(), []
    while child is not None:
        found.append(child)
        child = child.get_next_sibling()
    return found


def bar_line(bar):
    segments = " ".join(f"{value:.6f}{color}{tip or ''}" for (value, color), tip in zip(bar.segments, bar.tips))
    return f"bar {bar.fraction:.6f} {bar.track or '-'} {segments}"


def drawn_lines(window):
    """What the ring, the chart, and the bars get"""
    ring, chart = window.round, window.chart
    lines = [f"ring {ring.total_text} | {ring.sub_text} | {ring.note_text}"]
    lines += [f"arc {arc['id']} {arc['label']} {arc['value']:.6f} {ring.format(arc['value'])} {arc['r0']:.6f} {arc['r1']:.6f} {arc['a0']:.6f} {arc['a1']:.6f} "
              f"{arc['color']} {arc['tip']} {arc['share']}" for arc in ring.arcs]
    lines += [f"series {key} {label} {color}" for key, label, color in chart.series]
    lines += ["chart " + " ".join(f"{key}={value:.6f}" for key, value in sorted(bar.items())) for bar in chart.bars]
    buckets = chart.buckets
    lines += [f"time {buckets['unit']} {len(buckets['startsMs'])} {buckets['nowMs']:.0f}", " ".join(chart.axis)]
    for box in (window.machine_rows, window.app_rows, window.maker_rows):
        lines += [bar_line(row.asb_bar) for row in children(box)]
    lines += [bar_line(block.get_first_child().get_next_sibling()) for block in window.type_blocks]
    bars = [child.get_first_child() for child in children(window.models) if getattr(child, "asb_model", None) and isinstance(child.get_first_child(), asb.UsageBar)]
    return lines + [bar_line(bar) for bar in bars]


class App:
    def get_windows(self):
        return []

    def trim_heap_later(self):
        pass


class Window(asb.UsageWindow):
    has_failed = False

    def set_application(self, _application):
        """The made-up application is no GtkApplication."""

    def render_view(self):
        self.has_failed = True
        super().render_view()
        self.has_failed = False


def make_window(state):
    return Window(App(), "http://127.0.0.1:1", fetch=lambda route: fetch_reply(state, route), clock=lambda: NOW)


def focus_text(window):
    """The widget with the focus: its name, its classes, and its accessible name"""
    widget = window.get_focus()
    if widget is None:
        return None
    return f"{widget.get_css_name()} [{' '.join(sorted(widget.get_css_classes()))}] {repr_text(accessible(widget, Gtk.AccessibleProperty.LABEL))}"


def play(program):
    scheme = Adw.ColorScheme.FORCE_LIGHT if program["theme"] == "light" else Adw.ColorScheme.FORCE_DARK
    Adw.StyleManager.get_default().set_color_scheme(scheme)
    SETTINGS.set_property("gtk-xft-dpi", round(program["scale"] * 96 * 1024))
    state = {"program": program, "reply": 0, "later": 0, "routes": [], "error": None}
    window = make_window(state)
    # The pointer of the display is somewhere: a window that grows under it gets a hover. No event finds a widget below the pages.
    window.stack.set_can_target(False)
    window.set_default_size(*program["size"])
    colors = {"custom": CUSTOM, "black": BLACK}.get(program["theme"])
    if colors:
        window.set_palette(colors)
    is_mapped = program["mapped"]
    rest = (lambda: settle(window)) if is_mapped else settle_idle
    if is_mapped:
        window.present()
    rest()
    results = []
    for step, action in enumerate(program["steps"]):
        frames, handler, clock = [], 0, window.get_frame_clock()
        if is_mapped:
            handler = clock.connect("after-paint", lambda *_: frames.append(number(window.scroll.get_vadjustment().get_value())))
        try:
            run_step(window, state, action)
        except (TypeError, ValueError, OverflowError) as error:
            # In the program, only the callback ends.
            if DUMP:
                sys.stderr.write(f"{program['name']} {step} {action}: {error!r}\n")
        rest()
        if is_mapped:
            clock.disconnect(handler)
        lines = dump(window.toolbar_view, is_mapped)
        has_drawing = window.view is not None and window.data is not None and not window.has_failed
        drawing = drawn_lines(window) if has_drawing else []
        if DUMP:
            Path(DUMP, f"{program['name']}-{step:02}-py.txt").write_text(json.dumps(action, separators=(",", ":")) + "\n" + "\n".join(lines + drawing) + "\n")
        routes, state["routes"] = state["routes"], []
        shown = {"tree": short_hash("\n".join(lines).encode()), "drawing": short_hash("\n".join(drawing).encode()) if has_drawing else None,
                 "routes": routes, "poll": window.POLL_SECONDS}
        if is_mapped:
            parts = (window.toolbar, window.round, window.round_keys, window.machine_fold.get_parent(), window.chart, window.figures, window.blocks,
                     window.models, window.sessions, window.empty, window.scan_bar)
            shown["nodes"] = [node_hash(widget) for widget in parts]
            shown["scroll"], shown["frames"] = number(window.scroll.get_vadjustment().get_value()), sorted(set(frames))
            shown["focus"] = focus_text(window)
        results.append(shown)
    window.finish()
    window.destroy()
    settle_idle()
    return results


def run_step(window, state, action):
    name, *values = action
    if name == "refresh":
        state["reply"] = values[0]
        window.refresh()
    elif name == "later":
        state["later"] += values[0]
        window.refresh()
    elif name == "period":
        window.set_period(values[0])
    elif name == "error":
        state["error"] = values[0]
        window.refresh()
    elif name == "metric":
        window.metric_buttons[values[0]].set_active(True)
    elif name == "split":
        window.split_buttons[values[0]].set_active(True)
    elif name == "machine":
        checks = [button for button in window.chip_buttons.values() if button.get_sensitive()]
        if checks:
            check = checks[int(values[0] * len(checks))]
            check.set_active(not check.get_active())
    elif name == "show-all":
        (window.filter_show_all if values[0] else window.fold_show_all).emit("clicked")
    elif name == "all-time":
        window.empty_all_time.emit("clicked")
    elif name == "fold":
        fold = (window.machine_fold, window.app_fold, window.maker_fold)[values[0]]
        fold.set_expanded(not fold.get_expanded())
    elif name == "more":
        if window.session_more is not None:
            if values[0]:
                window.session_more.grab_focus()
            window.session_more.emit("clicked")
    elif name == "hover":
        arcs, bars = window.round.arcs, window.chart.bars
        if values[0] == "ring":
            window.round.set_hover(arcs[int(values[1] * len(arcs))] if arcs else None)
        else:
            window.chart.set_hover(int(values[1] * len(bars)) if bars else None)
    elif name == "escape":
        # It never closes the window here.
        window.thread_closed_at = time.monotonic()
        window.escape_pressed()
    elif name == "scroll":
        adjustment = window.scroll.get_vadjustment()
        adjustment.set_value(values[0] * (adjustment.get_upper() - adjustment.get_page_size()))
    elif name == "filter":
        (window.machine_filter.popup if values[0] else window.machine_filter.popdown)()
    elif name == "size":
        window.set_default_size(*values)
    elif name == "scale":
        SETTINGS.set_property("gtk-xft-dpi", round(values[0] * 96 * 1024))
    elif name == "palette":
        window.set_palette({"custom": CUSTOM, "black": BLACK}.get(values[0]))
    elif name == "hide":
        window.close_to_hidden()
        window.present()
        window.refresh()
    else:
        raise AssertionError(name)


# The made-up programs.
def month_starts(count):
    year, month, starts = 2026, 7, []
    for _index in range(count):
        starts.append(round(datetime(year, month, 1).timestamp() * 1000))
        year, month = (year, month - 1) if month > 1 else (year - 1, 12)
    return starts[::-1]


def make_machine(rng, index):
    name = ("Desk", "Laptop", "Studio <1>", "Büro, oben", "", "Archive with a long name", "Mini/2", "nas")[index]
    machine = {"machineId": f"{index + 1:016x}", "name": name, "state": rng.choice(("local", "online", "offline", "offline"))}
    if rng.random() < .8:
        machine["lastReportAtMs"] = rng.choice((0, NOW - rng.randrange(1, 60 * DAY), NOW - rng.randrange(1, 60 * HOUR)))
    return machine


def make_reply(rng, most_models, most_sessions, base=None):
    if base is not None and rng.random() < .6:
        # The same machines and models with other numbers, as in a live refresh
        reply = json.loads(json.dumps(base))
        change = rng.randrange(6)
        if change == 0:
            reply["records"] += rng.randint(1, 5)
        elif change == 1:
            reply["sessions"] += rng.randint(0, 3)
        elif change == 2 and reply["machines"]:
            reply["machines"].pop(rng.randrange(len(reply["machines"])))
        elif change == 3 and reply["machines"]:
            rng.choice(reply["machines"])["state"] = rng.choice(("local", "offline", "online"))
        elif change == 4:
            reply["scan"] = make_scan(rng)
        else:
            reply["priced"] = rng.choice((0, 50, 100))
        reply["nowMs"] += rng.choice((0, 60_000))
        return reply
    count, models = rng.choice((0, 1, 2, 2, 3, 4, 8)), rng.choice((1, 3, 8, most_models))
    unit = rng.choice(("day", "week", "month"))
    starts = month_starts(rng.randint(1, 18)) if unit == "month" else \
        [MIDNIGHT - step * (DAY if unit == "day" else 7 * DAY) for step in range(rng.randint(1, 40))][::-1]
    return {"seed": rng.randrange(1, 1 << 30), "machines": [make_machine(rng, index) for index in sorted(rng.sample(range(8), count))],
            "unit": unit, "startsMs": starts, "firstMs": rng.choice((None, starts[0], starts[0] + 5 * HOUR)), "nowMs": rng.choice((NOW, NOW, NOW + 1234)), "models": models,
            "records": 0 if rng.random() < .1 else models + rng.randrange(0, 40), "sessions": rng.choice((0, 1, 5, 9, 20, most_sessions)),
            "apps": rng.choice((1, 3, 8)), "size": rng.choice((2, 5, 8, 10)), "priced": rng.choice((0, 60, 90, 100, 100)), "moreSessions": rng.choice((0, 0, 1, 30)),
            "hasUntied": rng.random() < .3, "hasBadRecord": rng.random() < .05, "scan": make_scan(rng),
            "prices": rng.choice(({"status": "fresh", "source": "LiteLLM", "fetchedAtMs": NOW - DAY}, {"status": "cached", "fetchedAtMs": NOW - 9 * DAY},
                                  {"status": "loading"}, {"status": "failed"}, None))}


def make_scan(rng):
    return rng.choice((None, None, {"complete": True, "files": 9, "scannedFiles": 9}, {"complete": False}, {"complete": False, "files": 1200, "scannedFiles": 37},
                       {"complete": False, "files": 3, "scannedFiles": 7}))


def make_step(rng, replies, is_mapped):
    options = [
        (5, lambda: ["refresh", rng.randrange(len(replies))]), (2, lambda: ["later", rng.choice((0, 60_000, 3_600_000))]),
        (4, lambda: ["metric", rng.choice(("cost", "tokens"))]), (3, lambda: ["split", rng.choice(("app", "machine"))]),
        (4, lambda: ["machine", rng.random()]), (1, lambda: ["show-all", rng.random() < .5]), (3, lambda: ["fold", rng.randrange(3)]),
        (4, lambda: ["period", rng.choice(("24h", "7d", "30d", "90d", "all"))]), (3, lambda: ["more", rng.random() < .6]),
        (1, lambda: ["error", rng.choice((None, None, "HTTP 500"))]), (1, lambda: ["all-time"]),
        (2, lambda: ["hover", rng.choice(("ring", "chart")), rng.random()]), (1, lambda: ["escape"]),
        (1, lambda: ["scale", rng.choice((1, 1.5))]), (2, lambda: ["palette", rng.choice(("native", "custom", "black"))]),
    ] + ([
        (4, lambda: ["size", *rng.choice(((1300, 760), (948, 760), (760, 700), (480, 640)))]), (2, lambda: ["scroll", rng.choice((0, .3, .7, 1))]),
        (1, lambda: ["filter", rng.random() < .6]), (1, lambda: ["hide"]),
    ] if is_mapped else [])
    return rng.choices([option for _weight, option in options], [weight for weight, _option in options])[0]()


def make_program(index, seed, is_mapped):
    rng = random.Random(f"{seed}-{index}")
    is_large = index % (10 if is_mapped else 25) == 0
    first = make_reply(rng, 60 if is_large else 12, 200 if is_large else 30)
    if is_large:
        first.update(models=60, records=rng.randint(80, 200), sessions=200)
    replies = [first, make_reply(rng, 12, 30, first), make_reply(rng, 12, 30)]
    steps = [["refresh", 0]] + [make_step(rng, replies, is_mapped) for _ in range(rng.randint(7, 12))]
    size, scale = list(rng.choice(((1300, 760), (948, 760), (948, 760), (760, 700), (480, 640)))), rng.choice((1, 1, 1.5))
    if 1.5 in (scale, *(step[1] for step in steps if step[0] == "scale")):
        # The toolbar needs 599 px there.
        for place in [size] + [step for step in steps if step[0] == "size"]:
            place[-2] = max(640, place[-2])
    return {"name": f"{'p' if is_mapped else 't'}{index:03}", "mapped": is_mapped, "size": size, "scale": scale, "theme": rng.choice(("dark", "light", "custom", "black")), "replies": replies, "steps": steps}


def make_fault_programs():
    """Clicks after a reply that 1.26.0 cannot show, and between a new period and its first reply."""
    machines = [{"machineId": f"{index + 1:016x}", "name": name, "state": "online", "lastReportAtMs": NOW} for index, name in enumerate(("Desk", "Laptop", "Studio"))]
    good = {"seed": 4242, "machines": machines, "unit": "day", "startsMs": [MIDNIGHT - (6 - index) * DAY for index in range(7)], "firstMs": None, "nowMs": NOW,
            "models": 8, "records": 40, "sessions": 40, "apps": 3, "size": 8, "priced": 100, "moreSessions": 0, "hasUntied": False, "hasBadRecord": False,
            "scan": None, "prices": None}
    # A report after the year 9999, as from a damaged usage export
    late = dict(good, machines=machines[:2] + [dict(machines[2], state="offline", lastReportAtMs=300_000_000_000_000)])
    replies = [good, late, dict(good, hasBadRecord=True)]
    programs = {
        "late-checks": [["refresh", 1], ["machine", 0], ["machine", .5], ["refresh", 0], ["machine", 0], ["show-all", True]],
        "late-checks-again": [["refresh", 0], ["machine", .9], ["refresh", 1], ["machine", 0], ["metric", "tokens"], ["machine", 0], ["refresh", 0]],
        "late-metric": [["refresh", 0], ["refresh", 1], ["metric", "tokens"], ["more", False], ["split", "machine"], ["more", True], ["metric", "cost"], ["more", False],
                        ["refresh", 0]],
        "null-metric": [["metric", "tokens"], ["refresh", 0], ["refresh", 2], ["metric", "cost"], ["more", False], ["palette", "black"], ["more", False], ["refresh", 0]],
        "no-reply": [["refresh", 0], ["error", "HTTP 500"], ["period", "7d"], ["more", False], ["machine", 0], ["period", "all"], ["error", None], ["more", False]],
    }
    for name, steps in programs.items():
        for size in ([948, 760], [480, 640]):
            yield {"name": f"{name}-{size[0]}", "mapped": False, "size": size, "scale": 1, "theme": "dark", "replies": replies, "steps": steps}


def make_css(rng):
    """The CSS of a random palette at a random text scale. Half of the palettes are the custom colors of a user."""
    color = lambda: rng.choice(("#%06x" % rng.randrange(1 << 24), "#000000", "#ffffff", "#808080")) if rng.random() < .2 else "#%06x" % rng.randrange(1 << 24)
    colors = {name: color() for name in ("background", "text", "accent", "muted", "divider")}
    scale, is_custom = rng.choice((1, 1.1, 1.25, 1.5, 2, round(rng.uniform(.3, 3), 3))), rng.random() < .5
    palette = asb.activity_palette(colors)
    if not is_custom:
        palette["divider"] = palette["rule"]
    window = SimpleNamespace(css_scope=".asb-activity-N", text_scale=scale, palette=palette)
    window.app_color = lambda app: asb.UsageWindow.app_color(window, app)
    return {"colors": colors, "scale": scale, "isCustom": is_custom, "css": short_hash(asb.UsageWindow.palette_css(window, palette).encode())}


def print_speed():
    # The Rust test has the same reply.
    machines = [{"machineId": f"{index + 1:016x}", "name": f"Machine {index}", "state": "online", "lastReportAtMs": NOW} for index in range(4)]
    reply = {"seed": 77, "machines": machines, "unit": "day", "startsMs": [MIDNIGHT - (29 - index) * DAY for index in range(30)], "firstMs": None, "nowMs": NOW,
             "models": 60, "records": 2000, "sessions": 200, "apps": 1, "size": 8, "priced": 90, "moreSessions": 0, "hasUntied": False, "hasBadRecord": False,
             "scan": None, "prices": None}
    state = {"program": {"replies": [reply, dict(reply, records=2001)]}, "reply": 0, "later": 0, "routes": [], "error": None}
    replies = []
    for index in range(2):
        state["reply"] = index
        replies.append(json.dumps(fetch_reply(state, "?period=all")))
    window = make_window(state)
    window.fetch = lambda _route: json.loads(replies[state["reply"]])
    window.present()
    settle(window)
    times = {}
    for name, index in (("first render", 0), ("refresh", 1), ("same numbers", 1)):
        state["reply"], painted = index, []
        data, start = window.fetch(""), time.monotonic()
        window.fetch = lambda _route, data=data: data
        window.refresh()
        rendered = time.monotonic() - start
        window.queue_draw()
        handler = window.get_frame_clock().connect("after-paint", lambda *_: painted.append(1))
        wait_until(lambda: painted)
        window.get_frame_clock().disconnect(handler)
        times[name] = f"{rendered * 1000:.1f} ms, painted {(time.monotonic() - start) * 1000:.1f} ms"
        window.fetch = lambda _route: json.loads(replies[state["reply"]])
        settle(window)
    sys.stderr.write(f"{times}\n")


def main():
    mode = sys.argv[1]
    if mode == "speed":
        return print_speed()
    is_mapped = mode == "scenes"
    count, seed = int(sys.argv[2]) if len(sys.argv) > 2 else 36 if is_mapped else 300, sys.argv[3] if len(sys.argv) > 3 else "usage"
    start, left_out = int(os.environ.get("ASB_USAGE_FIRST", "0")), []
    print("{", end="")
    if not is_mapped:
        rng = random.Random(f"{seed}-css")
        print('"css": [\n' + ",\n".join(json.dumps(make_css(rng)) for _ in range(200)) + "\n],")
    print('"programs": [', end="")
    is_first = True
    programs = [make_program(index, seed, is_mapped) for index in range(start, start + count)]
    for program in programs + ([] if is_mapped else list(make_fault_programs())):
        result = play(program)
        if json.dumps(play(program)) != json.dumps(result):
            left_out.append(program["name"])
            continue
        print(("\n" if is_first else ",\n") + json.dumps(dict(program, result=result), ensure_ascii=False, separators=(",", ":")), end="")
        is_first = False
    print("\n]}")
    sys.stderr.write(f"left out: {left_out}\n")


if __name__ == "__main__":
    main()
