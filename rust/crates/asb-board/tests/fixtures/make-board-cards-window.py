#!/usr/bin/env python3
"""Makes board-cards-window.json: the corner buttons and the marks of the baseline cards, and the plan of its renders, for made-up sessions
(always the same input).

Use: TZ=America/New_York ASB_BASELINE=<folder of ASB 1.26.0> python3 make-board-cards-window.py > board-cards-window.json
It has no GTK: the methods of the baseline window run with widgets that only record the calls."""
import ast
import copy
import json
import os
import random
import sys
import time
from pathlib import Path
from types import SimpleNamespace

if os.environ.get("TZ") != "America/New_York":
    sys.exit("Run with TZ=America/New_York.")
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
TREE = ast.parse(SOURCE.read_text())
# The code before the import of GTK, and the class of the window.
NODES = TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))]
WINDOW = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardWindow"))
WINDOW.bases = []
SCOPE = {"__file__": str(SOURCE)}
exec(compile(ast.Module(body=[*NODES, WINDOW], type_ignores=[]), str(SOURCE), "exec"), SCOPE)
Window = SCOPE["SwitchboardWindow"]
NOTHING = lambda *_args, **_kwargs: None
NOW, MINUTE = 1_790_000_000_000, 60_000


class Widget:
    """A widget that keeps what the board writes"""

    def __init__(self, child=None, is_visible=False, tooltip=None):
        self.classes, self.child, self.visible, self.tooltip = set(), child, is_visible, tooltip
        self.sensitive, self.focusable, self.label, self.icon, self.properties, self.states = True, True, "", None, {}, {}

    add_css_class = lambda self, name: self.classes.add(name)
    remove_css_class = lambda self, name: self.classes.discard(name)
    has_css_class = lambda self, name: name in self.classes
    set_visible = lambda self, value: setattr(self, "visible", value)
    get_visible = lambda self: self.visible
    set_sensitive = lambda self, value: setattr(self, "sensitive", value)
    set_focusable = lambda self, value: setattr(self, "focusable", value)
    set_label = lambda self, value: setattr(self, "label", value)
    get_label = lambda self: self.label
    get_child = get_first_child = lambda self: self.child
    get_tooltip_text = lambda self: self.tooltip
    set_tooltip_text = lambda self, value: setattr(self, "tooltip", value)
    get_mapped = lambda _self: False
    update_property = lambda self, names, values: self.properties.update(zip(names, values))
    reset_property = lambda self, name: self.properties.pop(name, None)
    update_state = lambda self, names, values: self.states.update(zip(names, values))


SCOPE.update(
    Gtk=SimpleNamespace(AccessibleProperty=SimpleNamespace(LABEL="name", DESCRIPTION="description", KEY_SHORTCUTS="keys"),
                        AccessibleState=SimpleNamespace(BUSY="busy", DISABLED="disabled")),
    set_icon=lambda image, name: setattr(image, "icon", name), time=SimpleNamespace(**{**vars(time), "time": lambda: NOW / 1000}))
chosen = random.Random(20261224)
chance = lambda percent: chosen.randrange(100) < percent


def session(index):
    """A session with some odd values: a key that is missing, `null`, and a number in the place of a truth value"""
    truth = lambda percent: chosen.choice((True, True, True, 1)) if chance(percent) else chosen.choice((False, False, None, 0))
    row = {"id": f"s{index}", "state": chosen.choice(("working", "idle", "idle", "waiting", "unknown", "blocked", "strange"))}
    for key, percent in (("pending", 30), ("unread", 30), ("alert", 12), ("questionAttention", 15), ("questionPending", 15), ("actionRequired", 25),
                         ("actionAttention", 20), ("discardResult", 20), ("pinned", 25), ("drawer", 25), ("muted", 25), ("remote", 25), ("openChoice", 10)):
        if chance(75):
            row[key] = truth(percent)
    if chance(90):
        row["title"] = chosen.choice(("Write the notes", "", " ", "Untitled session", "Untitled remote session", "Two\n lines", "Größe 😀", "x" * 200))
    if chance(40):
        row["lastOutcome"] = chosen.choice(("stopped", "limit", "failed", "", None, "completed"))
    if chance(30):
        # The mark reads the clock of the system, so a reset is long over or far away.
        row["limitResetsAtMs"] = chosen.choice((8e15, 8_000_000_000_000_000, NOW - MINUTE, NOW, 1e20, True, "soon", 0))
    if chance(50):
        row["mutedUntilMs"] = chosen.choice((NOW + 25 * MINUTE, NOW + 1500 * MINUTE, NOW, NOW - 1, 0, None, 1.5, True))
    if chance(50):
        row["drawerUntilMs"] = chosen.choice((NOW + 432 * MINUTE, NOW - MINUTE, 0, None))
    for key, values in (("reference", ("asb:1/0123456789abcdef/codex/one", "", "two\nlines", None)), ("compactReference", ("asb:0123/abcdefgh", None)),
                        ("referenceUnavailable", ("unknown-source", "not-ready", "strange", None)), ("machineName", ("Studio", "", None))):
        if chance(35):
            row[key] = chosen.choice(values)
    return row


def shown(button, icon):
    return {"visible": button.visible, "sensitive": button.sensitive, "focusable": button.focusable, "classes": sorted(button.classes), "action": button.asb_action,
            "icon": icon and icon.icon, "tooltip": button.tooltip, "properties": button.properties, "states": button.states}


def button_case(index):
    window, row = object.__new__(Window), session(index)
    window.board_zoom = chosen.choice((80, 100, 150))
    window.column_pixel_width = SCOPE["zoomed"](chosen.choice((189, 190, 239, 240)), window.board_zoom) - chosen.choice((0, 0, 1))
    window.mute_for, window.drawer_for = chosen.choice(SCOPE["MUTE_CHOICES"]), chosen.choice(SCOPE["DRAWER_CHOICES"])
    window.copy_kind = chosen.choice(SCOPE["COPY_KINDS"])
    window.session_actions = {row["id"]} if chance(20) else set()
    window.view, actions, dot = "comfortable", Widget(), Widget(Widget())
    card = Widget()
    card.asb_view, card.asb_thread, card.asb_dot, card.asb_actions = "comfortable", row, dot, actions
    card.asb_read_timer, card.asb_read_generation = 1 if chance(20) else None, 0
    card.asb_copy_timer, card.asb_mute_done = 1 if chance(25) else None, None
    if card.asb_copy_timer and chance(50):
        card.asb_mute_done = chosen.choice(tuple(SCOPE["MUTE_DONE"].values()))
    card.asb_read_button, card.asb_pin_button = Widget(dot), Widget(Widget(), is_visible=True)
    card.asb_where_box, card.asb_age_label = SimpleNamespace(remove=NOTHING, append=NOTHING), Widget()
    # The chips are widgets with no rule but the visible one.
    chips = Widget()
    card.asb_open_chips = chips
    has_chips = bool(row.get("openChoice"))
    ended, feedback = [], []
    window.clear_read_feedback = lambda widget: (ended.append(1), setattr(widget, "asb_read_timer", None))
    window.update_mute_tag = window.update_copy_tag = NOTHING
    window.update_copy_feedback = lambda _widget, done: feedback.append(done)
    is_active = chance(50)
    window.hovered_card = card if is_active else None
    window.key_focus_row = card if is_active and chance(50) else None
    if chance(20):
        card.add_css_class("asb-dismissed")
    has_hover_buttons = chance(75)
    if has_hover_buttons:
        for name in ("copy", "mute", "drawer"):
            button = Widget(Widget())
            button.get_parent = lambda: actions
            setattr(card, f"asb_{name}_button", button)
        card.asb_drawer_button.visible = chance(50)
        card.asb_copy_button.asb_tag_shown = chance(30)
        card.asb_drawer_words = card.asb_drawer_dots = card.asb_mute_words = card.asb_mute_dots = None
    before = {"zoom": window.board_zoom, "width": window.column_pixel_width, "muteFor": window.mute_for, "drawerFor": window.drawer_for, "copyKind": window.copy_kind,
              "active": is_active, "pending": bool(window.session_actions), "read": bool(card.asb_read_timer), "copied": bool(card.asb_copy_timer),
              "muteDone": card.asb_mute_done, "copyTag": has_hover_buttons and card.asb_copy_button.asb_tag_shown,
              "drawer": card.asb_drawer_button.visible if has_hover_buttons else None, "dismissed": "asb-dismissed" in card.classes}
    window.update_card_actions(card, NOW)
    buttons = {"read": shown(card.asb_read_button, None), "pin": shown(card.asb_pin_button, card.asb_pin_button.child)}
    if has_hover_buttons:
        for name in ("copy", "mute", "drawer"):
            button = getattr(card, f"asb_{name}_button")
            buttons[name] = shown(button, button.child)
    result = {"row": row, "state": before, "buttons": buttons, "ends": bool(ended), "feedback": feedback[0] if feedback else None,
              "wide": "asb-corner-wide" in actions.classes, "chips": [chips.visible, card.asb_age_label.visible] if has_chips else None, "marks": []}
    for view, is_lit in (("comfortable", False), ("comfortable", True), ("compact", False)):
        window.view, card.asb_drawer_lit, card.asb_compact_pin = view, is_lit, Widget()
        window.clear_glyph_moves = NOTHING
        window.update_indicator(card)
        glyph = dot.child
        result["marks"].append({"card": sorted(card.classes & {"asb-unread", "asb-drawer", "asb-drawer-wait"}), "dot": sorted(dot.classes), "visible": dot.visible,
                                "glyph": glyph.label if glyph.visible else None, "pin": card.asb_compact_pin.visible})
    return result


cards, index = [], 0
while len(cards) < 1500:
    index += 1
    try:
        cards.append(button_case(index))
    except (AttributeError, TypeError) as error:
        # A value that 1.26.0 does not take
        assert "NoneType" in str(error), error


# The plan of a render


def range_case():
    window = object.__new__(Window)
    window.column_pixel_width, page = chosen.choice((1, 160, 238, 240, 301, 600)), chosen.choice((1.0, 300.0, 620.0, 1000.5))
    window.scroll, window.list_body = SimpleNamespace(get_hadjustment=NOTHING), SimpleNamespace(get_margin_start=lambda: 4, get_spacing=lambda: 12)
    value = chosen.choice((0.0, chosen.uniform(-50, 5000), float(chosen.randrange(5000)), 252.0 * chosen.randrange(9), -400.0))
    has_sides = chance(50)
    return [window.column_pixel_width, value, page, has_sides, *window.column_range(value, page, sides=has_sides)]


class Column:
    """A column with no cards: the moves are not part of the plan."""
    asb_width, asb_activation = 0, 1
    get_parent = get_first_child = lambda _self: None
    set_size_request = disconnect = NOTHING


def plan_case():
    """Some lists, one after the other: the columns that fill, and if the cards move or the board starts again"""
    window = object.__new__(Window)
    log, position = [], [0.0]
    SCOPE.update(column_cards=lambda _column: [], listed_cards=lambda _column: [], GLib=SimpleNamespace(idle_add=NOTHING), label=lambda text, _css: (log.append(text), Widget())[1],
                 motion_allowed=lambda *_args: False, column_moves=lambda _cards, _target: ([], []))
    Widget.set_wrap = Widget.set_hexpand = Widget.set_margin_top = NOTHING
    adjustment = SimpleNamespace(get_value=lambda: position[0], get_page_size=lambda: page)
    window.scroll = SimpleNamespace(get_hadjustment=lambda: adjustment)
    window.list_body = SimpleNamespace(get_margin_start=lambda: 4, get_spacing=lambda: 12, clear_hover=lambda copy_tag: None, append=NOTHING, get_first_child=NOTHING,
                                       add_tick_callback=lambda _call: 1)
    window.search = SimpleNamespace(get_text=lambda: "")
    window.drawer_dot, window.drawer_only = Widget(), Widget()
    window.states, window.profiles, window.pending, window.archived, window.drawer_view = set(), set(), False, chance(30), chance(25)
    window.closed, window.focused_id, window.focus_generation, window.context_menu = False, None, 0, None
    window.layout_signature, window.row_cache, window.focus_widgets, window.filled_columns, window.open_errors = None, {}, {}, frozenset(), {}
    window.card_limit, window.show_all_cards, window.row_cache_trim, window.motion_from = 0, False, None, None
    focused = [None]
    window.focus_key, window.get_focus = lambda: focused[0], NOTHING
    for name in ("cancel_side_fill", "sync_row_panel", "queue_number_keys", "cancel_motion", "clear_read_feedback", "clear_message_light", "restore_position"):
        setattr(window, name, NOTHING)
    window.cancel_scroll = lambda: log.append("scroll")
    window.new_column, window.mend_columns = Column, lambda *_args, **_kwargs: []
    window.prepare_card = lambda row, _changed: window.row_cache.setdefault(row["id"], Widget())
    pins = []
    window.hold_board_parts = lambda _rows, parts, _inputs, order, _now: (pins.append(order), parts)[1]
    window.release_row = window.attach_column = NOTHING
    Widget.get_parent = NOTHING
    threads, steps = [{"id": f"s{index}", "pinned": chance(20), "pinIndex": chosen.randrange(4), "drawer": chance(20), "archived": chance(20)}
                      for index in range(chosen.choice((3, 30, 70)))], []
    everything = threads
    window.view, window.row_height, window.board_zoom, window.column_width = "compact", 22, 100, 240
    window.geometry, page = (620, 300), 612.0
    for _step in range(6):
        change = chosen.choice(("order", "order", "order", "remove", "view", "size", "scroll", "scroll", "focus", "focus", "nothing", "gap", "gone"))
        if change == "order":
            threads = chosen.sample(threads, len(threads))
        elif change == "remove" and threads:
            threads = threads[1:]
        elif change == "gone":
            threads = [] if threads else everything
        elif change == "gap" and threads:
            threads = [{**threads[0], "asbOrderGap": chosen.randrange(3)}, *threads[1:]]
        elif change == "view":
            window.view, window.row_height = chosen.choice((("compact", 22), ("comfortable", 68)))
        elif change == "size":
            window.geometry = chosen.choice(((620, 300), (300, 300), (1400, 500), (1, 1)))
            page = float(window.geometry[0] - 8)
        elif change == "scroll":
            position[0] = float(chosen.randrange(3000))
        elif change == "focus" and threads:
            focused[0] = chosen.choice(threads)["id"]
        window.dashboard = {"threads": threads}
        rows = threads if chance(93) else []
        window.visible_rows = lambda: rows
        del log[:], pins[:]
        old, window.hover_after_layout = window.filled_columns, False
        Window.render_board(window)
        assert old is not None
        result = "repack" if log and log[0] == "scroll" else "reorder" if window.hover_after_layout else "nothing"
        steps.append({"threads": [[row["id"], row["pinned"], row["pinIndex"], row["drawer"], row["archived"], row.get("asbOrderGap", 0)] for row in threads], "rows": len(rows), "view": window.view, "size": window.geometry, "page": page, "rowHeight": window.row_height, "position": position[0],
                      "focused": focused[0], "archived": window.archived, "drawerView": window.drawer_view, "result": result, "filled": sorted(window.filled_columns),
                      "side": window.side_columns, "view columns": window.fill_view, "width": window.column_pixel_width, "columns": window.columns, "pins": pins[0], "drawer": window.drawer_count,
                      "empty": window.layout_signature[5]})
    return steps


ranges = [range_case() for _ in range(1000)]
plans = [plan_case() for _ in range(100)]
print(json.dumps({"now": NOW, "cards": cards, "ranges": ranges, "plans": plans}, ensure_ascii=False, separators=(",", ":")))
