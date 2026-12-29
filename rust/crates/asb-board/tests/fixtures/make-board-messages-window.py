#!/usr/bin/env python3
"""Makes the results of 1.26.0 for the Messages window: programs with what it shows after each step.

    scenes   board-messages-window-scenes.json: a window on the screen, with its places, its render nodes, and its scroll offsets
    texts    board-messages-window.json: more programs in a window that is never on the screen, and the CSS of random palettes
    speed    how long 1.26.0 needs for a thread with 600 messages (only prints)

A program has made-up machines, seats, and messages, a size, a text scale, a theme, and a list of steps. The result of a step is the hash of the
widget tree of the window (names, classes, texts, places, accessible values), and the routes, the threads, and the scroll offsets as text. A
program that does not give the same result two times is left out: 1.26.0 has a race there.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-messages-window.py scenes [<programs> [<seed>]] > <file>

`ASB_MESSAGES_DUMP=<folder>` writes the whole tree of each step into a file, as the Rust test does.
"""
import ctypes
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
from urllib.parse import parse_qs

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
Adw, Gdk, GLib, Graphene, Gtk = asb.Adw, asb.Gdk, asb.GLib, asb.Graphene, asb.Gtk
Adw.init()
HOME = tempfile.TemporaryDirectory(prefix="asb-messages-")
asb.THEME_PATH = Path(HOME.name) / "theme.json"
LIB = ctypes.CDLL("libgtk-4.so.1")
LIB.gtk_test_accessible_check_property.restype = ctypes.c_char_p
SETTINGS = Gtk.Settings.get_default()
SETTINGS.set_property("gtk-enable-animations", False)
DUMP = os.environ.get("ASB_MESSAGES_DUMP")

NOW = 1_784_028_600_000
HOUR, DAY = 3_600_000, 86_400_000
CUSTOM = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}
BLACK = {"background": "#000000", "text": "#d0d0d0", "accent": "#e0474c", "muted": "#a0a0a0", "divider": "#303030"}
STATUSES = ("accepted", "written", "held", "not-sent", "unknown")
REASONS = ("", "Machine offline", "Refused", "Too large", "Rate limited", "Other <reason> & more")
TITLES = ("docs", "release-plan", "parser-review", "a very long session title that no pin can hold in one line", "build.pipeline.check", "ui_polish_pass",
          "e\u0301te\u0301 combining", "emoji \U0001f600 title", "<b>markup</b> & more", "", "nul\0after", "日本語のセッション", "x", "two  spaces")
TEXTS = (("Short text.", 1), ("Check the guide and keep the release steps in order. ", 12), ("Line one\nLine two\n\n", 3), ("", 1), ("unbroken", 60),
         ("A very long text with words. ", 172), ("nul\0after", 1), ("emoji \U0001f469\u200d\U0001f4bb and e\u0301", 4), None)


# The made-up engine: the Rust test has the same one.
def fetch_reply(state, route):
    state["routes"].append(route)
    path, _mark, query = route.partition("?")
    args = {key: values[0] for key, values in parse_qs(query, keep_blank_values=True).items()}
    data = state["program"]["replies"][state["reply"]]
    unit, count = {"24h": ("hour", 24), "7d": ("day", 7), "30d": ("day", 30)}[args["period"]]
    first = NOW - NOW % HOUR + HOUR - count * HOUR if unit == "hour" else data["midnight"] - (count - 1) * DAY
    size = HOUR if unit == "hour" else DAY
    starts = [first + index * size for index in range(count)]
    records = [record for record in data["messages"] if record["atMs"] >= starts[0]]
    if path == "/api/activity/messages":
        if state["window_error"]:
            raise RuntimeError(state["window_error"])
        return {"period": args["period"], "nowMs": data["nowMs"], "buckets": {"unit": unit, "startsMs": starts}, "machines": data["machines"],
                "seats": data["seats"], "truncated": False,
                "messages": [{key: value for key, value in record.items() if key not in ("text", "times")} for record in records]}
    if state["error"] is not None:
        raise RuntimeError(state["error"])
    if "all" in args:
        mine = [record for record in records if int(args.get("from", 0)) <= record["atMs"] < int(args.get("to", 2 ** 62))]
    elif "seat" in args:
        mine = [record for record in records if args["seat"] in (record["from"], record["to"])]
    elif "status" in args:
        mine = [record for record in records if record["status"] == args["status"]]
    else:
        mine = [record for record in records if (record["from"], record["to"]) in ((args["a"], args["b"]), (args["b"], args["a"]))]
    shown = mine[-int(args.get("limit", 60)):]
    return {"total": len(mine), "messages": [dict({key: value for key, value in record.items() if key != "times"},
                                                  text=None if record["text"] is None else record["text"] * record["times"]) for record in shown]}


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
    done = []
    GLib.idle_add(lambda: done.append(1))
    wait_until(lambda: done)


def accessible(widget, prop):
    value = LIB.gtk_test_accessible_check_property(ctypes.c_void_p(hash(widget)), int(prop), b"\x01")
    return None if value is None or value == b"undefined" else value.decode()


def number(value):
    return f"{value:.3f}"


def dump(widget, is_mapped, depth=0, lines=None):
    """One line for each widget. The scrollbars fade by themselves, so they have none."""
    lines = [] if lines is None else lines
    if isinstance(widget, Gtk.Scrollbar):
        return lines
    classes = " ".join(sorted(re.sub(r"^asb-activity-\d+$", "asb-activity-N", name) for name in widget.get_css_classes()))
    found, place = widget.compute_bounds(widget.get_parent()) if is_mapped else (False, None)
    bounds = " ".join(number(value) for value in (place.get_x(), place.get_y(), place.get_width(), place.get_height())) if found else "-"
    parts = [f"{'  ' * depth}{widget.get_css_name()} [{classes}] {bounds}", f"v{int(widget.get_visible())}m{int(widget.get_mapped())}"
             f"s{int(widget.get_sensitive())}t{int(widget.get_can_target())}f{int(widget.get_focusable())}",
             f"{int(widget.get_halign())},{int(widget.get_valign())},{int(widget.get_hexpand())},{int(widget.get_vexpand())}",
             f"{widget.get_margin_start()},{widget.get_margin_end()},{widget.get_margin_top()},{widget.get_margin_bottom()}",
             ",".join(str(value) for value in widget.get_size_request()), repr_text(widget.get_tooltip_text()),
             repr_text(accessible(widget, Gtk.AccessibleProperty.LABEL)), repr_text(accessible(widget, Gtk.AccessibleProperty.DESCRIPTION))]
    if isinstance(widget, Gtk.Label):
        parts.append(f"{repr_text(widget.get_label())} {int(widget.get_ellipsize())},{int(widget.get_wrap())},{int(widget.get_wrap_mode())},"
                     f"{widget.get_lines()},{widget.get_width_chars()},{widget.get_max_width_chars()},{int(widget.get_justify())},"
                     f"{number(widget.get_xalign())},{int(widget.get_selectable())},{int(widget.get_use_markup())}")
    if isinstance(widget, Gtk.Image):
        parts.append(f"{widget.get_icon_name()} {widget.get_pixel_size()}")
    if isinstance(widget, Gtk.Box) and type(widget.get_layout_manager()) is Gtk.BoxLayout:
        parts.append(f"{widget.get_spacing()},{int(widget.get_homogeneous())}")
    if isinstance(widget, Gtk.Stack):
        parts.append(f"{widget.get_visible_child_name()}")
    if isinstance(widget, Gtk.ScrolledWindow):
        parts.append(f"{int(widget.get_policy()[1])},{int(widget.get_propagate_natural_height())}")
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


def buttons(widget, found=None):
    found = [] if found is None else found
    child = widget.get_first_child()
    while child is not None:
        # The buttons that a user can click: also in a window that is not on the screen, a page behind another one has none.
        if child.get_visible() and child.get_child_visible():
            if isinstance(child, Gtk.Button) and child.get_sensitive():
                found.append(child)
            buttons(child, found)
        child = child.get_next_sibling()
    return found


class App:
    def get_windows(self):
        return []

    def trim_heap_later(self):
        pass


def thread_text(thread):
    return None if thread is None else [thread["kind"], list(thread["key"]) if isinstance(thread["key"], tuple) else thread["key"], thread["title"],
                                        thread["target"], thread["limit"]]


def play(program):
    scheme = Adw.ColorScheme.FORCE_LIGHT if program["theme"] == "light" else Adw.ColorScheme.FORCE_DARK
    Adw.StyleManager.get_default().set_color_scheme(scheme)
    SETTINGS.set_property("gtk-xft-dpi", round(program["scale"] * 96 * 1024))
    state = {"program": program, "reply": 0, "routes": [], "error": None, "window_error": None}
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
    results, css = [], short_hash(re.sub(r"asb-activity-\d+", "asb-activity-N", window.palette_css(window.palette)).encode())
    for step, action in enumerate(program["steps"]):
        frame, handler = [], 0
        clock = window.get_frame_clock()
        if is_mapped:
            handler = clock.connect("after-paint", lambda *_: frame.append(scroll_values(window)))
        try:
            run_step(window, state, action)
        except AttributeError as error:
            # Between a new period and its first reply, 1.26.0 fails in each part that needs the reply. In the program, only the callback ends.
            assert "'NoneType' object has no attribute 'get'" in str(error), error
        lit = [message_id for message_id, block in window.thread_blocks.items() if block.has_css_class("asb-msg-hl")]
        for message_id in lit:
            window.thread_blocks[message_id].remove_css_class("asb-msg-hl")
        rest()
        if is_mapped:
            clock.disconnect(handler)
        while is_mapped and window.thread_steps_left():
            rest()
        rest()
        lines = dump(window.data_page, is_mapped)
        if DUMP:
            Path(DUMP, f"{program['name']}-{step:02}-py.txt").write_text(json.dumps(action) + "\n" + "\n".join(lines) + "\n")
        routes, state["routes"] = state["routes"], []
        shown = {
            "tree": short_hash("\n".join(lines).encode()), "routes": routes, "thread": thread_text(window.thread), "stack": [thread_text(item[0]) for item in window.thread_stack], "lit": lit,
            "stick": window.thread_stick, "blocks": len(window.thread_blocks), "tip": window.table.disc_tip,
        }
        if is_mapped:
            shown["nodes"] = [node_hash(widget) for widget in (window.table, window.thread_list, window.stats, window.thread_head)]
            shown["scroll"], shown["focus"] = scroll_values(window), focus_text(window)
            if action[0] in ("open", "session", "bucket", "back", "escape", "alt-left", "step", "older") and window.thread is not None:
                # The new list is at its place in its first frame.
                shown["frame"] = frame[0]
        results.append(shown)
    window.finish()
    window.destroy()
    settle_idle()
    return {"css": css, "steps": results}


class Window(asb.MessagesWindow):
    def set_application(self, _application):
        """The made-up application is no GtkApplication."""


def focus_text(window):
    """The widget with the focus: its name, its classes, and its accessible name"""
    widget = window.get_focus()
    if widget is None:
        return None
    return f"{widget.get_css_name()} [{' '.join(sorted(widget.get_css_classes()))}] {repr_text(accessible(widget, Gtk.AccessibleProperty.LABEL))}"


def scroll_values(window):
    scrolls = [scroll.get_vadjustment() for scroll in (window.thread_scroll, window.narrow_scroll)]
    return [number(value) for scroll in scrolls for value in (scroll.get_value(), scroll.get_upper())]


def make_window(state):
    return Window(App(), "http://127.0.0.1:1", fetch=lambda route: fetch_reply(state, route), clock=lambda: NOW)


def settle_idle():
    done = []
    GLib.idle_add(lambda: done.append(1))
    wait_until(lambda: done)


def run_step(window, state, action):
    name, *values = action
    if name == "refresh":
        state["reply"] = values[0]
        window.refresh()
    elif name == "period":
        window.set_period(values[0])
    elif name == "error":
        state["error"] = values[0]
    elif name == "window-error":
        state["window_error"] = values[0]
    elif name == "open":
        kind, key, target = values
        key = tuple(key) if isinstance(key, list) else key
        window.open_thread(kind, key, message_id=target)
    elif name == "session":
        window.show_session(*values)
    elif name == "bucket":
        window.open_time(values[0], values[1])
    elif name == "click":
        found = buttons(window.data_page)
        if found:
            found[int(values[0] * len(found))].emit("clicked")
    elif name == "back":
        window.back_thread()
    elif name == "escape":
        window.thread_closed_at = time.monotonic()
        window.window_key(None, Gdk.KEY_Escape, 0, Gdk.ModifierType(0))
    elif name == "alt-left":
        window.window_key(None, Gdk.KEY_Left, 0, Gdk.ModifierType.ALT_MASK)
    elif name == "step":
        window.step_time(values[0])
    elif name == "older":
        if window.thread is not None:
            window.show_older(None)
    elif name == "scroll":
        adjustment = window.thread_scroll.get_vadjustment()
        adjustment.set_value(values[0] * (adjustment.get_upper() - adjustment.get_page_size()))
    elif name == "outer":
        adjustment = window.narrow_scroll.get_vadjustment()
        adjustment.set_value(values[0] * (adjustment.get_upper() - adjustment.get_page_size()))
    elif name == "hover":
        seat, chord = values
        seated, chords = window.view["seated"] if window.view else [], window.table.chord_keys
        window.table.hover["seat"] = seated[int(seat * len(seated))] if seat is not None and seated else None
        window.table.hover["chord"] = chords[int(chord * len(chords))] if chord is not None and chords else None
        window.table.changed()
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
        raise ValueError(name)


# The made-up programs.
def make_reply(rng, counts, extra=0, base=None):
    if base is not None:
        data = json.loads(json.dumps(base))
        for index in range(extra if data["seats"] else 0):
            last = data["messages"][-1]["atMs"] if data["messages"] else NOW - HOUR
            data["messages"].append(make_message(rng, data, f"n{len(data['messages'])}-{index}", min(NOW - 1, last + rng.choice((0, 1, 30_000)))))
        if rng.random() < .3 and data["machines"]:
            rng.choice(data["machines"])["state"] = rng.choice(("offline", "online"))
        return data
    machines = [{"machineId": f"m{index}", "name": ("Desk", "Laptop", "Studio <1>", "", "Büro", "Archive with a long name")[index],
                 "state": rng.choice(("local", "online", "offline"))} for index in range(rng.randint(1, 6))]
    seat_count, message_count = counts
    # Seats of two machines that are not in the reply alternate in the circle: the table draws them arc by arc.
    machine_ids = [machine["machineId"] for machine in machines] + (["gone", "left"] * 2 if rng.random() < .3 else [])
    seats = [{"id": f"s/{index}", "title": rng.choice(TITLES), "app": rng.choice(("codex", "claude", "opencode", "pi", "")),
              "machineId": rng.choice(machine_ids), "order": index} for index in range(seat_count)]
    seats += [{"id": f"unknown:{machine['machineId']}", "title": "Other sessions", "app": "", "machineId": machine["machineId"], "order": 90}
              for machine in machines if rng.random() < .4]
    data = {"nowMs": rng.choice((NOW, NOW, 0)), "midnight": NOW - 11 * HOUR - 30 * 60_000, "machines": machines, "seats": seats, "messages": []}
    span = rng.choice((HOUR, 20 * HOUR, 6 * DAY, 28 * DAY))
    times = sorted(NOW - rng.randrange(1, span) // 60_000 * 60_000 - 1 for _ in range(message_count))
    data["messages"] = [make_message(rng, data, f"r{index}", at) for index, at in enumerate(times)] if seats else []
    return data


def make_message(rng, data, message_id, at):
    seats = [seat["id"] for seat in data["seats"]]
    favorites = seats[:4] if rng.random() < .6 else seats
    status = rng.choice(STATUSES) if rng.random() < .4 else "accepted"
    text = rng.choice(TEXTS)
    source, target = rng.choice(favorites), rng.choice(favorites if rng.random() < .97 else ["not-a-seat"])
    return {"id": message_id, "from": source, "to": target, "atMs": at, "status": status, "reason": rng.choice(REASONS) if status == "not-sent" else "",
            "fromLabel": rng.choice(("", "beta-helper")) if source.startswith("unknown:") else "",
            "toLabel": rng.choice(("", "gamma-helper", "beta-helper")) if target.startswith("unknown:") else "",
            "text": None if text is None else text[0], "times": 1 if text is None else text[1]}


def make_step(rng, replies):
    data = rng.choice(replies)
    seats = [seat["id"] for seat in data["seats"]] or ["nobody"]
    messages = data["messages"]
    record = rng.choice(messages) if messages else None

    def pair():
        # The two ends in the order of the circle: the machine, and then the order of the seat.
        machines = [machine["machineId"] for machine in data["machines"]]
        order = {seat["id"]: (machines.index(seat["machineId"]) if seat["machineId"] in machines else 99, seat["order"]) for seat in data["seats"]}
        return sorted((record["from"], record["to"]), key=lambda end: (order.get(end, (100, 0)), end))
    options = [
        (6, lambda: ["click", rng.random()]),
        (2, lambda: ["open", "pair", pair(), record["id"] if rng.random() < .5 else None] if record else ["back"]),
        (2, lambda: ["session", rng.choice(seats + ["gone-session"]), rng.choice(("", "A title"))]),
        (2, lambda: ["open", "status", rng.choice(STATUSES), None]),
        (3, lambda: ["open", "all", "all", None]),
        (3, lambda: ["bucket", rng.randrange(0, 31), rng.random() < .5]),
        (2, lambda: ["step", rng.choice((-1, 1))]),
        (3, lambda: ["back"]), (2, lambda: ["escape"]), (1, lambda: ["alt-left"]),
        (3, lambda: ["period", rng.choice(("24h", "7d", "30d"))]),
        (3, lambda: ["refresh", rng.randrange(len(replies))]),
        (1, lambda: ["error", rng.choice((None, "Cannot reach the engine.", ""))]),
        (1, lambda: ["window-error", rng.choice((None, None, "HTTP 500"))]),
        (2, lambda: ["older"]), (4, lambda: ["scroll", rng.choice((0, .2, .5, .8, 1))]), (2, lambda: ["outer", rng.choice((0, .4, 1))]),
        (2, lambda: ["hover", rng.choice((None, rng.random())), None]), (2, lambda: ["hover", None, rng.choice((None, rng.random()))]),
        (2, lambda: ["size", *rng.choice(((1200, 760), (968, 760), (760, 700), (560, 640), (480, 520), (968, 460)))]),
        (1, lambda: ["scale", rng.choice((1, 1.5))]), (1, lambda: ["palette", rng.choice(("native", "custom", "black"))]), (1, lambda: ["hide"]),
    ]
    return rng.choices([option for _weight, option in options], [weight for weight, _option in options])[0]()


def make_program(number_, seed, is_mapped=True):
    rng = random.Random(f"{seed}-{number_}")
    seats = rng.choice((0, 1, 2, 5, 12, 24))
    is_long = number_ % (12 if is_mapped else 40) == 0
    count = rng.choice((300, 640) if is_long else (0, 1, 3, 12, 40, 90) if is_mapped else (0, 1, 2, 5, 12, 30))
    first = make_reply(rng, (seats, count))
    replies = [first, make_reply(rng, None, rng.choice((0, 1, 4)), first), make_reply(rng, (rng.choice((0, 3, 9)), rng.choice((0, 2, 30))))]
    steps = [["refresh", 0]] + ([["period", rng.choice(("7d", "30d"))]] if rng.random() < .7 else [])
    if is_long:
        steps += [["period", "30d"], ["open", "all", "all", None], ["scroll", 0]] + [["older"]] * (9 if count > 600 else 3)
    steps += [make_step(rng, replies) for _ in range(rng.randint(8, 14))]
    if not is_mapped:
        steps = [step for step in steps if step != ["hide"]]
    if rng.random() < .1:
        # A request that waits for the first reply
        steps.insert(0, ["session", first["seats"][0]["id"] if first["seats"] else "nobody", "Waiting"])
    return {"name": f"{'p' if is_mapped else 't'}{number_:03}", "mapped": is_mapped, "size": rng.choice(((1200, 760), (968, 760), (968, 760), (760, 700), (560, 640), (480, 560))),
            "scale": rng.choice((1, 1, 1.5)), "theme": rng.choice(("dark", "light", "custom", "black")), "replies": replies, "steps": steps}


def make_css(rng):
    """The CSS of a random palette at a random text scale. Half of the palettes are the custom colors of a user."""
    color = lambda: rng.choice(("#%06x" % rng.randrange(1 << 24), "#000000", "#ffffff", "#808080")) if rng.random() < .2 else "#%06x" % rng.randrange(1 << 24)
    colors = {name: color() for name in ("background", "text", "accent", "muted", "divider")}
    scale, is_custom = rng.choice((1, 1.1, 1.25, 1.5, 2, round(rng.uniform(.5, 3), 3))), rng.random() < .5
    palette = asb.activity_palette(colors)
    if not is_custom:
        palette["divider"] = palette["rule"]
    window = SimpleNamespace(css_scope=".asb-activity-N", text_scale=scale, palette=palette)
    window.machine_hue = lambda index: asb.ActivityWindow.machine_hue(window, index)
    return {"colors": colors, "scale": scale, "isCustom": is_custom, "css": short_hash(asb.MessagesWindow.palette_css(window, palette).encode())}


def print_speed():
    text = "Check the guide and keep the release steps in order. "
    messages = [{"id": f"long-{index}", "from": "docs" if index % 3 == 0 else "release-plan", "to": "release-plan" if index % 3 == 0 else "docs",
                 "atMs": NOW - 700_000 + index * 1000, "status": "accepted", "reason": "", "fromLabel": "", "toLabel": "", "times": 4 + index % 5, "text": text}
                for index in range(600)]
    seats = [{"id": name, "title": name, "app": "codex", "machineId": "m0", "order": index} for index, name in enumerate(("docs", "release-plan"))]
    reply = {"nowMs": NOW, "midnight": NOW - 11 * HOUR, "machines": [{"machineId": "m0", "name": "Desk", "state": "local"}], "seats": seats, "messages": messages}
    window = make_window({"program": {"replies": [reply]}, "reply": 0, "routes": [], "error": None, "window_error": None})
    base_fetch = window.fetch
    window.fetch = lambda route: base_fetch(route + "&limit=600" if "/thread" in route else route)
    window.present()
    window.refresh()
    settle(window)
    drawn, start = [], time.monotonic()
    window.open_thread("all", "all")
    opened, blocks = time.monotonic() - start, len(window.thread_blocks)
    window.get_frame_clock().connect("after-paint", lambda *_: drawn.append(1))
    wait_until(lambda: drawn)
    first = time.monotonic() - start
    wait_until(lambda: not window.thread_steps_left())
    sys.stderr.write(f"600 messages: open {opened * 1000:.1f} ms ({blocks} blocks), first frame {first * 1000:.1f} ms, whole list {time.monotonic() - start:.2f} s\n")


def main():
    mode = sys.argv[1]
    if mode == "speed":
        return print_speed()
    is_mapped = mode == "scenes"
    count, seed = int(sys.argv[2]) if len(sys.argv) > 2 else 22 if is_mapped else 140, sys.argv[3] if len(sys.argv) > 3 else "messages"
    start, left_out = int(os.environ.get("ASB_MESSAGES_FIRST", "0")), []
    print("{", end="")
    if not is_mapped:
        rng = random.Random(f"{seed}-css")
        print('"css": [\n' + ",\n".join(json.dumps(make_css(rng)) for _ in range(200)) + "\n],")
    print('"programs": [', end="")
    is_first = True
    for index in range(start, start + count):
        program = make_program(index, seed, is_mapped)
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
