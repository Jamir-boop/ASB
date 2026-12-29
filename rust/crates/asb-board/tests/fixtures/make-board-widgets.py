#!/usr/bin/env python3
"""Makes board-widgets.json: the sizes, the lines, and the pictures of the baseline widgets, and the markup of made-up Markdown.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-widgets.py > board-widgets.json
The Rust test does the same steps on its display, and skips when GTK, Pango, or the fonts are not the ones of the file. Another file:
`ASB_BOARD_WIDGETS=<file>`. `ASB_WIDGET_PICTURES=<folder>` writes each picture, here and in the Rust test.
Each line has the state of one widget: the allocation, the minimum and natural sizes, the shown text when it is not the full one, the lines of
Pango, the accessible name, and a hash of the picture."""
import ast
import copy
import ctypes
import hashlib
import importlib.util
import json
import os
import random
import sys
import time
from pathlib import Path
from types import SimpleNamespace

if os.environ.get("DISPLAY") not in [f":{number}" for number in range(9, 14)]:
    sys.exit("Run on a hidden display.")
# As in the Rust test: no settings, theme, or portal of the user
os.environ.update(GTK_A11Y="test", GSK_RENDERER="cairo", GSETTINGS_BACKEND="memory", ADW_DISABLE_PORTAL="1", LC_ALL="C.UTF-8", GDK_BACKEND="x11")
for variable in ("DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "GTK_THEME", "GTK_DEBUG", "GDK_SCALE", "GDK_DPI_SCALE"):
    os.environ.pop(variable, None)
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
SPEC = importlib.util.spec_from_file_location("asb_native", SOURCE)
asb = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(asb)
Adw, Gdk, Gio, GLib, Graphene, Gsk, Gtk, Pango = asb.Adw, asb.Gdk, asb.Gio, asb.GLib, asb.Graphene, asb.Gsk, asb.Gtk, asb.Pango
LIBRARY = ctypes.CDLL("libgtk-4.so.1")
LIBRARY.gtk_test_accessible_check_property.restype = ctypes.c_char_p
PICTURES = os.environ.get("ASB_WIDGET_PICTURES")

NO_BREAK, COMBINED = "\u00a0", "Cafe\u0301 re\u0301sume\u0301 nin\u0303o A\u030angstro\u0308m. Zu\u0308rich und Ko\u0308ln."
TEXTS = ["Board", "Check the retry limits", "Write the release notes for 2.4 and the change log", "The build is done. Two tests failed. Check the log now.",
         "Is it ready? Yes! Send it to the team and wait for the answer. It can take a while. Then close the task.",
         "Donaudampfschifffahrtselektrizitätenhauptbetriebswerkbauunterbeamtengesellschaft", "Fix internationalization of configuration.",
         "Ship it 🚀 with 👩‍💻👨‍👩‍👧 to the 🇲🇽 team. 🎉 Done today", "مراجعة حدود إعادة المحاولة قبل الإصدار القادم. ثم أرسل التقرير إلى الفريق",
         "בדוק את log של build 42 לפני release", COMBINED, "检查发布说明并更新构建日志。然后发送报告给团队，谢谢大家的努力工作。", "",
         f"Check{NO_BREAK}the{NO_BREAK}retry limits of the{NO_BREAK}engine", "  Two  spaces. And  more   ", "First line\nsecond line. Third\ttab",
         "src/components/navigation/sidebar-item.test.tsx fails", "Before\0 after a NUL character. The rest is long"]
WIDTHS = [60, 100, 140, 180, 220, 260, 320, 400]
STYLES = [(100, 1), (80, 1), (200, 1), (100, 1.5), (80, 1.5), (200, 1.5)]
CUSTOM = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}


class Clock:
    """GLib with a clock of its own for the pictures of the tiles"""
    now = None

    def __getattr__(self, name):
        return getattr(GLib, name)

    def get_monotonic_time(self):
        return GLib.get_monotonic_time() if self.now is None else self.now * 1000


CLOCK = asb.GLib = Clock()


def wait_until(is_done):
    limit = time.monotonic() + 20
    tick = GLib.timeout_add(5, lambda: True)
    while not is_done():
        assert time.monotonic() < limit, "the condition did not become true"
        GLib.MainContext.default().iteration(True)
    GLib.source_remove(tick)


def settle(window):
    frames = [0]

    def count(_window, _clock):
        frames[0] += 1
        if frames[0] < 6:
            window.queue_draw()
        return frames[0] < 6
    window.add_tick_callback(count)
    wait_until(lambda: frames[0] >= 6)


RENDERER = Gsk.CairoRenderer()
RENDERER.realize_for_display(Gdk.Display.get_default())
pictures = [0]


def image_hash(node, x, y, width, height):
    if node is None:
        return "-"
    png = RENDERER.render_texture(node, Graphene.Rect().init(x, y, width, height)).save_to_png_bytes().get_data()
    if PICTURES:
        Path(PICTURES, f"{pictures[0]:05}.png").write_bytes(png)
        pictures[0] += 1
    return hashlib.sha256(png).hexdigest()[:16]


def picture(widget):
    parent = widget.get_parent()
    bounds = widget.compute_bounds(parent)[1]
    snapshot = Gtk.Snapshot()
    parent.snapshot_child(widget, snapshot)
    return image_hash(snapshot.to_node(), int(bounds.origin.x // 1) - 10, int(bounds.origin.y // 1) - 10, widget.get_width() + 20, widget.get_height() + 20)


def accessible_name(widget):
    # A text that no widget has gives the real name back.
    name = LIBRARY.gtk_test_accessible_check_property(ctypes.c_void_p(hash(widget)), int(Gtk.AccessibleProperty.LABEL), b"\x01")
    return "" if name is None or name == b"undefined" else name.decode()


def sizes(widget):
    across, down = Gtk.Orientation.HORIZONTAL, Gtk.Orientation.VERTICAL
    parts = [(widget.get_width(), widget.get_height(), widget.get_baseline()), widget.measure(across, -1), widget.measure(down, -1),
             widget.measure(down, max(widget.get_width(), widget.measure(across, -1)[0]))]
    return " ".join(",".join(str(value) for value in part) for part in parts)


def layout_lines(layout):
    lines = " ".join(f"{line.start_index}+{line.length}" for line in layout.get_lines_readonly())
    return f"{lines}{' cut' if layout.is_ellipsized() else ''}"


def describe(widget, full):
    """One line for a widget; `full` is its full text."""
    parts = [sizes(widget)]
    if isinstance(widget, Gtk.Label):
        shown, attributes = Gtk.Label.get_label(widget), widget.get_attributes()
        parts += [layout_lines(widget.get_layout()), ",".join(str(value) for value in widget.get_layout_offsets())]
        if shown != full:
            parts.append(json.dumps(shown, ensure_ascii=False))
        if attributes is not None:
            parts.append(attributes.to_string().replace("\n", "; "))
    if isinstance(widget, asb.SentenceLabel):
        parts.append(f"{list(widget.breaks)} {list(widget.glued or ())}")
    if isinstance(widget, asb.CardTitle):
        first, second, offset, two = widget.title_layouts(widget.get_width())
        pocket = widget.pocket_line(first)
        parts += [json.dumps([first.get_text(), second.get_text(), pocket.get_text() if pocket else None], ensure_ascii=False), f"{offset:.4f} {int(two)}"]
    if isinstance(widget, asb.FolderCaption):
        pocket = widget.pocket_layout()
        parts.append(json.dumps(pocket.get_text() if pocket else None, ensure_ascii=False))
    name = accessible_name(widget)
    if name:
        parts.append(f"name {json.dumps(name, ensure_ascii=False)}")
    return " | ".join([*parts, picture(widget)])


# The CSS of the board window, from the baseline function that makes it
TREE = ast.parse(SOURCE.read_text())
WINDOW = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardWindow"))
WINDOW.bases = []
SCOPE = dict(vars(asb))
exec(compile(ast.Module(body=[WINDOW], type_ignores=[]), str(SOURCE), "exec"), SCOPE)


def board_css(colors, zoom, scale):
    loaded = []
    window = object.__new__(SCOPE["SwitchboardWindow"])
    window.css, window.badge_css = SimpleNamespace(load_from_string=loaded.append), SimpleNamespace(load_from_string=lambda _text: None)
    window.badge_colors, window.row_cache, window.focus_widgets = {}, {}, {}
    window.text_scale, window.board_zoom, window.hover_colors = scale, zoom, None
    window.card_heights, window.pocket_bottom, window.caption_px = (28, 42), 2, lambda: 11.0 * scale
    window.add_css_class = window.remove_css_class = lambda _name: None
    window.active_filter_chips = lambda: ()
    window.native_colors = lambda: {"background": "#242424", "text": "#ffffff", "accent": "#3584e4", "muted": "#9a9996", "divider": "#383838"}
    window.popover_colors, window.get_application = lambda: ("#383838", "#ffffff"), lambda: None
    window.set_palette(colors)
    return loaded[0]


CSS = [board_css(None, zoom, scale) for zoom, scale in STYLES]
PROVIDER = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), PROVIDER, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1)


class Host(Gtk.Window):
    """What the widgets read from the board window. Each call goes to `log`."""

    def __init__(self, *classes, **kwargs):
        super().__init__(**kwargs)
        for name in classes:
            self.add_css_class(name)
        self.log, self.board_zoom, self.hover_colors, self.list_columns = [], 100, None, []
        self.focus_widgets, self.motion_bounds, self.scroll = {}, {}, None
        self.pet, self.refused, self.sprites, self.pet_stage = "off", (), None, SimpleNamespace(restart=lambda: self.log.append("restart"))
        self.profile_surfaces = ("#303030", "#3a3a3a")

    def fill_columns(self, numbers):
        self.log.append(f"fill {list(numbers)}")

    def hide_copy_tag(self, button, keep_focused=False):
        if button is not None:
            self.log.append(f"hide {button.get_label()} {int(keep_focused)}")

    def light_row(self, card, milliseconds):
        self.log.append(f"light {card.asb_focus_key} {milliseconds}")

    def clear_message_light(self, card):
        self.log.append(f"clear {card.asb_focus_key}")

    def message_color(self):
        return asb.rgba("#f3c66b")

    def change_pet(self, pet):
        self.log.append(f"pet {pet}")
        if pet in self.refused:
            return False
        self.pet = pet
        return True

    def pet_sprites(self):
        return self.sprites if self.pet != "off" else None

    def badge_class(self, color):
        return f"badge-{color[1:]}"

    def take_log(self):
        log, self.log = self.log, []
        return " ".join(log)


def set_style(window, index):
    window.board_zoom = STYLES[index][0]
    PROVIDER.load_from_string(CSS[index])


# The texts in all widths, zooms, and text scales
def sentence(text, **options):
    return asb.SentenceLabel(label=text, xalign=0, wrap=True, **options)


def make_sentence(text):
    widget = sentence(text, wrap_mode=Pango.WrapMode.WORD_CHAR)
    return widget, [(widget, text)]


def make_limited(text):
    widget = sentence(text, wrap_mode=Pango.WrapMode.WORD, lines=2, ellipsize=Pango.EllipsizeMode.END)
    return widget, [(widget, text)]


def make_tooltip(text):
    widget = sentence(text, wrap_mode=Pango.WrapMode.WORD_CHAR)
    widget.no_hyphens = widget.fit_sentences = True
    return widget, [(widget, text)]


def make_caption(text):
    widget = asb.PanelCaption()
    widget.set_wrap(True)
    widget.set_label(text)
    return widget, [(widget, text)]


def make_toast(text):
    widget = asb.ToastTitle(label=text, xalign=0, wrap=True, wrap_mode=Pango.WrapMode.WORD_CHAR, lines=3, ellipsize=Pango.EllipsizeMode.END)
    widget.add_css_class("heading")
    return widget, [(widget, text)]


def make_title(text):
    widget = asb.CardTitle()
    widget.set_label(text)
    return widget, [(widget, text)]


def make_compact(text):
    widget = asb.CompactTitle()
    widget.set_label(text)
    return widget, [(widget, text)]


def where_text(text):
    # A text with an even length has no separator.
    return f"{text} ·" if len(text) % 4 else text


def make_where(text):
    line, right = Gtk.Box(spacing=6), Gtk.Box(hexpand=True, valign=Gtk.Align.BASELINE_CENTER)
    state, age = asb.label("Idle", "asb-state"), asb.label("12m ago", "caption")
    state.set_valign(Gtk.Align.BASELINE_CENTER)
    age.set_margin_start(4)
    where = asb.WhereCaption(age)
    where.add_css_class("caption")
    where.set_max_width_chars(12)
    where.set_valign(Gtk.Align.BASELINE_CENTER)
    where.space = asb.FreeSpace(where)
    for part in (where.space, where, age):
        right.append(part)
    line.append(state)
    line.append(right)
    where.set_label(where_text(text))
    return line, [(where, where_text(text)), (where.space, ""), (age, "12m ago"), (line, "")]


def make_pocket(text):
    workspace, content = Gtk.Box(spacing=7), Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=2, margin_start=8, margin_end=8)
    folder = asb.FolderCaption(xalign=0)
    folder.add_css_class("caption")
    folder.set_ellipsize(Pango.EllipsizeMode.END)
    folder.set_label(text)
    folder.set_vexpand(True)
    title = asb.CardTitle()
    # The board gives each title through this function, so none is empty or starts with a space.
    title.set_label(asb.card_title(text))
    workspace.append(folder)
    content.append(workspace)
    content.append(title)
    pocket = Gtk.Box(spacing=2, halign=Gtk.Align.END, valign=Gtk.Align.START, margin_end=5)
    pocket.add_css_class("asb-corner")
    pocket.add_css_class("asb-corner-wide")
    for _button in range(3):
        pocket.append(Gtk.Box(width_request=26, height_request=20))
    overlay = Gtk.Overlay(child=content)
    overlay.add_overlay(pocket)
    overlay.set_measure_overlay(pocket, False)
    card, cards = Gtk.ListBoxRow(child=overlay), Gtk.ListBox(selection_mode=Gtk.SelectionMode.NONE)
    card.set_css_classes(["asb-session", "asb-hovered"])
    card.asb_actions = pocket
    cards.append(card)
    return cards, [(title, title.get_label()), (folder, text)]


MAKERS = {"sentence": make_sentence, "limited": make_limited, "tooltip": make_tooltip, "caption": make_caption, "toast": make_toast,
          "title": make_title, "compact": make_compact, "where": make_where, "pocket": make_pocket}
# The state of a card: the classes of the card, and the pocket with its tag
CARD_STATES = [("", False), ("asb-key-focus", False), ("asb-hovered", True), ("asb-hovered asb-dismissed", False)]


def sheet(kind):
    window = Host("asb-column-flow", "asb-comfortable", default_width=800, default_height=600)
    set_style(window, 0)
    cells, content = [], Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    for text in TEXTS:
        for width in WIDTHS:
            child, parts = MAKERS[kind](text)
            clamp = Adw.Clamp(maximum_size=width, tightening_threshold=width, child=child)
            content.append(clamp)
            cells.append((clamp, parts))
    window.set_child(Gtk.ScrolledWindow(child=content))
    window.present()
    steps = []

    def step():
        settle(window)
        steps.append([describe(widget, text) for _clamp, parts in cells for widget, text in parts])
    step()
    for index in (1, 2, 3, 4, 5, 0):
        set_style(window, index)
        step()
    for index, (clamp, _parts) in enumerate(cells):
        width = WIDTHS[(index + 3) % len(WIDTHS)]
        clamp.set_maximum_size(width)
        clamp.set_tightening_threshold(width)
    step()
    if kind == "where":
        for index, (_clamp, parts) in enumerate(cells):
            parts[0][0].set_age("3 days ago" if index % 3 else "just now")
        step()
    for index, (_clamp, parts) in enumerate(cells):
        text = TEXTS[(index // len(WIDTHS) + 1) % len(TEXTS)]
        text = where_text(text) if kind == "where" else text
        for place, (widget, _text) in enumerate(parts):
            if place == 0 or kind == "pocket":
                shown = asb.card_title(text) if kind == "pocket" and place == 0 else text
                widget.set_label(shown)
                parts[place] = (widget, shown)
    step()
    if kind == "pocket":
        for classes, tagged in CARD_STATES:
            for _clamp, parts in cells:
                card = parts[0][0].get_ancestor(Gtk.ListBoxRow)
                card.set_css_classes(["asb-session", *classes.split()])
                (card.asb_actions.add_css_class if tagged else card.asb_actions.remove_css_class)("asb-corner-tagged")
            step()
    window.destroy()
    return steps


# The body of the board: columns, hover, lights, and pets
def board_card(key, title):
    content = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=4, margin_start=8, margin_end=8, margin_top=6, margin_bottom=6)
    mark = Gtk.Image(pixel_size=14, halign=Gtk.Align.START)
    asb.set_icon(mark, "asb-openai-symbolic")
    name = Gtk.Label(label=title, xalign=0, ellipsize=Pango.EllipsizeMode.END)
    content.append(mark)
    content.append(name)
    card = Gtk.ListBoxRow(child=content)
    card.add_css_class("asb-session")
    card.asb_focus_key, card.asb_mark = key, mark
    card.asb_copy_button, card.asb_mute_button = Gtk.Button(label=f"copy-{key}"), Gtk.Button(label=f"mute-{key}")
    return card


def board():
    window = Host("asb-column-flow", "asb-comfortable", default_width=900, default_height=420)
    set_style(window, 0)
    strip = asb.SessionStrip(orientation=Gtk.Orientation.HORIZONTAL, spacing=12, margin_start=4, margin_end=4, margin_bottom=4)
    layouts = []
    scroll = asb.ColumnScroll(vexpand=True, hscrollbar_policy=Gtk.PolicyType.AUTOMATIC, vscrollbar_policy=Gtk.PolicyType.NEVER, child=strip)
    scroll.after_layout = lambda: layouts.append(1)
    window.scroll = scroll
    for number, count in enumerate((3, 2, 0, 4, 1)):
        column = asb.SessionColumn(selection_mode=Gtk.SelectionMode.NONE, valign=Gtk.Align.START, width_request=240)
        column.add_css_class("asb-column")
        for place in range(count):
            card = board_card(f"{number}-{place}", TEXTS[(3 * number + place) % 6])
            window.focus_widgets[card.asb_focus_key] = card
            column.append(card)
        strip.append(column)
        window.list_columns.append(column)
    window.set_child(scroll)
    window.present()
    settle(window)
    lines, cards = [], window.focus_widgets

    def draw(name):
        # GTK keeps the drawing of a widget that has no queued draw.
        for widget in (strip, *window.list_columns):
            widget.queue_draw()
        lines.append(f"{name} | {picture(scroll)}")

    def places():
        skipped = "".join(str(int(column.asb_snapshot_skipped)) for column in window.list_columns)
        return f"{sizes(strip)} | {sizes(scroll)} | {' '.join(sizes(column) for column in window.list_columns)} | skipped {skipped}"
    lines.append(f"{places()} | {int(bool(layouts))}")
    draw("columns")
    window.hover_colors = CUSTOM
    draw("custom divider")

    # The highlight
    def place(card):
        bounds = card.compute_bounds(strip)[1]
        return bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height

    def hover(name):
        rectangle = "-" if strip.hover_rect is None else ",".join(f"{value:.4f}" for value in strip.hover_rect)
        painted = " ".join(key for key, card in cards.items() if card.has_css_class("asb-hover-paint"))
        draw(f"{name} {rectangle} {strip.hover_alpha:.4f} {strip.hover_animation.get_duration()} [{painted}] {window.take_log()}")

    def glide(name, target, card, values):
        strip.show_hover(target, card)
        for value in values:
            strip.advance_hover(value)
            hover(f"{name} {value}")
    first, second = cards["0-0"], cards["3-1"]
    glide("in", place(first), first, (0, .25, .5, 1))
    glide("same", place(first), first, (1,))
    glide("glide", place(second), second, (.1, .4))
    glide("back", place(cards["1-1"]), cards["1-1"], (0, .3, .75, 1))
    window.hover_colors = None
    glide("out", None, None, (0, .5, 1))
    glide("nothing", None, None, (1,))
    glide("new", place(first), first, (.6,))
    strip.clear_hover()
    hover("clear")
    glide("again", place(first), first, (.6,))
    strip.clear_hover(copy_tag=False)
    hover("clear without tags")
    strip.get_settings().set_property("gtk-enable-animations", False)
    glide("no animations", place(second), second, ())
    hover("at once")
    strip.show_hover(None)
    hover("at once out")
    strip.get_settings().set_property("gtk-enable-animations", True)

    # The motion of the cards
    strip.motion = {"0-0": (120.5, 40.25, 0), "0-1": (-20, 0, .5), "1-0": (0, 80, 1), "3-2": (-300.25, -20, 0), "4-0": (-600, 0, .25)}
    for progress in (1, .6, .05, 0):
        strip.motion_progress = progress
        draw(f"motion {progress}")
        lines.append(places())
    strip.motion_progress = .5
    window.motion_bounds = {window.list_columns[4]: (300, 540)}
    draw("motion in view")
    lines.append(places())

    # The lights
    def lights(source, target):
        rows = (cards[source], cards[target])
        ends = strip.message_ends({"rows": rows})
        lines.append(" ".join(f"{x:.4f},{y:.4f},{int(outside)}" for x, y, outside in ends))
        strip.start_flight(*rows, asb.rgba("#f3c66bcc"), ends)
        flight = strip.flights[-1]
        ring, edge, head = flight["animations"]
        lines.append(f"{ring.get_duration()} {edge.get_duration()} {head.get_duration()}")
        for value in (0, .08, .35, .5, .8, 1):
            strip.advance_flight(flight, "flight", value)
            strip.advance_flight(flight, "edge", 720 * value)
            draw(f"flight {source} {target} {value}")
        edge.skip()
        head.skip()
        draw(f"arrived {len(strip.flights)}")
        for value in (0, .3, .9):
            strip.advance_flight(flight, "ring", value)
            strip.advance_flight(flight, "edge", 720 * value)
            draw(f"ring {value}")
        ring.skip()
        draw(f"no ring {len(strip.flights)}")
        edge.skip()
        draw(f"end {len(strip.flights)}")
        strip.clear_flights()
        lines.append(f"{len(strip.flights)} {len(flight['rows'])} {len(flight['animations'])}")
    for progress in (0, .5):
        strip.motion_progress = progress
        for source, target in (("0-0", "1-1"), ("1-1", "0-0"), ("0-0", "0-2"), ("1-0", "4-0"), ("4-0", "1-0")):
            lights(source, target)

    # The pets
    sprites = asb.load_pets()
    for scale in (1, 2):
        for name in asb.PETS[1:]:
            for source, target in (("0-0", "1-1"), ("1-1", "0-0"), ("0-0", "0-2"), ("0-1", "3-0")):
                strip.motion_progress = .5 if target == "3-0" else 0
                strip.start_pet(cards[source], cards[target], sprites, name, asb.rgba("#f3c66b"), scale)
                flight = strip.flights[-1]
                end = flight["animations"][0].get_duration()
                for step in range(14):
                    time_ms = end * step // 13
                    strip.advance_pet(flight, time_ms)
                    draw(f"{name} {scale} {source} {target} {time_ms} {window.take_log()}")
                flight["animations"][0].skip()
                draw(f"end {len(strip.flights)} {len(flight['rows'])}")
    strip.motion_progress = 0

    # A card that is gone ends its light in the paint.
    strip.start_flight(cards["0-0"], cards["1-1"], asb.rgba("#ffffff"), strip.message_ends({"rows": (cards["0-0"], cards["1-1"])}))
    strip.start_pet(cards["1-1"], cards["0-0"], sprites, "cat", asb.rgba("#ffffff"), 2)
    strip.start_flight(cards["0-1"], cards["1-0"], asb.rgba("#ffffff"), strip.message_ends({"rows": (cards["0-1"], cards["1-0"])}))
    gone = cards.pop("1-1")
    draw(f"before {len(strip.flights)}")
    lines.append(f"after {len(strip.flights)}")
    cards["1-1"] = gone
    strip.clear_flights()

    # Another view
    scroll.get_hadjustment().set_value(310)
    settle(window)
    draw("scrolled")
    lines.append(places())
    lights("0-1", "3-0")
    window.list_columns[2].child_focus(Gtk.DirectionType.TAB_FORWARD)
    window.list_columns[1].child_focus(Gtk.DirectionType.TAB_FORWARD)
    lines.append(window.take_log())
    # The highlight and the lights go when the strip hides.
    glide("before unmap", place(second), second, (1,))
    strip.start_flight(cards["0-0"], cards["1-1"], asb.rgba("#ffffff"), strip.message_ends({"rows": (cards["0-0"], cards["1-1"])}))
    scroll.set_visible(False)
    lines.append(f"{strip.hover_rect} {len(strip.flights)} {window.take_log()}")
    window.destroy()
    return lines


KEYS = [("Right", 0), ("Right", 0), ("Left", 0), ("Home", 0), ("Up", 0), ("Down", 0), ("End", 0), ("Down", 0), ("Return", 0), ("KP_Enter", 0),
        ("space", 0), ("Right", 4), ("Right", 1), ("Left", 8), ("Tab", 0)]


def tiles():
    window = Host("asb-column-flow", "asb-preferences", default_width=700, default_height=420)
    set_style(window, 0)
    window.pet = "pigeon"
    strips, content = [], Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=8)
    for width in (210, 300, 340, 600):
        strip = asb.PetTiles(window)
        strips.append(strip)
        content.append(Adw.Clamp(maximum_size=width, tightening_threshold=width, child=strip))
    window.set_child(content)
    window.present()
    settle(window)
    lines = []

    def state(strip, name):
        parts = "".join(f"{int(tile.get_active())}{int(tile.get_focusable())}{int(tile.badge.get_visible())}{int(tile.chosen_at is not None)} "
                        for tile in strip.tiles)
        focus = [tile.name for tile in strip.tiles if tile.is_focus()]
        lines.append(f"{name}: {window.pet} {parts}{focus} {int(strip.tick is not None)} {window.take_log()}")
    for index in range(len(STYLES)):
        set_style(window, index)
        settle(window)
        for strip in filter(Gtk.Widget.get_visible, strips):
            lines.append(f"{sizes(strip)} | {accessible_name(strip)} | {picture(strip)}")
            lines.extend(f"{sizes(tile)} | {accessible_name(tile)} {' '.join(tile.get_css_classes())}" for tile in strip.tiles)
        # GTK warns for a tile that is too narrow for a large name.
        strips[0].set_visible(False)
    set_style(window, 0)
    strip = strips[2]
    state(strip, "start")

    def image(tile, name):
        snapshot = Gtk.Snapshot()
        tile.snapshot_picture(snapshot, tile.get_width() + 2)
        lines.append(f"{tile.name} {name} | {image_hash(snapshot.to_node(), 0, 0, 120, 100)}")
    for tile in strip.tiles:
        for elapsed in (0, 40, 111, 160, 250, 319, 320, 390, 555, 699, 700, 900):
            tile.chosen_at, CLOCK.now = 1000, 1000 + elapsed
            image(tile, f"chosen {elapsed}")
        tile.chosen_at = None
        CLOCK.now = 5000
        tile.hover(None, True)
        state(strip, f"hover {tile.name}")
        for elapsed in (0, 130, 260, 390, 520, 660, 699, 700, 1199, 1200, 1310):
            CLOCK.now = 5000 + elapsed
            image(tile, f"hover {elapsed}")
        tile.hover(None, False)
        state(strip, "leave")
        image(tile, "still")
        CLOCK.now = None
    window.refused = ("cat",)
    for key, modifiers in KEYS:
        tile = next(tile for tile in strip.tiles if tile.name == window.pet)
        taken = tile.key_pressed(None, getattr(Gdk, f"KEY_{key}"), 0, Gdk.ModifierType(modifiers))
        state(strip, f"{key} {modifiers} {int(taken)}")
    strip.tiles[3].emit("clicked")
    state(strip, "click cat")
    strip.tiles[1].emit("clicked")
    state(strip, "click crab")
    settings = strip.get_settings()
    settings.set_property("gtk-enable-animations", False)
    state(strip, "no animations")
    strip.tiles[2].emit("clicked")
    strip.tiles[2].hover(None, True)
    state(strip, "click and hover pigeon")
    image(strip.tiles[2], "still")
    settings.set_property("gtk-enable-animations", True)
    state(strip, "animations")
    strip.set_visible(False)
    state(strip, "hidden")
    window.destroy()
    return lines


def stage():
    window = Host("asb-column-flow", "asb-preferences", default_width=500, default_height=300)
    set_style(window, 0)
    sprites, lines = asb.load_pets(), []
    sample = window.pet_stage = asb.PetStage(window)
    window.set_child(Adw.Clamp(maximum_size=420, tightening_threshold=420, child=sample))
    window.present()
    lines += [" ".join(card.get_css_classes()) for card in sample.cards]
    for index in range(len(STYLES)):
        set_style(window, index)
        settle(window)
        lines.append(f"{sizes(sample)} | {accessible_name(sample)} | {picture(sample)} {window.take_log()}")
    set_style(window, 0)
    settle(window)
    for pet, has_sprites in (("off", True), ("crab", True), ("pigeon", True), ("cat", True), ("cat", False)):
        window.pet, window.sprites = pet, sprites if has_sprites else None
        sample.set_active(True)
        sample.set_active(True)
        lines.append(f"{pet} {accessible_name(sample)} {window.take_log()} {len(sample.flights)}")
        wait_until(lambda: sample.flights)
        flight = sample.flights[0]
        lines.append(f"{window.take_log()} {[animation.get_duration() for animation in flight['animations']]}")
        for step in range(8):
            if pet == "off" or not has_sprites:
                sample.advance_flight(flight, "flight", step / 8)
            else:
                sample.advance_pet(flight, flight["animations"][0].get_duration() * step // 8)
            lines.append(f"{step} {picture(sample)} {window.take_log()}")
        if step % 2:
            sample.restart()
        lines.append(f"restart {len(sample.flights)} {window.take_log()}")
        sample.set_active(False)
        lines.append(f"off {len(sample.flights)} {window.take_log()}")
    sample.get_settings().set_property("gtk-enable-animations", False)
    sample.set_active(True)
    lines.append(f"no animations {len(sample.flights)} {window.take_log()}")
    sample.get_settings().set_property("gtk-enable-animations", True)
    sample.set_visible(False)
    lines.append(f"hidden {int(sample.active)} {window.take_log()}")
    window.destroy()
    return lines


COLORS = ["", "#8296b4", "#8296B4", "#303030", "#3a3a3a", "#ffffff", "red", None, 5, ["#ffffff"], "#101010", ""]


def markers():
    window, lines = Host(), []
    marker = asb.SourceMarker(window, "#aa3333")
    for color in ["#aa3333", *COLORS]:
        marker.set_color(color)
        lines.append(f"{' '.join(sorted(marker.get_css_classes()))} {int(marker.get_visible())} {marker.configured_color}")
    return lines


def titles():
    """The first request of a title, the lines of titles with one last word, and the age of a caption that gets no room beside free space"""
    window, lines = Host("asb-column-flow", default_width=260, default_height=100), []
    title, line = asb.CardTitle(), Gtk.Box()
    window.set_child(title)
    for index in range(len(STYLES)):
        set_style(window, index)
        for count in range(24):
            # The line with the Tibetan word is higher.
            title.set_label("word " * count + "\u0f56\u0f7c\u0f51 " + "word " * 12)
            lines.append(f"{count} {tuple(title.measure(Gtk.Orientation.VERTICAL, -1))}")
    set_style(window, 0)
    for text in ("Refactor everything", "Check configuration limits", "Fix the configuration limits"):
        title.set_label(text)
        for width in range(60, 260, 4):
            first, second = title.title_layouts(width)[:2]
            lines.append(f"{width} {json.dumps([first.get_text(), second.get_text()], ensure_ascii=False)}")
    age = asb.label("12m ago", "caption")
    where = asb.WhereCaption(age)
    where.space = asb.FreeSpace(where)
    where.space.set_size_request(100, -1)
    age.connect("notify::label", lambda age, _property: lines.append(f"age {age.get_label()}"))
    for part in (where.space, where, age):
        line.append(part)
    window.set_child(line)
    for text in ("A long name of a workspace that has no room \u00b7", "ASB \u00b7"):
        where.set_label(text)
        window.present()
        settle(window)
        lines.append(f"{where.space.get_width()} {int(where.get_width() < where.natural)} {int(where.age_short)}")
    window.destroy()
    return lines


def window_image():
    """`save_snapshot`, and an image with a theme icon and one with an ASB icon"""
    window = Host("asb-column-flow", default_width=300, default_height=120)
    set_style(window, 0)
    content = Gtk.Box(spacing=6)
    for name in ("asb-pin-symbolic", "object-select-symbolic", "asb-claude-symbolic", None):
        image = Gtk.Image(pixel_size=32)
        asb.set_icon(image, name)
        content.append(image)
    content.append(Gtk.Label(label="The window image"))
    window.set_child(content)
    window.present()
    settle(window)
    path = Path(GLib.get_user_cache_dir(), "window.png")
    asb.save_snapshot(window, str(path))
    image = path.read_bytes()
    if PICTURES:
        Path(PICTURES, "window.png").write_bytes(image)
    window.destroy()
    return [hashlib.sha256(image).hexdigest()[:16]]


def environment():
    """The libraries, the theme, and the fonts of the pictures"""
    window, content = Gtk.Window(default_width=600, default_height=600), Gtk.Box(orientation=Gtk.Orientation.VERTICAL)
    for text in TEXTS:
        content.append(Gtk.Label(label=text, xalign=0))
    window.set_child(content)
    window.present()
    settle(window)
    versions = [(library.MAJOR_VERSION, library.MINOR_VERSION, library.MICRO_VERSION) for library in (Gtk, Adw)]
    result = [*(".".join(str(part) for part in version) for version in versions), Pango.version_string(), picture(content)]
    window.destroy()
    return result


RANDOM = random.Random(20261223)
MARKDOWN = ["plain text", "**bold** and *italic* and ***both***", "`code <b>` and ``two ` ticks``", "~~gone~~ **bold ~~both~~**", "[a & b](https://example.com/?a=1&b=2)",
            "[**bold** link](http://example.com)", "[no](javascript:alert(1)) [file](file:///x)", "<https://example.com> https://example.com/a_b_c", "a\0b **c\0d**", "é **ü** 🚀 *ñ*", "", "\\*no\\*",
            "**not closed", "* a * b *", "[x](https://example.com/\"q\")", "`**no bold**`", "**[a](https://e.org) `b`** c", "_a_ __b__ a_b_c", "1 < 2 & 3 > 2 \"q\" 'p'"]
PIECES = ["**", "*", "_", "__", "`", "~~", "[", "](https://e.org/a?b&c)", "](x)", "]", " ", "a", "b c", "é", "🚀", "<", "&", "\"", "\\", "\n", "https://e.org/x", ".", "(", ")", "!"]
MARKDOWN += ["".join(RANDOM.choice(PIECES) for _ in range(RANDOM.randrange(2, 14))) for _ in range(400)]

asb.Adw.init()
Adw.StyleManager.get_default().set_color_scheme(Adw.ColorScheme.FORCE_DARK)
result = {"environment": environment(), "texts": TEXTS, "widths": WIDTHS, "styles": STYLES, "css": CSS,
          "markdown": [[text, asb.md_markup(text, "#303030")] for text in MARKDOWN], "colors": COLORS, "keys": KEYS}
only = os.environ.get("ASB_WIDGET_SCENE", "")
scenes = {**{f"sheet {kind}": lambda kind=kind: sheet(kind) for kind in MAKERS}, "board": board, "tiles": tiles, "stage": stage, "markers": markers, "titles": titles,
          "window image": window_image}
result["scenes"] = {name: scene() for name, scene in scenes.items() if only in name}
json.dump(result, sys.stdout, ensure_ascii=False, separators=(",", ":"))
