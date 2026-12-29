#!/usr/bin/env python3
"""Makes board-usage-parts-scenes.json: render nodes, pictures, sizes, and accessible values of all P14 widgets.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-usage-parts-scenes.py > board-usage-parts-scenes.json
"""
import ctypes
from datetime import datetime
import hashlib
import importlib.util
import json
import os
from pathlib import Path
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
for var in ("DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "GTK_THEME", "GTK_DEBUG", "GDK_SCALE", "GDK_DPI_SCALE"):
    os.environ.pop(var, None)

SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
SPEC = importlib.util.spec_from_file_location("asb_native", SOURCE)
asb = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(asb)
Adw, Gdk, GLib, Graphene, Gsk, Gtk, Pango = asb.Adw, asb.Gdk, asb.GLib, asb.Graphene, asb.Gsk, asb.Gtk, asb.Pango
Adw.init()
Gtk.Settings.get_default().set_property("gtk-enable-animations", False)

LIB = ctypes.CDLL("libgtk-4.so.1")
LIB.gtk_test_accessible_check_property.restype = ctypes.c_char_p

RENDERER = Gsk.CairoRenderer()
RENDERER.realize_for_display(Gdk.Display.get_default())

DARK_COLORS = {"background": "#242424", "text": "#ffffff", "accent": "#3584e4", "muted": "#9a9996", "divider": "#383838"}
LIGHT_COLORS = {"background": "#fafafa", "text": "#1e1e1e", "accent": "#3584e4", "muted": "#5e5c64", "divider": "#d8d8d8"}
CUSTOM_COLORS = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}
THEMES = [
    ("dark", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False),
    ("light", Adw.ColorScheme.FORCE_LIGHT, LIGHT_COLORS, False),
    ("custom", Adw.ColorScheme.FORCE_DARK, CUSTOM_COLORS, True),
]
SCALES = [1.0, 1.25, 1.5, 2.0]

PROVIDER = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), PROVIDER, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1)


def usage_css(palette, s):
    return "\n".join([
        f".asb-usage-row {{ min-height: {34 * s:g}px; border-bottom: 1px solid {palette['rule']}; }}",
        f".asb-usage-name {{ font-size: {13 * s:g}px; font-weight: normal; }}",
        f".asb-usage-sub {{ font-size: {11 * s:g}px; color: {palette['dim']}; }}",
        f".asb-usage-value {{ font-size: {13 * s:g}px; }}",
        f".asb-usage-small {{ font-size: {12 * s:g}px; }}",
        ".asb-mono { font-feature-settings: 'tnum' 1; }",
        f".asb-dim {{ color: {palette['dim']}; }}",
        f".asb-usage-key {{ font-size: {12 * s:g}px; color: {palette['text']}; }}",
        f".asb-usage-key-dot {{ min-width: {8 * s:g}px; min-height: {8 * s:g}px; border-radius: 50%; }}",
        "asb-usage-round:focus-visible { outline: none; }",
        "asb-usage-chart { outline: none; }",
    ])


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
    rect = Graphene.Rect().init(int(bounds.origin.x // 1) - 10, int(bounds.origin.y // 1) - 10, widget.get_width() + 20, widget.get_height() + 20)
    png = RENDERER.render_texture(node, rect).save_to_png_bytes().get_data()
    return short_hash(node_bytes), short_hash(png)


def accessible_label(widget):
    val = LIB.gtk_test_accessible_check_property(ctypes.c_void_p(hash(widget)), int(Gtk.AccessibleProperty.LABEL), b"\x01")
    return "" if val is None or val == b"undefined" else val.decode()


def sizes_str(widget):
    h, v = Gtk.Orientation.HORIZONTAL, Gtk.Orientation.VERTICAL
    mh = widget.measure(h, -1)
    mv = widget.measure(v, -1)
    mw = widget.measure(v, max(widget.get_width(), mh[0]))
    parts = [(widget.get_width(), widget.get_height(), widget.get_baseline()), mh, mv, mw]
    return " ".join(",".join(str(x) for x in p) for p in parts)


def describe(widget):
    nh, ph = snapshot_info(widget)
    role = int(widget.get_accessible_role())
    name = accessible_label(widget)
    return f"{sizes_str(widget)} | r={role} | name={json.dumps(name, ensure_ascii=False)} | node={nh} | png={ph}"


class UsageHost(Gtk.Window):
    def __init__(self, palette, has_custom, width=1000, height=700):
        super().__init__(default_width=width, default_height=height)
        self.palette = palette
        self.colors = CUSTOM_COLORS if has_custom else None


def set_theme(scheme, palette, scale):
    Adw.StyleManager.get_default().set_color_scheme(scheme)
    PROVIDER.load_from_string(usage_css(palette, scale))


# Environment check
def check_env():
    Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.FORCE_DARK)
    w = Gtk.Window(default_width=400, default_height=200)
    lbl = Gtk.Label(label="Usage over time · $1,234.56")
    w.set_child(lbl)
    w.present()
    settle(w)
    _, ph = snapshot_info(lbl)
    w.destroy()
    return [
        f"{Gtk.get_major_version()}.{Gtk.get_minor_version()}.{Gtk.get_micro_version()}",
        f"{Adw.get_major_version()}.{Adw.get_minor_version()}.{Adw.get_micro_version()}",
        Pango.version_string(),
        ph,
    ]


OUT = {"environment": check_env()}


# 1. LinkedBox + BoldWidthLayout
def scene_linked():
    results = []
    for theme_name, scheme, colors, custom in THEMES:
        palette = asb.activity_palette(colors)
        set_theme(scheme, palette, 1.0)
        win = UsageHost(palette, custom, 400, 120)
        box = asb.LinkedBox(valign=Gtk.Align.CENTER, halign=Gtk.Align.START)
        box.add_css_class("linked")
        b1 = Gtk.ToggleButton(label="Cost", active=True)
        b2 = Gtk.ToggleButton(label="Tokens", group=b1)
        for b in (b1, b2):
            b.set_layout_manager(asb.BoldWidthLayout())
            box.append(b)
        win.set_child(box)
        win.present()
        settle(win)
        results.append(f"{theme_name}/init: {describe(box)} || b1={describe(b1)} || b2={describe(b2)}")
        b1.grab_focus()
        settle(win)
        results.append(f"{theme_name}/focus1: {describe(box)}")
        b2.set_active(True)
        b2.grab_focus()
        settle(win)
        results.append(f"{theme_name}/focus2: {describe(box)} || b1={describe(b1)} || b2={describe(b2)}")
        win.destroy()
    return results


# 2. UsageBar
def scene_bars():
    results = []
    for theme_name, scheme, colors, custom in THEMES:
        palette = asb.activity_palette(colors)
        set_theme(scheme, palette, 1.0)
        win = UsageHost(palette, custom, 400, 200)
        col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=6)
        b_track = asb.UsageBar(10, track=palette["track"])
        b_track.set_segments([(40, "#d97757", "Desk · Claude: $40.00"), (60, "#c9ccd1", "Desk · Codex: $60.00")], 0.65)
        b_empty = asb.UsageBar(10, track=palette["track"])
        b_empty.set_segments([], 0)
        b_least = asb.UsageBar(6, track=palette["track"], width=120, least=2)
        b_least.set_segments([(1, palette["accent"])], 0.001)
        b_plain = asb.UsageBar(10)
        b_plain.set_segments([(30, "#4f8fe0"), (70, "#7cc48a")], 1.0)
        for b in (b_track, b_empty, b_least, b_plain):
            col.append(b)
        win.set_child(col)
        win.present()
        settle(win)
        for name, b in (("track", b_track), ("empty", b_empty), ("least", b_least), ("plain", b_plain)):
            results.append(f"{theme_name}/{name}: {describe(b)} | tip={b.get_has_tooltip()} | hit={b.segment_at(10)}")
        win.destroy()
    return results


# 3. FactsLabel
def scene_facts():
    results = []
    palette = asb.activity_palette(DARK_COLORS)
    set_theme(Adw.ColorScheme.FORCE_DARK, palette, 1.0)
    samples = [
        "Offline · seen Oct 25, 14:30",
        "if paid at API prices · without 2 unpriced models",
        "still reading · 2 of 3 machines · without 1 unpriced model",
    ]
    for width in (90, 180, 420):
        win = UsageHost(palette, False, width + 40, 240)
        col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4)
        labels = []
        for text in samples:
            lbl = asb.FactsLabel()
            lbl.add_css_class("asb-usage-sub")
            lbl.set_label(text)
            col.append(lbl)
            labels.append(lbl)
        clamp = Adw.Clamp(maximum_size=width, tightening_threshold=width, child=col)
        win.set_child(clamp)
        win.present()
        settle(win)
        run_idle()
        settle(win)
        for idx, lbl in enumerate(labels):
            shown = Gtk.Label.get_label(lbl)
            results.append(f"w={width}/s={idx}: plain={json.dumps(lbl.get_label(), ensure_ascii=False)} | shown={json.dumps(shown, ensure_ascii=False)} | {describe(lbl)}")
        win.destroy()
    return results


# 4. KeyLineLayout
def scene_key_lines():
    results = []
    palette = asb.activity_palette(DARK_COLORS)
    for scale in SCALES:
        set_theme(Adw.ColorScheme.FORCE_DARK, palette, scale)
        for width in (140, 260, 360):
            win = UsageHost(palette, False, width + 40, 200)
            box = Gtk.Box()
            layout = asb.KeyLineLayout(round(12 * scale), 4)
            box.set_layout_manager(layout)
            for idx, name in enumerate(("Codex", "Claude Code", "OpenCode", "Antigravity", "HiddenApp")):
                item = Gtk.Box(spacing=round(6 * scale))
                dot = Gtk.Box(width_request=round(8 * scale), height_request=round(8 * scale), valign=Gtk.Align.CENTER)
                dot.add_css_class("asb-usage-key-dot")
                lbl = Gtk.Label(label=name)
                lbl.add_css_class("asb-usage-key")
                item.append(dot)
                item.append(lbl)
                if name == "HiddenApp":
                    item.set_visible(False)
                box.append(item)
            clamp = Adw.Clamp(maximum_size=width, tightening_threshold=width, child=box)
            win.set_child(clamp)
            win.present()
            settle(win)
            results.append(f"s={scale}/w={width}: {describe(box)}")
            win.destroy()
    return results


# 5. UsageRowLayout
def scene_rows():
    results = []
    palette = asb.activity_palette(DARK_COLORS)
    for scale in SCALES:
        set_theme(Adw.ColorScheme.FORCE_DARK, palette, scale)
        for small, width in ((False, 800), (False, 320), (True, 260)):
            win = UsageHost(palette, False, width + 40, 240)
            col = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
            for has_state in (True, False):
                row = Gtk.Box()
                row.add_css_class("asb-usage-row")
                row.asb_slot = Gtk.Box(width_request=round(16 * scale), height_request=round(16 * scale), halign=Gtk.Align.CENTER, valign=Gtk.Align.CENTER)
                row.asb_name = Gtk.Label(label="Studio Workstation Long Name", xalign=0, ellipsize=Pango.EllipsizeMode.END)
                row.asb_name.add_css_class("asb-usage-name")
                row.asb_state = asb.FactsLabel() if has_state else None
                if row.asb_state is not None:
                    row.asb_state.add_css_class("asb-usage-sub")
                    row.asb_state.set_label("Offline · seen Oct 25, 14:30")
                row.asb_bar = asb.UsageBar(10, track=palette["track"])
                row.asb_bar.set_segments([(60, "#d97757"), (40, "#c9ccd1")], 0.72)
                row.asb_value = Gtk.Label(label="$1,234.56", xalign=1)
                row.asb_value.add_css_class("asb-mono")
                row.asb_value.add_css_class("asb-usage-value")
                row.asb_share = Gtk.Label(label="72.0%", xalign=1)
                row.asb_share.add_css_class("asb-usage-small")
                row.asb_share.add_css_class("asb-dim")
                row.asb_share.add_css_class("asb-mono")
                for c in (row.asb_slot, row.asb_name, row.asb_state, row.asb_bar, row.asb_value, row.asb_share):
                    if c is not None:
                        row.append(c)
                row.asb_value_width = round(90 * scale)
                row.set_layout_manager(asb.UsageRowLayout(row, small, scale))
                col.append(row)
            clamp = Adw.Clamp(maximum_size=width, tightening_threshold=width, child=col)
            win.set_child(clamp)
            win.present()
            settle(win)
            run_idle()
            settle(win)
            r0 = col.get_first_child()
            r1 = r0.get_next_sibling()
            results.append(f"s={scale}/small={int(small)}/w={width}/machine: {describe(r0)}")
            results.append(f"s={scale}/small={int(small)}/w={width}/app: {describe(r1)}")
            win.destroy()
    return results


# 6. UsageRound
SAMPLE_ARCS = [
    {"id": "desk", "label": "Desk", "value": 1200.5, "r0": 109.0, "r1": 131.0, "a0": -90.0, "a1": 120.0, "color": "#b692c3", "tip": "Desk: $1,200.50, 60.0% of total", "share": "60.0% of total"},
    {"id": "desk/claude", "label": "Claude Code on Desk", "value": 800.5, "r0": 134.0, "r1": 146.0, "a0": -90.0, "a1": 49.0, "color": "#d97757", "tip": "Desk · Claude Code: $800.50, 66.7% of Desk", "share": "66.7% of Desk"},
    {"id": "desk/codex", "label": "Codex on Desk", "value": 400.0, "r0": 134.0, "r1": 146.0, "a0": 49.6, "a1": 120.0, "color": "#c9ccd1", "tip": "Desk · Codex: $400.00, 33.3% of Desk", "share": "33.3% of Desk"},
    {"id": "laptop", "label": "Laptop", "value": 800.0, "r0": 109.0, "r1": 131.0, "a0": 121.5, "a1": 268.5, "color": "#7cc48a", "tip": "Laptop: $800.00, 40.0% of total", "share": "40.0% of total"},
    {"id": "laptop/opencode", "label": "OpenCode on Laptop", "value": 800.0, "r0": 134.0, "r1": 146.0, "a0": 121.5, "a1": 268.5, "color": "#7d848c", "tip": "Laptop · OpenCode: $800.00, 100.0% of Laptop", "share": "100.0% of Laptop"},
]


def scene_rings():
    results = []
    # Matrix: dark/light/custom at scale 1; dark at scales 1.25, 1.5, 2; wide & narrow; rest, hover raised=0.5 & 1.0, focus, note, empty
    configs = [
        ("dark", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.0, False, 360),
        ("light", Adw.ColorScheme.FORCE_LIGHT, LIGHT_COLORS, False, 1.0, False, 360),
        ("custom", Adw.ColorScheme.FORCE_DARK, CUSTOM_COLORS, True, 1.0, False, 360),
        ("s125", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.25, True, 290),
        ("s150", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.5, False, 360),
        ("s200", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 2.0, True, 300),
    ]
    for tag, scheme, colors, custom, scale, fill, width in configs:
        palette = asb.activity_palette(colors)
        set_theme(scheme, palette, scale)
        win = UsageHost(palette, custom, width + 40, 720)
        ring = asb.UsageRound()
        ring.text_scale = scale
        if fill:
            ring.set_fill(320.0 * scale)
        else:
            ring.set_size(320.0)
        ring.set_arcs([dict(a) for a in SAMPLE_ARCS], "$2,000.50", "if paid at API prices", asb.format_cost, "still\u00a0reading · 2\u00a0of\u00a03\u00a0machines · without\u00a02\u00a0unpriced\u00a0models")
        holder = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, width_request=width, halign=Gtk.Align.START, valign=Gtk.Align.START)
        holder.append(ring)
        scroll = Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER, child=holder)
        win.set_child(scroll)
        win.present()
        settle(win)
        results.append(f"{tag}/rest: {describe(ring)}")
        ring.set_hover(ring.arcs[1])
        ring.raised = 0.5
        ring.queue_draw()
        settle(win)
        results.append(f"{tag}/hover05: {describe(ring)}")
        ring.raised = 1.0
        ring.queue_draw()
        settle(win)
        ring.set_state_flags(Gtk.StateFlags.FOCUS_VISIBLE, False)
        settle(win)
        results.append(f"{tag}/hover10_focus: {describe(ring)}")
        ring.unset_state_flags(Gtk.StateFlags.FOCUS_VISIBLE)
        ring.set_arcs([], "$0.00", "if paid at API prices", asb.format_cost, "")
        settle(win)
        results.append(f"{tag}/empty: {describe(ring)}")
        win.destroy()
    return results


# 7. UsageChart
def scene_charts():
    results = []
    base = int(datetime(2026, 7, 13, 0, 0).timestamp() * 1000)
    series = [("codex", "Codex", "#c9ccd1"), ("claude", "Claude Code", "#d97757"), ("opencode", "OpenCode", "#7d848c")]
    bars7 = [
        {"codex": 20.0 + i * 5.0, "claude": 35.0 + (i % 3) * 12.0, "opencode": 10.0 + i * 2.0}
        for i in range(7)
    ]
    buckets7 = {"unit": "day", "startsMs": [base + i * 86_400_000 for i in range(7)], "nowMs": base + 6 * 86_400_000 + 16 * 3_600_000}

    bars_partial = [
        {"codex": 50.0, "claude": 50.0, "opencode": 50.0},
        {"codex": 80.0, "claude": 80.0, "opencode": 80.0},
        {"codex": 60.0, "claude": 60.0, "opencode": 60.0},
    ]
    buckets_partial = {
        "unit": "week",
        "startsMs": [base, base + 7 * 86_400_000, base + 14 * 86_400_000],
        "firstMs": base + 3 * 86_400_000 + 9 * 3_600_000,
        "nowMs": base + 15 * 86_400_000,
    }

    configs = [
        ("dark_wide", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.0, 860),
        ("light_wide", Adw.ColorScheme.FORCE_LIGHT, LIGHT_COLORS, False, 1.0, 860),
        ("custom_wide", Adw.ColorScheme.FORCE_DARK, CUSTOM_COLORS, True, 1.0, 860),
        ("dark_narrow", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.0, 400),
        ("s125_wide", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.25, 860),
        ("s150_narrow", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 1.5, 420),
        ("s200_wide", Adw.ColorScheme.FORCE_DARK, DARK_COLORS, False, 2.0, 1100),
    ]
    for tag, scheme, colors, custom, scale, width in configs:
        palette = asb.activity_palette(colors)
        set_theme(scheme, palette, scale)
        win = UsageHost(palette, custom, width + 40, 500)
        chart = asb.UsageChart()
        chart.set_text_scale(scale)
        chart.set_data(series, bars7, buckets7, asb.format_cost, "cost", False)
        clamp = Adw.Clamp(maximum_size=width, tightening_threshold=width, child=chart)
        win.set_child(clamp)
        win.present()
        settle(win)
        results.append(f"{tag}/rest: {describe(chart)} | builds={chart.path_builds}")
        chart.set_hover(2)
        settle(win)
        results.append(f"{tag}/hover2: {describe(chart)} | builds={chart.path_builds}")
        chart.set_hover(6)
        chart.set_state_flags(Gtk.StateFlags.FOCUS_VISIBLE, False)
        settle(win)
        results.append(f"{tag}/hover6_focus: {describe(chart)} | builds={chart.path_builds}")
        chart.unset_state_flags(Gtk.StateFlags.FOCUS_VISIBLE)
        # Animated at fixed progress 0.5
        bars7_alt = [{"codex": 60.0, "claude": 15.0, "opencode": 40.0} for _ in range(7)]
        chart.set_data(series, bars7_alt, buckets7, asb.format_cost, "cost", True)
        chart.progress = 0.5
        chart.queue_draw()
        settle(win)
        results.append(f"{tag}/anim05: {describe(chart)}")
        # Partial first + dotted equal ends
        chart.set_hover(None)
        chart.set_data(series, bars_partial, buckets_partial, asb.format_cost, "cost", False)
        settle(win)
        results.append(f"{tag}/partial_dotted: {describe(chart)}")
        # Single bucket
        chart.set_data(series, [bars7[0]], {"unit": "day", "startsMs": [base], "nowMs": base + 3_600_000}, asb.format_cost, "cost", False)
        settle(win)
        results.append(f"{tag}/single: {describe(chart)}")
        # Empty values
        chart.set_data(series, [{} for _ in range(4)], {"unit": "day", "startsMs": [base + i * 86_400_000 for i in range(4)]}, asb.format_cost, "cost", False)
        settle(win)
        results.append(f"{tag}/zeros: {describe(chart)}")
        win.destroy()
    return results


# Speed benchmark: 60 buckets, 9 series (cold draw + hover draw)
def bench_python():
    palette = asb.activity_palette(DARK_COLORS)
    set_theme(Adw.ColorScheme.FORCE_DARK, palette, 1.0)
    win = UsageHost(palette, False, 1000, 300)
    chart = asb.UsageChart()
    base = int(datetime(2026, 7, 13, 0, 0).timestamp() * 1000)
    series = [(f"s{i}", f"Series {i}", asb.MACHINE_HUES[i % 6]) for i in range(9)]
    bars = [{f"s{j}": float((i * 7 + j * 13) % 100 + 1) for j in range(9)} for i in range(60)]
    buckets = {"unit": "day", "startsMs": [base + i * 86_400_000 for i in range(60)], "nowMs": base + 59 * 86_400_000 + 3_600_000}
    chart.set_data(series, bars, buckets, asb.format_cost, "cost", False)
    clamp = Adw.Clamp(maximum_size=960, tightening_threshold=960, child=chart)
    win.set_child(clamp)
    win.present()
    settle(win)

    # Cold draw (invalidate paths_key)
    chart.paths_key = None
    builds_before = chart.path_builds
    t0 = time.perf_counter()
    snap = Gtk.Snapshot()
    chart.do_snapshot(snap)
    _ = snap.to_node()
    t1 = time.perf_counter()
    assert chart.path_builds == builds_before + 1

    # Hover draw (no path built)
    chart.set_hover(30)
    builds_hover = chart.path_builds
    iters = 20
    t2 = time.perf_counter()
    for _ in range(iters):
        snap = Gtk.Snapshot()
        chart.do_snapshot(snap)
        _ = snap.to_node()
    t3 = time.perf_counter()
    assert chart.path_builds == builds_hover
    win.destroy()
    return {"coldMs": round((t1 - t0) * 1000, 3), "hoverMs": round((t3 - t2) * 1000 / iters, 3)}


OUT["linked"] = scene_linked()
OUT["bars"] = scene_bars()
OUT["facts"] = scene_facts()
OUT["keyLines"] = scene_key_lines()
OUT["rows"] = scene_rows()
OUT["rings"] = scene_rings()
OUT["charts"] = scene_charts()

sys.stderr.write(f"python bench (60 buckets, 9 series): {bench_python()}\n")
json.dump(OUT, sys.stdout, indent=2, ensure_ascii=False)
sys.stdout.write("\n")
