#!/usr/bin/env python3
"""Makes board-activity-window-scenes.json: render nodes, PNGs, sizes, CSS classes, and a11y values
for P11 ActivityWindow and RoundTable scenes across light, dark, custom themes and scales 1, 1.25, 1.5, 2.

Prints the Python 24-seat layout+draw benchmark timings to stderr only (never in the JSON fixture).

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-activity-window-scenes.py > board-activity-window-scenes.json
"""
import ctypes
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import sys
import time

if os.environ.get("DISPLAY") not in [f":{n}" for n in range(9, 14)]:
    sys.exit("Run on a hidden display.")
os.environ.update(
    GTK_A11Y="test",
    GSK_RENDERER="cairo",
    GSETTINGS_BACKEND="memory",
    ADW_DISABLE_PORTAL="1",
    LC_ALL="C.UTF-8",
    TZ="America/New_York",
    GDK_BACKEND="x11",
)
time.tzset()
for var in ("DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "GTK_THEME", "GTK_DEBUG", "GDK_SCALE", "GDK_DPI_SCALE"):
    os.environ.pop(var, None)

SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
SPEC = importlib.util.spec_from_file_location("asb_native", SOURCE)
asb = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(asb)
Adw, Gdk, GLib, Graphene, Gsk, Gtk, Pango = asb.Adw, asb.Gdk, asb.GLib, asb.Graphene, asb.Gsk, asb.Gtk, asb.Pango
Adw.init()
Gtk.Settings.get_default().set_property("gtk-enable-animations", False)
Gtk.IconTheme.get_for_display(Gdk.Display.get_default()).add_search_path(str(SOURCE.parents[1] / "assets" / "icons"))

LIB = ctypes.CDLL("libgtk-4.so.1")
LIB.gtk_test_accessible_check_property.restype = ctypes.c_char_p

RENDERER = Gsk.CairoRenderer()
RENDERER.realize_for_display(Gdk.Display.get_default())

CUSTOM_COLORS = {
    "background": "#171c22",
    "text": "#f0f2f5",
    "accent": "#f3c66b",
    "muted": "#b8c0cc",
    "divider": "#586372",
}
THEMES = [
    ("dark", Adw.ColorScheme.FORCE_DARK, None),
    ("light", Adw.ColorScheme.FORCE_LIGHT, None),
    ("custom", Adw.ColorScheme.FORCE_DARK, CUSTOM_COLORS),
]
SCALES = [1.0, 1.25, 1.5, 2.0]
NOW_MS = 1784028600000


def set_text_scale(scale):
    Gtk.Settings.get_default().set_property("gtk-xft-dpi", round(scale * 96 * 1024))


def wait_until(cond):
    limit = time.monotonic() + 20
    tick = GLib.timeout_add(5, lambda: True)
    while not cond():
        assert time.monotonic() < limit, "timed out waiting"
        GLib.MainContext.default().iteration(True)
    GLib.source_remove(tick)


def settle(window):
    frames = [0]

    def tick(_w, _c):
        frames[0] += 1
        if frames[0] < 6:
            window.queue_draw()
        return frames[0] < 6

    window.add_tick_callback(tick)
    wait_until(lambda: frames[0] >= 6)


def run_idle():
    done = [False]
    GLib.idle_add(lambda: (done.__setitem__(0, True), False)[1])
    wait_until(lambda: done[0])


def short_hash(data):
    return hashlib.sha256(data).hexdigest()[:16]


def snapshot_info(widget):
    parent = widget.get_parent()
    bounds = widget.compute_bounds(parent)[1]
    snap = Gtk.Snapshot()
    parent.snapshot_child(widget, snap)
    node = snap.to_node()
    if node is None:
        return "-", "-"
    node_bytes = node.serialize().get_data()
    rect = Graphene.Rect().init(
        int(bounds.origin.x // 1) - 10,
        int(bounds.origin.y // 1) - 10,
        widget.get_width() + 20,
        widget.get_height() + 20,
    )
    png = RENDERER.render_texture(node, rect).save_to_png_bytes().get_data()
    return short_hash(node_bytes), short_hash(png)


def sizes_str(widget):
    h, v = Gtk.Orientation.HORIZONTAL, Gtk.Orientation.VERTICAL
    mh = widget.measure(h, -1)
    mv = widget.measure(v, -1)
    mw = widget.measure(v, max(widget.get_width(), mh[0]))
    alloc = (widget.get_width(), widget.get_height(), widget.get_baseline())
    return " ".join(",".join(str(x) for x in part) for part in (alloc, mh, mv, mw))


def norm_classes(widget):
    out = []
    for cls in sorted(widget.get_css_classes()):
        out.append(re.sub(r"^asb-activity-\d+$", "asb-activity-N", cls))
    return out


def a11y_prop(widget, prop):
    val = LIB.gtk_test_accessible_check_property(ctypes.c_void_p(hash(widget)), int(prop), b"\x01")
    return None if val is None or val == b"undefined" else val.decode()


def a11y_label(widget):
    return a11y_prop(widget, int(Gtk.AccessibleProperty.LABEL))


def a11y_desc(widget):
    return a11y_prop(widget, int(Gtk.AccessibleProperty.DESCRIPTION))


# ---------------------------------------------------------------------------
# Data fixtures for RoundTable (100% synthetic made-up names)
# ---------------------------------------------------------------------------

def make_empty_reply():
    return {
        "nowMs": NOW_MS,
        "machines": [
            {"machineId": "desk", "name": "Desk", "state": "local"},
            {"machineId": "laptop", "name": "Laptop", "state": "online"},
            {"machineId": "studio", "name": "Studio", "state": "offline"},
        ],
        "seats": [],
        "messages": [],
        "buckets": {"unit": "hour", "startsMs": [NOW_MS - (24 - i) * 3_600_000 for i in range(24)]},
    }


def make_one_seat_reply():
    return {
        "nowMs": NOW_MS,
        "machines": [
            {"machineId": "desk", "name": "Desk", "state": "local"},
            {"machineId": "laptop", "name": "Laptop", "state": "online"},
        ],
        "seats": [
            {"id": "worker-alpha", "title": "worker-alpha", "app": "claude", "machineId": "desk", "order": 0},
        ],
        "messages": [
            {"id": "m1", "from": "worker-alpha", "to": "worker-alpha", "atMs": NOW_MS - 60_000, "status": "accepted", "reason": "", "fromLabel": "", "toLabel": ""},
        ],
        "buckets": {"unit": "hour", "startsMs": [NOW_MS - (24 - i) * 3_600_000 for i in range(24)]},
    }


def make_rich_reply(alt=False):
    machines = [
        {"machineId": "desk", "name": "Desk", "state": "local"},
        {"machineId": "laptop", "name": "Laptop", "state": "online"},
        {"machineId": "studio", "name": "Studio", "state": "online"},
        {"machineId": "archive", "name": "Archive", "state": "offline"},
    ]
    if not alt:
        seats = [
            {"id": "s0", "title": "release-plan", "app": "codex", "machineId": "desk", "order": 0},
            {"id": "s1", "title": "parser-review", "app": "claude", "machineId": "desk", "order": 1},
            {"id": "s2", "title": "very-long-session-title-over-twenty-four-chars", "app": "opencode", "machineId": "desk", "order": 2},
            {"id": "s3", "title": "docs", "app": "codex", "machineId": "laptop", "order": 3},
            {"id": "s4", "title": "build.pipeline.check", "app": "claude", "machineId": "laptop", "order": 4},
            {"id": "s5", "title": "ui_polish_pass", "app": "opencode", "machineId": "laptop", "order": 5},
            {"id": "s6", "title": "render-farm", "app": "antigravity", "machineId": "studio", "order": 6},
            {"id": "s7", "title": "alpha beta gamma", "app": "pi", "machineId": "studio", "order": 7},
            {"id": "s8", "title": "nightly-audit", "app": "mcode", "machineId": "studio", "order": 8},
            {"id": "s9", "title": "short", "app": "", "machineId": "archive", "order": 9},
            {"id": "s10", "title": "cold-backup-node", "app": "codex", "machineId": "archive", "order": 10},
            {"id": "unknown:archive", "title": "", "app": "", "machineId": "archive", "order": 11},
        ]
    else:
        seats = [
            {"id": "s0", "title": "release-plan", "app": "codex", "machineId": "desk", "order": 0},
            {"id": "s1", "title": "parser-review", "app": "claude", "machineId": "desk", "order": 1},
            {"id": "s12", "title": "new-arrival-one", "app": "claude", "machineId": "desk", "order": 2},
            {"id": "s3", "title": "docs", "app": "codex", "machineId": "laptop", "order": 3},
            {"id": "s4", "title": "build.pipeline.check", "app": "claude", "machineId": "laptop", "order": 4},
            {"id": "s5", "title": "ui_polish_pass", "app": "opencode", "machineId": "laptop", "order": 5},
            {"id": "s6", "title": "render-farm", "app": "antigravity", "machineId": "studio", "order": 6},
            {"id": "s7", "title": "alpha beta gamma", "app": "pi", "machineId": "studio", "order": 7},
            {"id": "s13", "title": "new-arrival-two", "app": "opencode", "machineId": "studio", "order": 8},
            {"id": "s9", "title": "short", "app": "", "machineId": "archive", "order": 9},
            {"id": "s10", "title": "cold-backup-node", "app": "codex", "machineId": "archive", "order": 10},
            {"id": "unknown:archive", "title": "", "app": "", "machineId": "archive", "order": 11},
        ]

    msgs = []
    mid = 0

    def add(a, b, count, status="accepted", bucket_off=1, fl="", tl=""):
        nonlocal mid
        base = NOW_MS - bucket_off * 3_600_000 + 60_000
        for i in range(count):
            msgs.append({
                "id": f"m{mid}",
                "from": a,
                "to": b,
                "atMs": base + i * 1000,
                "status": status,
                "reason": "Machine offline" if status == "not-sent" else "",
                "fromLabel": fl,
                "toLabel": tl,
            })
            mid += 1

    # Wide chord (crosses plates) + mixed not-sent ends + all-not-sent chord + same-machine chord.
    add("s0", "s1", 40, "accepted", 1)
    add("s1", "s0", 35, "accepted", 1)
    add("s0", "s6", 65, "accepted", 2)
    add("s6", "s0", 55, "written", 2)
    add("s1", "s4", 18, "accepted", 3)
    add("s4", "s1", 12, "accepted", 3)
    add("s4", "s1", 2, "not-sent", 3)
    add("s1", "s4", 1, "not-sent", 3)
    add("s3", "s7", 24, "accepted", 4)
    add("s7", "s3", 10, "held", 4)
    add("s7", "s3", 3, "not-sent", 4)
    add("s5", "s10", 8, "not-sent", 5)
    add("s10", "s5", 4, "not-sent", 5)
    add("s0", "s9", 5, "accepted", 6)
    add("s9", "s0", 2, "unknown", 6)
    add("unknown:archive", "s3", 6, "accepted", 7, fl="beta-helper")
    add("s3", "unknown:archive", 4, "accepted", 7, tl="gamma-helper")
    add("s10", "s9", 3, "accepted", 8)
    if not alt:
        add("s2", "s8", 22, "accepted", 2)
        add("s8", "s2", 14, "accepted", 2)
        add("s2", "s5", 7, "accepted", 5)
        add("s8", "s6", 9, "accepted", 4)
    else:
        add("s12", "s13", 15, "accepted", 1)
        add("s13", "s12", 11, "accepted", 1)
        add("s12", "s4", 6, "accepted", 2)

    return {
        "nowMs": NOW_MS,
        "machines": machines,
        "seats": seats,
        "messages": msgs,
        "buckets": {"unit": "hour", "startsMs": [NOW_MS - (24 - i) * 3_600_000 for i in range(24)]},
    }


def make_24_seat_reply():
    machines = [
        {"machineId": f"m{i}", "name": f"Machine {i + 1}", "state": "offline" if i == 3 else "online"}
        for i in range(4)
    ]
    apps = ["codex", "claude", "opencode", "antigravity", "pi", "mcode"]
    seats = [
        {
            "id": f"s{i}",
            "title": f"session-{i:02d}-worker" if i % 3 else f"long-session-name-number-{i:02d}-extra",
            "app": apps[i % len(apps)],
            "machineId": f"m{i // 6}",
            "order": i,
        }
        for i in range(24)
    ]
    msgs = []
    mid = 0
    for i in range(24):
        for step in (1, 5, 11):
            j = (i + step) % 24
            if i < j:
                status = "not-sent" if (i + j) % 9 == 0 else "accepted"
                for k in range(1 + ((i * 7 + j * 3) % 12)):
                    msgs.append({
                        "id": f"b{mid}",
                        "from": f"s{i}",
                        "to": f"s{j}",
                        "atMs": NOW_MS - 3_600_000 + mid * 100,
                        "status": status if k > 0 or (i + j) % 5 != 0 else "not-sent",
                        "reason": "",
                        "fromLabel": "",
                        "toLabel": "",
                    })
                    mid += 1
    return {
        "nowMs": NOW_MS,
        "machines": machines,
        "seats": seats,
        "messages": msgs,
        "buckets": {"unit": "hour", "startsMs": [NOW_MS - (24 - i) * 3_600_000 for i in range(24)]},
    }


# ---------------------------------------------------------------------------
# Part A: ActivityWindow scenes
# ---------------------------------------------------------------------------

class DemoActivityWindow(asb.ActivityWindow):
    KIND = "messages"
    TITLE = "Test activity"
    ROUTE = "/api/activity/messages"
    PERIODS = asb.MESSAGE_PERIODS
    DEFAULT_PERIOD = "7d"
    DEFAULT_SIZE = (968, 760)

    def __init__(self, app, base, colors, fetch):
        self.scroller = Gtk.ScrolledWindow(hexpand=True, vexpand=True)
        self.inner_box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6, margin_start=12, margin_end=12, margin_top=12, margin_bottom=12)
        for i in range(30):
            self.inner_box.append(Gtk.Label(label=f"Activity item {i + 1}", xalign=0))
        self.scroller.set_child(self.inner_box)
        super().__init__(None, base, fetch=fetch)
        self.application = app
        self.set_palette(colors)
        self.data_page.append(self.scroller)
        self.watch_scroll_edges()

    def render(self, data, previous):
        pass


class DummyApp:
    def get_windows(self):
        return []

    def trim_heap_later(self):
        pass

    def forget_activity(self, _kind, _window):
        pass


def fail_fetch(msg):
    def _f(_route):
        raise RuntimeError(msg)
    return _f


def capture_activity_window_scenes():
    out = {}
    app = DummyApp()
    old_read = asb.read_window_sizes
    old_write = asb.write_window_size
    asb.read_window_sizes = lambda _p=None: {}
    asb.write_window_size = lambda *_a: None
    try:
        for theme_name, scheme, custom_colors in THEMES:
            Adw.StyleManager.get_default().set_color_scheme(scheme)
            for scale in SCALES:
                set_text_scale(scale)
                tag = f"{theme_name}@{scale:g}"

                # 1. Loading page (normal 968x760 and compact 560x640).
                if scale in (1.0, 1.5) or theme_name == "dark":
                    for mode_name, w, h in (("normal", 968, 760), ("compact", 560, 640)):
                        if mode_name == "compact" and (theme_name != "dark" or scale not in (1.0, 1.5)):
                            continue
                        win = DemoActivityWindow(app, "http://127.0.0.1:1", custom_colors, fetch=fail_fetch("hold"))
                        win.set_default_size(w, h)
                        win.present()
                        settle(win)
                        win.stack.set_visible_child_name("loading")
                        win.size_status_pages()
                        settle(win)
                        nh, ph = snapshot_info(win.toolbar_view)
                        out[f"win/loading/{mode_name}/{tag}"] = {
                            "node": nh,
                            "png": ph,
                            "toolbarView": sizes_str(win.toolbar_view),
                            "toolbar": sizes_str(win.toolbar),
                            "classes": norm_classes(win),
                            "periodLabel": a11y_label(win.period_menu),
                        }
                        win.finish()
                        win.destroy()
                        run_idle()

                # 2. Error page: plain error and ACTIVITY_NO_ENGINE.
                for err_name, err_text in (
                    ("plain", "HTTP 500"),
                    ("no-engine", f"{asb.ACTIVITY_NO_ENGINE}\nConnection refused"),
                ):
                    if err_name == "plain" and theme_name != "dark" and scale != 1.0:
                        continue
                    win = DemoActivityWindow(app, "http://127.0.0.1:1", custom_colors, fetch=fail_fetch(err_text))
                    win.set_default_size(968, 760)
                    win.present()
                    settle(win)
                    win.refresh()
                    settle(win)
                    nh, ph = snapshot_info(win.toolbar_view)
                    out[f"win/error/{err_name}/{tag}"] = {
                        "node": nh,
                        "png": ph,
                        "toolbarView": sizes_str(win.toolbar_view),
                        "classes": norm_classes(win),
                        "retryClasses": sorted(win.retry_button.get_css_classes()),
                        "copyLabel": a11y_label(win.copy_command),
                    }
                    win.finish()
                    win.destroy()
                    run_idle()

                # 3. Data page + scroll edge.
                if theme_name == "custom" or scale in (1.0, 2.0):
                    win = DemoActivityWindow(app, "http://127.0.0.1:1", custom_colors, fetch=lambda _r: {"ok": True})
                    win.set_default_size(968, 760)
                    win.present()
                    settle(win)
                    win.refresh()
                    settle(win)
                    nh0, ph0 = snapshot_info(win.toolbar_view)
                    c0 = norm_classes(win)
                    win.scroller.get_vadjustment().set_value(80)
                    settle(win)
                    nh1, ph1 = snapshot_info(win.toolbar_view)
                    c1 = norm_classes(win)
                    out[f"win/data-scroll/{tag}"] = {
                        "top": {"node": nh0, "png": ph0, "classes": c0},
                        "scrolled": {"node": nh1, "png": ph1, "classes": c1},
                        "toolbarView": sizes_str(win.toolbar_view),
                    }
                    win.finish()
                    win.destroy()
                    run_idle()
    finally:
        asb.read_window_sizes = old_read
        asb.write_window_size = old_write
    return out


# ---------------------------------------------------------------------------
# Part B: RoundTable scenes + 24-seat speed bench
# ---------------------------------------------------------------------------

class TableHostWindow(Gtk.Window):
    def __init__(self, colors, scale):
        super().__init__()
        self.text_scale = scale
        self.colors = colors
        self.palette = asb.activity_palette(colors or asb.native_colors(self))
        if not colors:
            self.palette["divider"] = self.palette["rule"]
        self.thread = None
        self.data = None
        self.reader = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4, visible=False)
        self.reader.append(Gtk.Label(label="Small table reader"))
        self.center_renders = 0
        self.size_changes = 0
        self.table = asb.RoundTable(self)
        self.table.add_overlay(self.reader)
        self.set_child(self.table)

    def machine_hue(self, index):
        return asb.accent_guard(asb.machine_hue(index), self.palette["accent"], self.palette["win"])

    def open_thread(self, kind, key):
        self.thread = {"kind": kind, "key": key}

    def back_thread(self):
        self.thread = None

    def close_thread(self):
        self.thread = None

    def render_center(self):
        self.center_renders += 1

    def table_size_changed(self):
        self.size_changes += 1


def capture_table(host):
    table = host.table
    nh, ph = snapshot_info(table)
    proxies = [
        {
            "key": ["pin", p.key[1]] if p.key[0] == "pin" else ["chord", list(p.key[1])],
            "label": a11y_label(p),
            "tip": p.get_tooltip_text(),
        }
        for p in table.proxy_order
    ]
    return {
        "node": nh,
        "png": ph,
        "tableSize": sizes_str(table),
        "canvasSize": sizes_str(table.canvas),
        "label": a11y_label(table),
        "desc": a11y_desc(table),
        "small": bool(table.small),
        "readerTop": int(table.reader_top),
        "readerExtra": int(table.reader_extra),
        "keyShown": bool(table.key and table.key["shown"]),
        "proxies": proxies,
    }


def make_table_host(reply, scheme, custom_colors, scale, w=680, h=620, narrow=False, show_reader=False):
    Adw.StyleManager.get_default().set_color_scheme(scheme)
    set_text_scale(scale)
    host = TableHostWindow(custom_colors, scale)
    host.data = reply
    host.table.narrow = narrow
    host.reader.set_visible(show_reader)
    host.set_default_size(w, h)
    host.present()
    settle(host)
    view = asb.messages_view(reply)
    host.table.update(view)
    settle(host)
    run_idle()
    settle(host)
    return host, view


def capture_round_table_scenes():
    out = {}
    empty_reply = make_empty_reply()
    one_reply = make_one_seat_reply()
    rich_reply = make_rich_reply(alt=False)
    alt_reply = make_rich_reply(alt=True)

    # 1. Empty period across dark/light/custom at scale 1.
    for theme_name, scheme, custom_colors in THEMES:
        host, _ = make_table_host(empty_reply, scheme, custom_colors, 1.0, 640, 600)
        out[f"table/empty/{theme_name}"] = capture_table(host)
        host.destroy()
        run_idle()

    # 2. One seat in dark at scale 1.
    host, _ = make_table_host(one_reply, Adw.ColorScheme.FORCE_DARK, None, 1.0, 640, 600)
    out["table/one-seat/dark"] = capture_table(host)
    host.destroy()
    run_idle()

    # 3. Rich 12 seats across ALL 3 themes x ALL 4 scales.
    for theme_name, scheme, custom_colors in THEMES:
        for scale in SCALES:
            host, _ = make_table_host(rich_reply, scheme, custom_colors, scale, 680, 620)
            out[f"table/rich12/{theme_name}@{scale:g}"] = capture_table(host)
            host.destroy()
            run_idle()

    # 4. Narrow + small (< 480) with visible reader at scales 1.0 and 1.5.
    for scale in (1.0, 1.5):
        host, _ = make_table_host(rich_reply, Adw.ColorScheme.FORCE_DARK, None, scale, 420, 460, narrow=True, show_reader=True)
        out[f"table/small-reader/dark@{scale:g}"] = capture_table(host)
        host.destroy()
        run_idle()

    # 5. Interaction states on rich-12 (dark, scale 1.0).
    host, view = make_table_host(rich_reply, Adw.ColorScheme.FORCE_DARK, None, 1.0, 680, 620)
    table = host.table
    pair_key = ("s0", "s6")
    other_pair = ("s1", "s4")

    # hover seat
    table.hover["seat"] = "s0"
    table.changed()
    settle(host)
    out["table/state/hover-seat"] = capture_table(host)
    table.hover["seat"] = None

    # hover chord
    table.hover["chord"] = pair_key
    table.changed()
    settle(host)
    out["table/state/hover-chord"] = capture_table(host)
    table.hover["chord"] = None

    # hover row
    table.hover["row"] = other_pair
    table.changed()
    settle(host)
    out["table/state/hover-row"] = capture_table(host)
    table.hover["row"] = None
    table.changed()
    settle(host)

    # focus pin
    table.proxies[("pin", "s0")].grab_focus()
    settle(host)
    out["table/state/focus-pin"] = capture_table(host)

    # focus chord
    table.proxies[("chord", pair_key)].grab_focus()
    settle(host)
    out["table/state/focus-chord"] = capture_table(host)

    # clear focus before thread states
    host.set_focus(None)
    settle(host)

    # thread pair + hover other chord + hover lit chord + focus open pin
    host.thread = {"kind": "pair", "key": pair_key}
    table.sync_proxies()
    table.place_labels(preserve=True)
    table.changed()
    settle(host)
    out["table/state/thread-pair"] = capture_table(host)

    table.hover["chord"] = other_pair
    table.changed()
    settle(host)
    out["table/state/thread-pair-hover-other"] = capture_table(host)

    table.hover["chord"] = pair_key
    table.changed()
    settle(host)
    out["table/state/thread-pair-hover-lit"] = capture_table(host)
    table.hover["chord"] = None

    table.proxies[("pin", "s0")].grab_focus()
    settle(host)
    out["table/state/thread-pair-focus-open-pin"] = capture_table(host)
    host.set_focus(None)
    settle(host)

    # thread session
    host.thread = {"kind": "session", "key": "s1"}
    table.sync_proxies()
    table.place_labels(preserve=True)
    table.changed()
    settle(host)
    out["table/state/thread-session"] = capture_table(host)

    # thread status (not-sent)
    host.thread = {"kind": "status", "key": "not-sent"}
    table.sync_proxies()
    table.place_labels(preserve=True)
    table.changed()
    settle(host)
    out["table/state/thread-status-notsent"] = capture_table(host)

    # thread time (bucket containing NOW_MS - 2h)
    b_start = NOW_MS - 2 * 3_600_000
    host.thread = {"kind": "time", "key": (b_start, b_start + 3_600_000)}
    table.sync_proxies()
    table.place_labels(preserve=True)
    table.changed()
    settle(host)
    out["table/state/thread-time"] = capture_table(host)

    host.destroy()
    run_idle()

    # 6. Fixed-clock motion scenes (animations enabled, mocked GLib.get_monotonic_time).
    Gtk.Settings.get_default().set_property("gtk-enable-animations", True)
    fake_now = [10_000_000_000]
    real_monotonic = GLib.get_monotonic_time
    GLib.get_monotonic_time = lambda: fake_now[0]
    try:
        host, _ = make_table_host(rich_reply, Adw.ColorScheme.FORCE_DARK, None, 1.0, 680, 620)
        table = host.table
        # Prevent real GTK frame clock from calling tick asynchronously while we step manually.
        alt_view = asb.messages_view(alt_reply)
        table.update(alt_view, animate=True)
        if table.tick_id is not None:
            table.remove_tick_callback(table.tick_id)
            table.tick_id = None

        # 150ms into seat move
        fake_now[0] = 10_000_000_000 + 150_000
        table.canvas.queue_draw()
        settle(host)
        out["table/motion/move-150ms"] = capture_table(host)

        # 400ms into seat move (after rebuilt at 300ms)
        fake_now[0] = 10_000_000_000 + 400_000
        table.tick(table, None)
        settle(host)
        out["table/motion/move-400ms"] = capture_table(host)

        # Finish move, start 2 flights (1 accepted, 1 not-sent).
        table.stop_motion()
        fake_now[0] = 20_000_000_000
        table.fly([
            {"id": "f1", "from": "s0", "to": "s6", "atMs": NOW_MS, "status": "accepted"},
            {"id": "f2", "from": "s1", "to": "s4", "atMs": NOW_MS, "status": "not-sent"},
        ])
        if table.tick_id is not None:
            table.remove_tick_callback(table.tick_id)
            table.tick_id = None

        # 80ms: sender pin glow
        fake_now[0] = 20_000_000_000 + 80_000
        table.canvas.queue_draw()
        settle(host)
        out["table/motion/flight-80ms"] = capture_table(host)

        # 450ms: both flights mid-chord with 8 tail dots
        fake_now[0] = 20_000_000_000 + 450_000
        table.canvas.queue_draw()
        settle(host)
        out["table/motion/flight-450ms"] = capture_table(host)

        # 1050ms: first flight landed -> arrival ring; second (not-sent) flight at 85% fading
        fake_now[0] = 20_000_000_000 + 1_050_000
        table.tick(table, None)
        settle(host)
        out["table/motion/flight-1050ms"] = capture_table(host)

        host.destroy()
        run_idle()
    finally:
        GLib.get_monotonic_time = real_monotonic
        Gtk.Settings.get_default().set_property("gtk-enable-animations", False)

    # 7. 24-seat layout + draw speed benchmark (printed to stderr ONLY, never stored in JSON!).
    bench_reply = make_24_seat_reply()
    Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.FORCE_DARK)
    set_text_scale(1.0)
    host = TableHostWindow(None, 1.0)
    host.data = bench_reply
    host.set_default_size(800, 760)
    host.present()
    settle(host)
    bench_view = asb.messages_view(bench_reply)
    # Bench uses all 24 seats directly (as P11 brief requests 24 seats).
    bench_view["seated"] = [s["id"] for s in bench_reply["seats"]]
    host.table.update(bench_view)
    settle(host)
    for _ in range(3):
        host.table.layout_table(False)
        snap = Gtk.Snapshot()
        host.table.draw(snap)
        snap.to_node()
    t0 = time.perf_counter()
    for _ in range(30):
        host.table.layout_table(False)
    layout_ms = (time.perf_counter() - t0) * 1000.0 / 30.0
    t1 = time.perf_counter()
    for _ in range(60):
        snap = Gtk.Snapshot()
        host.table.draw(snap)
        snap.to_node()
    draw_ms = (time.perf_counter() - t1) * 1000.0 / 60.0
    sys.stderr.write(f"python_24seat_layout_ms={layout_ms:.3f} python_24seat_draw_ms={draw_ms:.3f}\n")
    host.destroy()
    run_idle()

    return out


def main():
    scenes = {}
    scenes.update(capture_activity_window_scenes())
    scenes.update(capture_round_table_scenes())
    set_text_scale(1.0)
    Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.FORCE_DARK)
    json.dump({"scenes": scenes}, sys.stdout, indent=2, sort_keys=True)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
