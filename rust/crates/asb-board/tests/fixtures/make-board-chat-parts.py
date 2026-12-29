#!/usr/bin/env python3
"""Makes board-chat-parts.json: the places and the texts of the count strip with made-up text widths (`strips`), and the sizes, render nodes, and pictures of the
real strip, status bar, and layouts of the Messages window (`scenes`).

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-chat-parts.py > board-chat-parts.json"""
import contextlib
import importlib.util
import io
import json
import math
import random
import sys
from datetime import datetime, timedelta
from pathlib import Path
from types import SimpleNamespace

sys.argv = [sys.argv[0], "(no scene)"]
SPEC = importlib.util.spec_from_file_location("window_scenes", Path(__file__).with_name("make-board-window-scenes.py"))
base = importlib.util.module_from_spec(SPEC)
with contextlib.redirect_stdout(io.StringIO()):
    SPEC.loader.exec_module(base)
asb, Adw, Gdk, Graphene, Gsk, Gtk, Pango = base.asb, base.Adw, base.Gdk, base.asb.Graphene, base.Gsk, base.Gtk, base.asb.Pango
RANDOM = random.Random(12)
HOUR = 3_600_000
KEYS = ("Left", "Right", "Home", "End", "Return", "space", "KP_Left", "KP_Enter", "Tab")


# The replies

def starts_of(unit, count, first):
    """Hours of 60 minutes, or local days (also of 23 and 25 hours)"""
    if unit == "hour":
        return [int(first.timestamp() * 1000) + index * HOUR for index in range(count)]
    day = first.replace(hour=0, minute=0)
    return [int((day + timedelta(days=index)).timestamp() * 1000) for index in range(count)]


def reply_of(unit, starts, counts, now):
    messages = [{"id": f"{index}-{number}", "from": "a", "to": "b", "atMs": start, "status": "not-sent" if number < bad else "accepted"}
                for index, (start, (count, bad)) in enumerate(zip(starts, counts)) for number in range(count)]
    return {"nowMs": now, "machines": [], "seats": [], "messages": messages, "buckets": {"unit": unit, "startsMs": starts}}


# The strip with made-up text widths

def made_up_width(text, size):
    return round(sum(3 + ord(character) * 7 % 6 for character in text) * size / 11)


class Layout:
    def __init__(self, text, size):
        self.text, self.wide, self.high = text, made_up_width(text, size), round(size * 1.3)

    def get_pixel_extents(self):
        return None, SimpleNamespace(width=self.wide, height=self.high)

    def set_width(self, units):
        self.wide = min(self.wide, units // Pango.SCALE)

    def set_ellipsize(self, _mode):
        self.text += " (cut)"


class Strip:
    """The methods of the real strip on an object with no widget"""

    def __init__(self, scale, width, factor):
        self.opened, self.pointer, self.description = [], None, None
        self.window = SimpleNamespace(text_scale=scale, open_time=lambda *arguments: self.opened.append(list(arguments)))
        self.width, self.factor, self.height = width, factor, None
        self.buckets, self.unit, self.hover, self.partial, self.keyboard, self.in_thread, self.open = [], "hour", None, False, False, False, None

    get_width = lambda self: self.width
    get_scale_factor = lambda self: self.factor
    set_size_request = lambda self, _width, height: setattr(self, "height", height)
    update_property = lambda self, properties, values: setattr(self, "label" if properties == [Gtk.AccessibleProperty.LABEL] else "description", values[0])
    reset_property = lambda self, _property: setattr(self, "description", None)
    trigger_tooltip_query = queue_draw = lambda self: None
    set_cursor_from_name = lambda self, name: setattr(self, "pointer", name)


for name in ("pointer_moved", "clicked", "target", "focus_entered", "set_scale", "update", "x", "y", "snap", "bucket_at", "tip", "readout", "pitch", "dot_radius", "slot", "set_hover", "key_pressed", "query_tooltip",
             "hover_names", "names", "content_box"):
    setattr(Strip, name, asb.CountStrip.__dict__[name])


def strip_case():
    unit = RANDOM.choice(("hour", "day"))
    count = RANDOM.choice((0, 1, 2, 3, 7, 24, 30, 90, RANDOM.randint(0, 90)))
    first = RANDOM.choice((datetime(2026, 10, 31, 12), datetime(2026, 3, 7, 20), datetime(2026, 11, 1, 0), datetime(2026, 7, 5, 9), datetime(2025, 12, 30, 0), datetime(2026, 6, 1, 0)))
    starts, highest = starts_of(unit, count, first), RANDOM.choice((0, 1, 5, 12))
    counts = [(number, RANDOM.choice((0, 0, 0, RANDOM.randint(0, number)))) for number in (RANDOM.randint(0, highest) for _ in starts)]
    now = RANDOM.choice((starts[-1], starts[-1] + HOUR - 1, starts[-1] + HOUR, starts[-1] + 23 * HOUR, starts[-1] - 1)) if starts else 5
    size = RANDOM.choice((1, 1.25, 1.5, 2)), RANDOM.choice((0, 100, 1400, RANDOM.randint(100, 1400), RANDOM.randint(100, 400))), RANDOM.choice((1, 1, 2, 3))
    strip = Strip(*size)
    asb.activity_layout = lambda _widget, text, size, *_rest: Layout(text, size)
    strip.set_scale()
    strip.update(reply_of(unit, starts, counts, now))
    strip.open = RANDOM.choice((None, RANDOM.randrange(count))) if count else None
    case = {"unit": unit, "starts": starts, "counts": counts, "now": now, "scale": size[0], "width": size[1], "factor": size[2], "open": strip.open, "height": strip.height, "label": strip.label}
    placed = lambda items: [[item.text, item.wide, x] for item, x in items]
    if count:
        ends, caption, dot_x = strip.names()
        case.update(names=[placed(ends), placed(caption), dot_x], radius=strip.dot_radius(), bottom=strip.content_box()[3],
                    points=[[strip.x(index), strip.y(bucket[1]), strip.snap(strip.x(index)), strip.snap(strip.y(bucket[1])), *strip.slot(index)] for index, bucket in enumerate(strip.buckets)])
    steps = []
    for _ in range(12):
        kind = RANDOM.choice(("move", "move", "leave", "key", "key", "key", "click", "focus", "update"))
        step = [kind]
        if kind in ("move", "click"):
            middle = (strip.x(0) + strip.x(1)) / 2 if count > 1 else 7.5
            step.append(RANDOM.choice((RANDOM.uniform(-20, size[1] + 20), middle, 0)))
            (strip.pointer_moved if kind == "move" else lambda _controller, x, y: strip.clicked(None, 1, x, y))(None, step[1], 0)
        elif kind == "leave":
            strip.set_hover(None)
        elif kind == "key":
            step.append(RANDOM.choice(KEYS))
            step.append(strip.key_pressed(None, getattr(Gdk, f"KEY_{step[1]}"), 0, 0))
        elif kind == "focus":
            strip.focus_entered()
        else:
            strip.update(reply_of(unit, starts, counts, now))
        tooltip = SimpleNamespace(text=None)
        tooltip.set_text = lambda text: setattr(tooltip, "text", text)
        has_tooltip = strip.query_tooltip(None, 0, 0, False, tooltip)
        state = [strip.hover, strip.keyboard, strip.description, tooltip.text if has_tooltip else None, strip.opened]
        strip.opened = []
        if strip.hover is not None:
            ends, layout, x, icon_x, icon = strip.hover_names()
            state += [placed(ends), layout.text, layout.wide, x, icon_x, icon]
        steps.append([step, state])
    return {**case, "steps": steps}


real_layout = asb.activity_layout
strips = [strip_case() for _ in range(300)]
asb.activity_layout = real_layout


# The real widgets

THEMES = (("dark", True, {"background": "#242424", "text": "#ffffff", "accent": "#3584e4", "muted": "#9a9996", "divider": "#383838"}),
          ("light", False, {"background": "#fafafa", "text": "#1e1e1e", "accent": "#3584e4", "muted": "#5e5c64", "divider": "#d8d8d8"}), ("custom", True, base.CUSTOM))
scenes = {}
opened = []


def look(widget):
    parent = widget.get_parent()
    snapshot = Gtk.Snapshot()
    parent.snapshot_child(widget, snapshot)
    node, bounds = snapshot.to_node(), widget.compute_bounds(parent)[1]
    if node is None:
        return "- -"
    place = Graphene.Rect().init(math.floor(bounds.origin.x) - 10, math.floor(bounds.origin.y) - 10, widget.get_width() + 20, widget.get_height() + 20)
    picture = base.RENDERER.render_texture(node, place).save_to_png_bytes().get_data()
    return " ".join(base.hashlib.sha256(data).hexdigest()[:16] for data in (node.serialize().get_data(), picture))


def show(child, width, height=300):
    # The clamp gives the child a width that is less than the least width of a window.
    window = Gtk.Window(default_width=width + 40, default_height=height, child=Adw.Clamp(maximum_size=width, tightening_threshold=width, child=child))
    window.present()
    base.settle(window)
    return window


def host(palette, scale=1):
    return SimpleNamespace(text_scale=scale, palette=palette, table=SimpleNamespace(chord_gray=lambda _palette: "#8a8a8a"), open_time=lambda *arguments: opened.append(list(arguments)))


def share_scenes():
    for theme, is_dark, colors in THEMES:
        base.STYLE.set_color_scheme(Adw.ColorScheme.FORCE_DARK if is_dark else Adw.ColorScheme.FORCE_LIGHT)
        lines = []
        for width in (60, 337):
            share = asb.StatusShare(host(asb.activity_palette(colors)))
            share.set_valign(Gtk.Align.START)
            window = show(share, width)
            for counts in ([0, 0, 0, 0, 0], [465, 8, 0, 3, 0], [100_000, 1, 1, 1, 1], [0, 0, 0, 0, 5], [1, 1, 1, 0, 0]):
                share.update(dict(zip(asb.ACTIVITY_STATUSES, counts)))
                base.settle(window)
                lines.append(f"{width} {counts} {share.get_width()}x{share.get_height()} {look(share)}{base.accessible_text(share, Gtk.AccessibleProperty.LABEL, 'label')}")
            window.destroy()
        scenes[f"status bar, {theme}"] = lines


REPLIES = {
    "a day": ("hour", 24, datetime(2026, 10, 24, 15), [(index * 7 % 11, 1 if index % 6 == 0 and index * 7 % 11 else 0) for index in range(24)], 5),
    "a week": ("day", 7, datetime(2026, 10, 19), [(3, 0), (0, 0), (12, 2), (4, 0), (4, 4), (0, 0), (2, 1)], 5),
    "a full week": ("day", 7, datetime(2026, 10, 19), [(1, 0), (2, 0), (3, 0), (4, 0), (5, 0), (6, 0), (7, 0)], 24 * HOUR),
    "a quarter": ("day", 90, datetime(2026, 7, 27), [(index * 13 % 17, 2 if index % 9 == 4 and index * 13 % 17 > 1 else 0) for index in range(90)], 5),
    "one": ("day", 1, datetime(2026, 10, 19), [(3, 1)], 5),
    "two": ("hour", 2, datetime(2026, 10, 19, 23), [(3, 1), (1, 0)], 5),
    "none": ("day", 0, datetime(2026, 10, 19), [], 5),
}


def strip_scenes():
    for name, (unit, count, first, counts, after) in REPLIES.items():
        starts = starts_of(unit, count, first)
        reply = reply_of(unit, starts, counts, starts[-1] + after if starts else 5)
        for (theme, is_dark, colors), width, scale in ((THEMES[0], 340, 1), (THEMES[1], 712, 1.25), (THEMES[2], 170, 1.5), (THEMES[2], 90, 2)):
            base.STYLE.set_color_scheme(Adw.ColorScheme.FORCE_DARK if is_dark else Adw.ColorScheme.FORCE_LIGHT)
            strip = asb.CountStrip(host(asb.activity_palette(colors), scale))
            strip.in_thread = width == 712
            strip.set_margin_top(20)
            strip.set_margin_start(20)
            button = Gtk.Button(label="x")
            box = Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
            box.append(button)
            box.append(strip)
            window = show(box, width)
            button.grab_focus()
            lines = []

            def take(step):
                base.settle(window)
                cursor = strip.get_cursor()
                lines.append(f"{step}: {strip.get_width()}x{strip.get_height()} {look(strip)} {strip.hover} {strip.keyboard} {cursor.get_name() if cursor else '-'} {json.dumps(opened)}"
                             + base.accessible_text(strip, Gtk.AccessibleProperty.LABEL, "label") + base.accessible_text(strip, Gtk.AccessibleProperty.DESCRIPTION, "description"))
                opened.clear()
            take("empty")
            strip.update(reply)
            take("reply")
            place = strip.get_width()
            for x in (0, place * .37, place * .5, place * .71, place):
                strip.pointer_moved(None, x, 5)
                take(f"move {x:.3f}")
                strip.clicked(None, 1, x, 5)
            for key in ("Left", "Left", "Return", "Home", "Right", "Tab"):
                taken = strip.key_pressed(None, getattr(Gdk, f"KEY_{key}"), 0, 0)
                take(f"{key} {taken}")
            strip.set_hover(None)
            strip.grab_focus()
            window.set_focus_visible(True)
            take("focus")
            if count:
                button.grab_focus()
                for index in {count - 1: 0, count // 2: 0}:
                    strip.open = index
                    strip.update(reply)
                    take(f"open {index}")
                    strip.grab_focus()
                    take("focus on the open bucket")
                    button.grab_focus()
                    strip.key_pressed(None, Gdk.KEY_Return, 0, 0)
                    take("Enter on the open bucket")
            window.destroy()
            scenes[f"strip of {name}, {theme}, {width} px, scale {scale}"] = lines


ACROSS, DOWN = Gtk.Orientation.HORIZONTAL, Gtk.Orientation.VERTICAL


def sizes(widget):
    measures = [widget.measure(DOWN, size) for size in (-1, *(size for size in (0, 7, 60, 111, 180, 400, 5000) if size >= widget.measure(ACROSS, -1)[0]))]
    measures += [widget.measure(ACROSS, size) for size in (-1, *(size for size in (0, 7, 60, 111, 400) if size >= widget.measure(DOWN, -1)[0]))]
    places = []

    def add(child):
        place = child.compute_bounds(widget)[1]
        places.append(f"{place.origin.x:.3f},{place.origin.y:.3f},{place.size.width:.0f}x{place.size.height:.0f},{child.get_baseline()}")
        for item in child:
            add(item)
    for child in widget:
        add(child)
    return f"{widget.get_request_mode():d} {widget.get_width()}x{widget.get_height()} {json.dumps([list(measure) for measure in measures])} {' '.join(places)}"


LONG = "A long line with many words that does not fit in a narrow place"


def text(value, **fields):
    return Gtk.Label(label=value, xalign=0, wrap=True, **fields)


def layout_scenes():
    base.STYLE.set_color_scheme(Adw.ColorScheme.FORCE_DARK)
    for width in (50, 130, 260, 700):
        lines = []

        def take(name, widget):
            grid = Gtk.Grid()
            grid.attach(widget, 0, 0, 1, 1)
            # The content has the height that it needs, also when the window is lower.
            window = show(Gtk.ScrolledWindow(hscrollbar_policy=Gtk.PolicyType.NEVER, child=grid), width)
            lines.append(f"{name}: {sizes(widget)}")
            window.destroy()

        def box(layout, *children):
            result = Gtk.Box()
            result.set_layout_manager(layout)
            for child in children:
                result.append(child)
            return result
        for name, align in (("start", Gtk.Align.START), ("end", Gtk.Align.END), ("fill", Gtk.Align.FILL)):
            block = Gtk.Box(orientation=DOWN, halign=align, hexpand=True)
            block.set_layout_manager(asb.ThreadBlockLayout(orientation=DOWN))
            block.append(text(LONG, max_width_chars=30))
            block.append(text("short"))
            block.append(text("hidden", visible=False))
            take(f"block {name}", block)
        for name, children in (("empty", ()), ("tall", (Gtk.Picture(),)), ("plain", (Gtk.Label(label="x"),)), ("both", (Gtk.Picture(), text(LONG)))):
            take(f"block {name}", box(asb.ThreadBlockLayout(orientation=DOWN), *children))
        for first, second, gap in (("Sender 12:34", "Accepted", 6), ("Sender with a long name 12:34", LONG, 9), ("a", "b", 0), (LONG, LONG, 6)):
            head = asb.ThreadHeadLayout()
            head.gap = gap
            take(f"head {gap}", box(head, text(first), text(second)))
        for plans in ({}, {0: 60.7, 1: 33.3}, {0: 500, 1: 0, 2: 88.5}):
            layout = asb.CenterLayout()
            layout.gap = 3 + len(plans)
            children = [text(LONG), text("12"), text("two words here"), text("hidden", visible=False)]
            layout.widths = {children[index]: plan for index, plan in plans.items()}
            take(f"center {len(plans)}", box(layout, *children))
        take("center empty", box(asb.CenterLayout()))
        for cap in (math.inf, 60, 100, 425):
            take(f"cap {cap}", box(asb.CapLayout(cap), text(LONG)))
        take("cap hidden", box(asb.CapLayout(100), text(LONG, visible=False)))
        take("cap empty", box(asb.CapLayout(100)))
        for request in (-1, 180):
            stack = asb.LedgerStack(hhomogeneous=False, vhomogeneous=False, width_request=request)
            stack.add_named(text(LONG), "one")
            stack.add_named(text("two"), "two")
            take(f"ledger {request}", stack)
        for shown in ("one", "two", None):
            line = Gtk.Box(spacing=4)
            stack = asb.TotalStack(hhomogeneous=False, vhomogeneous=False)
            large = Gtk.Label(use_markup=True, label="<span size='24pt'>1,234</span>", valign=Gtk.Align.BASELINE_FILL)
            for name, child in (("one", large), ("two", text("two", valign=Gtk.Align.BASELINE_FILL))):
                stack.add_named(child, name)
            if shown:
                stack.set_visible_child_name(shown)
            else:
                stack.remove(stack.get_child_by_name("one"))
                stack.remove(stack.get_child_by_name("two"))
            line.append(stack)
            line.append(text("8 not sent", valign=Gtk.Align.BASELINE_FILL))
            take(f"total {shown}", line)
        scenes[f"layouts, {width} px"] = lines
    route = Gtk.Label()
    lines = []
    for is_broken in (True, False):
        route.asb_route = "One → Two", "One\n→ Two"
        asb.set_route(route, is_broken)
        lines.append(json.dumps(route.get_label(), ensure_ascii=False) + base.accessible_text(route, Gtk.AccessibleProperty.LABEL, "label"))
    scenes["route"] = lines


share_scenes()
strip_scenes()
layout_scenes()
compact = lambda value: json.dumps(value, ensure_ascii=False, separators=(",", ":"))
print('{"strips": [\n' + ",\n".join(map(compact, strips)) + '\n], "scenes": {\n' + ",\n".join(f"{compact(name)}: {compact(lines)}" for name, lines in scenes.items()) + "\n}}")
