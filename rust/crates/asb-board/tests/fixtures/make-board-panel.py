#!/usr/bin/env python3
"""Makes board-panel.json: the texts of the baseline cards and row panels, the meaning of the keys on them, and the requests of their actions, for
made-up sessions (always the same input).

Use: TZ=America/New_York ASB_BASELINE=<folder of ASB 1.26.0> python3 make-board-panel.py > board-panel.json
It opens no display: the methods of the baseline window run with widgets that only record the calls."""
import ast
import copy
import json
import os
import random
import sys
import time
from pathlib import Path
from types import SimpleNamespace

import gi

gi.require_version("Gdk", "4.0")
from gi.repository import Gdk

if os.environ.get("TZ") != "America/New_York":
    sys.exit("Run with TZ=America/New_York.")
os.environ["HOME"] = "/home/person"
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
TREE = ast.parse(SOURCE.read_text())
GTK_IMPORT = next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))
WINDOW = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardWindow"))
WINDOW.bases = []
# These parts come after the import of GTK.
LATER = {"SHORTCUT_MASK", "CARD_KEY_ALT", "CARD_KEY_MASK", "CARD_KEY_SLOTS", "set_panel_label"}
later = [node for node in TREE.body[GTK_IMPORT:] if isinstance(node, ast.FunctionDef) and node.name in LATER
         or isinstance(node, ast.Assign) and {name.id for target in node.targets for name in ast.walk(target) if isinstance(name, ast.Name)} & LATER]
ANY = type("Any", (), {"__getattr__": lambda self, name: name})
clock = [0]
SCOPE = {"__file__": str(SOURCE), "Gdk": Gdk}
exec(compile(ast.Module(body=[*TREE.body[:GTK_IMPORT], *later, WINDOW], type_ignores=[]), str(SOURCE), "exec"), SCOPE)
NOTHING = lambda *_args, **_kwargs: None
SCOPE.update(
    Gtk=SimpleNamespace(AccessibleProperty=ANY(), AccessibleState=ANY(), AccessibleTristate=SimpleNamespace(TRUE=1, FALSE=0)),
    GLib=SimpleNamespace(Variant=lambda _kind, value: value, idle_add=NOTHING, source_remove=NOTHING),
    set_icon=lambda image, name: setattr(image, "icon", name), time=SimpleNamespace(**{**vars(time), "time": lambda: clock[0] / 1000}))
Window = SCOPE["SwitchboardWindow"]
# The mark of a row reads the clock of the system, which is after all times here.
limit_left = SCOPE["limit_left"]
SCOPE["limit_left"] = lambda row, now_ms=None: limit_left(row, 1_798_000_000_000 if now_ms is None else now_ms)
NOW, MINUTE, HOUR = 1_790_000_000_000, 60_000, 3_600_000
chosen = random.Random(20261225)
chance = lambda percent: chosen.randrange(100) < percent


class Widget:
    """A widget that keeps what the board writes"""

    def __init__(self, parent=None, **fields):
        self.classes, self.parent, self.visible, self.sensitive = set(), parent, True, True
        self.label, self.icon, self.tooltip, self.properties, self.states, self.age = "", None, None, {}, {}, None
        vars(self).update(fields)

    add_css_class = lambda self, name: self.classes.add(name)
    remove_css_class = lambda self, name: self.classes.discard(name)
    has_css_class = lambda self, name: name in self.classes
    set_visible = lambda self, value: setattr(self, "visible", value)
    get_visible = lambda self: self.visible
    set_sensitive = lambda self, value: setattr(self, "sensitive", value)
    get_sensitive = lambda self: self.sensitive
    set_label = lambda self, value: setattr(self, "label", value)
    set_age = lambda self, value: setattr(self, "age", value)
    set_tooltip_text = lambda self, value: setattr(self, "tooltip", value)
    get_parent = lambda self: self.parent
    set_lines = lambda self, value: setattr(self, "lines", value)
    queue_draw = NOTHING
    update_property = lambda self, names, values: self.properties.update(zip(names, values))
    reset_property = lambda self, name: self.properties.pop(name, None)
    update_state = lambda self, names, values: self.states.update(zip(names, values))


def session(index, now):
    """A session with some odd values: a key that is missing, `null`, and a number in the place of a truth value"""
    truth = lambda percent: chosen.choice((True, True, True, 1)) if chance(percent) else chosen.choice((False, False, None, 0))
    row = {"id": f"s{index}", "state": chosen.choice(("working", "working", "idle", "idle", "waiting", "unknown", "blocked", "strange"))}
    for key, percent in (("pending", 30), ("unread", 40), ("alert", 12), ("questionAttention", 15), ("questionPending", 15), ("actionRequired", 20), ("actionAttention", 20),
                         ("discardResult", 20), ("pinned", 35), ("drawer", 25), ("muted", 25), ("remote", 25), ("openChoice", 10), ("manualUnread", 20), ("nativeAttention", 20),
                         ("retainedUnread", 20), ("processEnded", 20), ("failedAttention", 25), ("completionAttention", 20), ("inTerminal", 20), ("canFocus", 15), ("canResume", 15),
                         ("canOpen", 60), ("opensInKitty", 15), ("opensInRune", 15), ("inRune", 10), ("chat", 30), ("archived", 10), ("limitUnread", 10)):
        if chance(50):
            row[key] = truth(percent)
    if chance(92):
        row["title"] = chosen.choice(("Write the notes", "", " ", "Untitled session", "Two\n lines", "Größe 😀", "x" * 130, "A · B"))
    for key, percent, values in (
            ("lastOutcome", 45, ("stopped", "limit", "failed", "", None, "completed")), ("provider", 95, ("claude", "codex", "opencode", "pi", "mcode", "agy", "strange", None)),
            ("providerLabel", 90, ("Claude", "Codex", "OpenCode", "Pi", "")), ("surface", 60, ("cli", "desktop", "", None)), ("machineName", 40, ("Studio", "", None)),
            ("externalId", 60, ("0123-abcd", "", "two\nlines", None, 5, "x" * 90)), ("reason", 60, ("ASB cannot read this session.", "", "No data")),
            ("questionUnavailable", 40, ("Answer on the PC.", "", None)), ("reference", 60, ("asb:1/0123456789abcdef/codex/one", "", "two\nlines", None)),
            ("compactReference", 40, ("asb:0123/abcdefgh", None)), ("referenceUnavailable", 40, ("unknown-source", "not-ready", "strange", None)),
            ("cwd", 60, ("/home/person/work/notes", "/srv/data", "", None)), ("projectPath", 30, ("/home/person", "/x")), ("model", 30, ("small", None)),
            ("profile", 40, ("Personal", "")), ("pinIndex", 60, (0, 1, 2, -1)),
            ("workingSinceMs", 85, (now - 25_000, now - 5 * MINUTE, now - 60 * MINUTE, now - 3 * HOUR - 59_999, now + 5000, now - 26 * HOUR, 0, None)),
            ("updatedAtMs", 95, (now, now - 59_999, now - 60_000, now - 3 * HOUR, now - 30 * HOUR, now - 400 * 24 * HOUR, now + MINUTE, None)),
            ("limitResetsAtMs", 25, (now + 1, now + 59_000, now + 40 * MINUTE, now + 26 * HOUR, now, now - 1, 1e20, True, "soon", 0)),
            ("mutedUntilMs", 50, (now + 25 * MINUTE, now + 1500 * MINUTE, now, now - 1, now + 1, 0, None, 1.5, True)),
            ("drawerUntilMs", 50, (now + 432 * MINUTE, now + 30_000, now - MINUTE, 0, None))):
        if chance(percent):
            row[key] = chosen.choice(values)
    return row


def moment():
    """Times over the day, at the ends of a minute, near midnight, and near the ends of the summer time"""
    base = chosen.choice((NOW, NOW + 125 * MINUTE, 1_790_049_600_000, 1_793_511_000_000 + 3 * HOUR, 1_772_953_200_000))
    return base + chosen.choice((0, 1, 999, 30_000, 59_999, 60_000)) + chosen.randrange(8) * 15 * MINUTE


def collect(count, make):
    """The cases that 1.26.0 takes: an odd value can raise an exception there."""
    cases = []
    while len(cases) < count:
        try:
            cases.append(make(len(cases)))
        except (AttributeError, KeyError, IndexError, TypeError, ValueError, OverflowError):
            pass
    return cases


def text_case(index, row=None, now=None):
    now = now or moment()
    row = row or session(index, now)
    clock[0] = now
    window, card, view = object.__new__(Window), Widget(), chosen.choice(("comfortable", "compact"))
    if chance(3):
        row.update(id=SCOPE["MORE_ID"], asbMore=chosen.randrange(200), asbLimit=120)
    window.view = card.asb_view = view
    window.update_discard_dot = window.ensure_card_part = window.update_indicator = window.update_card_actions = NOTHING
    window.drawer_view, window.background_counts = False, False
    window.opening, window.open_errors = {row["id"]} if chance(20) else set(), {row["id"]: "No answer."} if chance(20) else {}
    card.asb_thread, card.asb_time_signature = row, None
    parts = {name: Widget() for name in ("title_label", "state_label", "mute_glyph", "mute_box", "mute_time", "drawer_box", "drawer_time", "limit_clock", "where_label")}
    parts.update({"age_label": Widget()} if view == "comfortable" else {"working_time": Widget()})
    for name, part in parts.items():
        setattr(card, "asb_" + name, part)
    window.update_row_text(card, now)
    result = {"now": now, "row": row, "view": view, "opening": bool(window.opening), "error": window.open_errors.get(row["id"], ""),
              "name": card.properties["LABEL"], "limited": getattr(card, "asb_limited", False), "duration": card.asb_duration, "times": card.asb_time_signature,
              **{name: part.label for name, part in parts.items() if part.label}}
    result["shown"] = sorted(name for name, part in parts.items() if part.visible)
    if row["id"] != SCOPE["MORE_ID"]:
        result.update(description=card.properties["DESCRIPTION"], busy=card.states["BUSY"])
    return result


def panel_row(parent, *parts):
    return Widget(parent, **{f"asb_{part}": Widget() for part in ("icon", "label", "caption", *parts)})


def panel_case(index):
    """A panel that opens, and then shows another state of its session"""
    now = moment()
    window, page = object.__new__(Window), Widget()
    others = [{"id": f"pin{number}", "pinned": True, "pinIndex": number} for number in range(chosen.randrange(3))]
    panel = Widget(asb_signature=None, asb_controls=None, asb_rows=None, asb_copy_values=None, asb_copied=None, asb_copy_error="", asb_copy_timer=None,
                   asb_time_slot=chosen.choice(("mute", "drawer")), asb_title=Widget(), asb_background=Widget(), asb_error=Widget(),
                   asb_open=panel_row(page), asb_cli=panel_row(page), asb_mute_tag=Widget(), asb_drawer_tag=Widget(), asb_mute_words=None, asb_mute_dots=None,
                   asb_drawer_words=None, asb_drawer_dots=None, asb_pages=Widget(get_visible_child_name=lambda: "times"))
    panel.asb_actions = {slot: panel_row(page) for slot in dict.fromkeys(slot for slot, _icon in SCOPE["ROW_PANEL_SLOTS"].values())}
    panel.asb_copies = {kind: panel_row(page, "hint") for kind in SCOPE["COPY_KINDS"]}
    panel.asb_times = {choice: panel_row(page) for choice in SCOPE["MUTE_CHOICES"]}
    page.insert_child_after, page.remove = NOTHING, NOTHING
    window.update_mute_tag = NOTHING
    steps, row = [], session(index, now)
    for _step in range(3):
        if steps:
            now += chosen.choice((0, 0, 1000, MINUTE, 30 * MINUTE))
            other = session(index, now)
            row = {**row, **{key: other[key] for key in chosen.sample(sorted(other), chosen.choice((0, 1, 3, len(other))))}}
        panel.asb_identity, clock[0] = row["id"], now
        window.mute_for, window.drawer_for, window.copy_kind = (chosen.choice(SCOPE[name]) for name in ("MUTE_CHOICES", "DRAWER_CHOICES", "COPY_KINDS"))
        window.session_actions, window.opening = {row["id"]} if chance(25) else set(), {row["id"]} if chance(15) else set()
        window.open_errors = {row["id"]: "No answer."} if chance(20) else {}
        window.drawer_view, window.background_counts = chance(20), chance(50)
        rows = [*others, row]
        chosen.shuffle(rows)
        window.visible_rows = lambda: rows
        if chance(30) and panel.asb_copy_values:
            panel.asb_copied, panel.asb_copy_error = chosen.choice(((None, "Cannot copy the name: No clipboard"), ("name", ""), ("absolute", "")))
        ends = []
        window.show_mute_times = lambda _panel, is_shown: ends.append(is_shown)
        before = {"now": now, "row": row, "rows": [one["id"] for one in rows], "muteFor": window.mute_for, "drawerFor": window.drawer_for, "copyKind": window.copy_kind,
                  "slot": panel.asb_time_slot, "pending": bool(window.session_actions), "opening": bool(window.opening), "error": window.open_errors.get(row["id"], ""),
                  "copied": panel.asb_copied, "copyError": panel.asb_copy_error, "drawerView": window.drawer_view, "counts": window.background_counts}
        old = panel.asb_signature
        window.update_row_panel(panel, row)
        line = lambda button: [button.asb_label.label, button.properties.get("LABEL"), button.asb_icon.icon, button.asb_caption.label, button.tooltip,
                               button.properties.get("DESCRIPTION"), button.visible, button.sensitive, " ".join(sorted(button.classes)), button.states["BUSY"], button.states["DISABLED"]]
        steps.append({**before, "changed": panel.asb_signature is not old, "title": panel.asb_title.label, "titleTip": panel.asb_title.tooltip, "name": panel.properties["LABEL"],
                      "background": panel.asb_background.label, "shownError": panel.asb_error.label, "open": line(panel.asb_open),
                      "actions": {slot: line(button) for slot, button in panel.asb_actions.items()},
                      "copies": {kind: [*line(button), button.asb_hint.visible, button.asb_tip, button.asb_caption.lines] for kind, button in panel.asb_copies.items()},
                      "tags": [panel.asb_mute_tag.visible, panel.asb_drawer_tag.visible, panel.asb_drawer_tag.tooltip],
                      "time": [choice for choice, button in panel.asb_times.items() if button.states["CHECKED"]], "back": bool(ends)})
    return steps


# The keys

KEYS = ("Up", "Down", "Left", "Right", "Home", "End", "space", "Return", "KP_Enter", "Menu", "F10", "Tab", "ISO_Left_Tab", "Escape", "Page_Down", *"rmdpcRMDPCaux")
MASKS = [getattr(Gdk.ModifierType, name + "_MASK") for name in ("SHIFT", "LOCK", "CONTROL", "ALT", "SUPER", "META")]
MODIFIERS = [sum((int(mask) for place, mask in enumerate(MASKS) if number >> place & 1), 0) for number in range(64)]
ALL_ACTIONS = {"id": "one", "state": "working", "canOpen": True, "pinned": False, "reference": "asb:1/0123456789abcdef/codex/one", "title": "One"}


def pressed(call, log):
    """What each key does with each group of modifiers: the calls, and if the key is used up"""
    result = {}
    for name in KEYS:
        words = []
        for modifiers in MODIFIERS:
            del log[:]
            is_taken = call(Gdk.keyval_from_name(name), Gdk.ModifierType(modifiers))
            assert bool(is_taken) or not log
            words.append(" ".join([*log, "taken"] if is_taken else log))
        result[name] = words
    return result


def card_keys():
    log, window = [], object.__new__(Window)
    clock[0] = NOW
    window.focus_widgets, window.session_actions, window.closed = {"one": SimpleNamespace(asb_thread=ALL_ACTIONS)}, set(), False
    window.context_menu, window.copy_kind = None, "name"
    window.set_focus_visible = NOTHING
    window.copy_reference = lambda *_args: log.append("copy")
    window.activate_action = lambda name, _identity: log.append(name)
    return pressed(lambda key, modifiers: window.card_key(key, modifiers, "one"), log)


def row_keys():
    result = {}
    for focus_name in ("card", "refused", "read", "pin", "copy", "mute", "drawer"):
        for has_panel in (False, True):
            log, window = [], object.__new__(Window)
            card = SimpleNamespace(get_activatable=lambda: focus_name != "refused", grab_focus=NOTHING)
            focus = card if focus_name in ("card", "refused") else SimpleNamespace(asb_card_action=focus_name, asb_card=card, asb_action="win.x", get_sensitive=lambda: True,
                                                                                activate=lambda: log.append("press"))
            window.context_menu = SimpleNamespace(get_visible=lambda: True) if has_panel else None
            window.get_focus, window.card_key, window.capacity = lambda: focus, lambda *_args: False, 10
            window.row_order, places = [f"s{number}" for number in range(100)], []
            window.card_for = lambda identity: (places.append(identity), card)[1]
            window.reveal_row = lambda identity: log.append(f"move {int(identity[1:]) - 50}")
            window.step_drawer_for = window.step_mute_for = lambda _card, step: log.append(f"choice {step}")
            window.step_copy_kind = lambda step: log.append(f"choice {step}")
            window.open_row, window.show_context = lambda *_args: log.append("refuse"), lambda _card: log.append("panel")
            result[f"{focus_name}{' panel' if has_panel else ''}"] = pressed(lambda key, modifiers: window.row_key(None, key, 0, modifiers, "s50"), log)
    return result


def panel_keys():
    result = {}
    for page in ("main", "times"):
        for focus_name in ("mute", "read"):
            log, window = [], object.__new__(Window)
            button = lambda name: Widget(grab_focus=lambda: log.append(f"focus {name}"))
            rows = {name: button(name) for name in ("read", "mute", "drawer")}
            panel = SimpleNamespace(asb_identity="one", asb_actions=rows, asb_pages=SimpleNamespace(get_visible_child_name=lambda: page), asb_copies={}, asb_open=button("open"),
                                    asb_cli=button("cli"), asb_messages=button("messages"), asb_times_back=button("back"), asb_times={"1h": rows["mute"], "8h": rows["read"]})
            window.focus_widgets, window.card_key, window.get_focus = {"one": Widget()}, lambda *_args: False, lambda: rows[focus_name]
            window.step_drawer_for = window.step_mute_for = lambda _card, step: log.append(f"time {step}")
            window.show_mute_times = lambda _panel, _is_shown: log.append("back")
            controller = SimpleNamespace(get_widget=lambda: panel)
            words = pressed(lambda key, modifiers: window.panel_key(controller, key, 0, modifiers), log)
            following = {"main": {"read": ("focus mute", "focus messages"), "mute": ("focus drawer", "focus read")},
                         "times": {"read": ("focus back", "focus mute"), "mute": ("focus read", "focus back")}}[page][focus_name]
            names = {f"{following[0]} taken": "next taken", f"{following[1]} taken": "last taken"}
            result[f"{page} {focus_name}"] = {key: [names.get(word, word) for word in line] for key, line in words.items()}
    return result


# The requests

ACTIONS = ("mark-read", "mark-unread", "mute", "unmute", "pin", "unpin", "pin-up", "pin-down", "drawer-in", "drawer-out", "discard-result", "keep-result")
IDENTITIES = ("one", "a/b", "50%", "two words", "Größe 😀", "a?b=c&d#e", "~x_y.z-", "live:one", "../up")


def sent_requests():
    sent = []
    SCOPE["request_async"] = lambda _base, route, _finished, _idle, method, body: sent.append([method, route, body if not isinstance(body, bytes) else json.loads(body)])
    results = []
    for identity in IDENTITIES:
        for name in ACTIONS:
            for state in ("idle", "working"):
                window = object.__new__(Window)
                rows = [{"id": "first", "pinned": True, "pinIndex": 0}, {"id": identity, "pinned": True, "pinIndex": 1, "state": state}, {"id": "last", "pinned": True, "pinIndex": 2}]
                rows = chosen.choice((rows, rows[1:], rows[:2]))
                window.visible_rows, window.closed, window.focus_widgets, window.row_cache = lambda: rows, False, {}, {}
                window.mute_for, window.drawer_for = chosen.choice(SCOPE["MUTE_CHOICES"]), chosen.choice(SCOPE["DRAWER_CHOICES"])
                window.session_actions, window.focus_key, window.get_focus, window.sync_row_panel = set(), NOTHING, NOTHING, NOTHING
                window.card_for = lambda _identity: SimpleNamespace(asb_thread=rows[1])
                rows[1], own = {**rows[1]}, next(row for row in rows if row["id"] == identity)
                window.card_for = lambda _identity: SimpleNamespace(asb_thread=own)
                window.base, window.row_order = "", [row["id"] for row in rows]
                del sent[:]
                window.row_action(None, SimpleNamespace(get_string=lambda: identity), name)
                results.append({"identity": identity, "name": name, "state": state, "rows": rows, "muteFor": window.mute_for, "drawerFor": window.drawer_for, "sent": sent[:]})
    return results


ANSWER_KEYS = {"id", "state", "unread", "pending", "title", "pinned", "pinIndex", "alert", "questionAttention"}


def answer_case(index):
    """The session list after the answer of an action, and the rows that the cards had before it: 1.26.0 has the same objects in both lists."""
    answers = []
    SCOPE["request_async"] = lambda _base, _route, finished, *_args: answers.append(finished)
    window, rows = object.__new__(Window), [{key: value for key, value in session(number, NOW).items() if key in ANSWER_KEYS} for number in range(chosen.choice((1, 3, 5)))]
    before = copy.deepcopy(rows)
    window.dashboard, shown = {"threads": rows, "other": 1}, [*rows]
    name, row = chosen.choice(("mark-read", "pin", "mute")), chosen.choice(rows)
    origin = SimpleNamespace(asb_thread=row, asb_read_generation=0, asb_view="compact", asb_last_read_at=None) if chance(80) else None
    window.closed, window.session_actions, window.open_errors, window.mute_for = False, set(), {}, "1h"
    window.focus_widgets = window.row_cache = {row["id"]: origin} if origin else {}
    window.focus_key, window.get_focus, window.base, window.row_order = NOTHING, NOTHING, "", [one["id"] for one in rows]
    window.sync_row_panel = window.update_card_actions = window.update_open_state = window.cancel_card_copy = window.render = window.refresh = NOTHING
    window.session_action(row["id"], name)
    if origin and chance(30):
        # Another state came while the request was under way.
        origin.asb_thread = {**row, "unread": not row.get("unread"), "pending": not row.get("pending")}
    changed = origin.asb_thread if origin else None
    reply = {}
    if chance(70):
        reply["thread"] = chosen.choice(({**row, "unread": False}, {**row, "title": "New"}, {}, None))
    if chance(50):
        reply["pinnedOrder"] = chosen.sample([*(one["id"] for one in rows), "gone"], chosen.randrange(len(rows) + 1))
    sent = copy.deepcopy(reply)
    answers[0](reply, None)
    attention = origin is None or name != "mark-read" or SCOPE["attention_signature"](changed) == SCOPE["attention_signature"](row)
    return {"rows": before, "identity": row["id"], "reply": sent, "takes": attention, "after": window.dashboard["threads"], "shown": shown}


def list_case(index):
    """Lists and answers after each other: 1.26.0 renders a new list only when it differs from the rows that the cards had, also in their pins."""
    answers, renders, steps = [], [], []
    SCOPE["request_async"] = lambda _base, _route, finished, *_args: answers.append(finished)
    window, count = object.__new__(Window), chosen.choice((1, 2, 3))
    engine = [{"id": f"s{number}", "state": "idle", "pinned": False, "pinIndex": -1} for number in range(count)]
    window.closed = window.refresh_queued = window.refresh_force_queued = window.snapshot_pending = False
    window.dashboard = window.signature = window.dashboard_etag = window.chat = window.loading_line = window.preferences_window = window.sources_revision = None
    window.filter_model, window.profiles, window.heap_trim, window.refresh_interval_ms, window.timer = [], set(), 1, 0, None
    window.session_actions, window.open_errors, window.mute_for, window.focus_widgets, window.row_cache, window.base = set(), {}, "1h", {}, {}, ""
    for name in ("report_ui", "sync_unread_setting", "set_notice", "play_messages", "update_clock", "sync_row_panel", "refresh", "focus_key", "get_focus"):
        setattr(window, name, NOTHING)
    window.render = lambda **_options: renders.append(1)
    SCOPE["add_first_cards_watch"] = NOTHING
    def pin(rows, order):
        for row in rows:
            row["pinned"], row["pinIndex"] = row["id"] in order, order.index(row["id"]) if row["id"] in order else -1
    for number in range(8):
        kind = "list" if not number else chosen.choice(("list", "list", "lost", "title", "pin", "pin", "thread", "both"))
        del renders[:]
        if kind in ("list", "lost", "title"):
            if kind == "lost":
                # Another device changed the pins back.
                pin(engine, chosen.sample([row["id"] for row in engine], chosen.randrange(count + 1)))
            elif kind == "title":
                chosen.choice(engine)["title"] = f"New {number}"
            step = {"threads": copy.deepcopy(engine)}
            window.apply_dashboard(copy.deepcopy(step), None)
        else:
            row, reply = chosen.choice(engine), {}
            if kind != "pin":
                row["title"] = f"New {number}"
            if kind != "thread":
                pin(engine, chosen.sample([row["id"] for row in engine], chosen.randrange(count + 1)))
                reply["pinnedOrder"] = [row["id"] for row in sorted(engine, key=lambda row: row["pinIndex"]) if row["pinned"]]
            if kind != "pin":
                reply["thread"] = copy.deepcopy(row)
            step = {"identity": row["id"], "reply": copy.deepcopy(reply)}
            window.session_action(row["id"], "keep-result")
            answers.pop()(reply, None)
        steps.append({**step, "renders": len(renders), "after": copy.deepcopy(window.dashboard["threads"]), "shown": copy.deepcopy(window.signature)})
    return steps


def open_case(index):
    sent = []
    SCOPE["request_async"] = lambda _base, route, _finished, _idle, method, body: sent.append([method, route, body and json.loads(body)])
    window, row, via = object.__new__(Window), session(index, NOW), chosen.choice((None, None, "cli", "rune"))
    entry = SimpleNamespace(grab_focus=lambda: sent.append("chat"))
    window.card_pointer, window.opening, window.session_actions, window.open_errors, window.base = None, set(), set(), {}, ""
    window.dismiss_no_open_toast = window.sync_row_panel = window.update_open_state = NOTHING
    window.chat = SimpleNamespace(row=row, entry=entry)
    window.show_no_open_toast = lambda _row: sent.append("refused")
    window.open_row(None, SimpleNamespace(asb_thread=row), via)
    return {"row": row, "via": via, "sent": sent}


class WaylandDisplay:
    def __init__(self, token):
        self.__gtype__ = SimpleNamespace(name="GdkWaylandDisplay")
        self.get_app_launch_context = lambda: SimpleNamespace(get_startup_notify_id=lambda *_args: token)


def drop_cases():
    results = []
    for value in ("asb-pin:one", "asb-pin:", "one", "", "asb-pin:asb-pin:one", " asb-pin:one", "asb-pin:two"):
        for y, height in ((0, 68), (33.9, 68), (34, 68), (34, 69), (34.5, 69), (68, 68), (0, 0)):
            window = object.__new__(Window)
            window.dashboard = {"threads": [{"id": "one", "pinned": True}, {"id": "two", "pinned": True}]}
            window.drag_identity, window.focus_widgets, sent = "one", {"two": SimpleNamespace(get_height=lambda: height)}, []
            window.session_action = lambda source, action, body: sent.append([source, action, body])
            window.pin_drop(None, value, 0, y, "two")
            results.append({"value": value, "y": y, "height": height, "sent": sent})
    return results


texts = collect(700, text_case)
minute_rows = [session(number, NOW) for number in range(6)]
for second in range(0, 61, 3):
    for row in minute_rows:
        try:
            texts.append(text_case(0, dict(row), NOW + 37 * MINUTE + second * 1000))
        except (AttributeError, KeyError, IndexError, TypeError, ValueError, OverflowError):
            pass
tokens = [[via, token, (lambda body: body and json.loads(body))(SCOPE["activation_body"](token is not None and WaylandDisplay(token), via))]
          for via in (None, "resume", "cli", "rune") for token in (None, "", "abc", "a b", "x" * 256, "x" * 257, "tok\nen", "é")]


def end_case(index):
    """The end times of the list, and the wait for the next change"""
    window, slot, waits = object.__new__(Window), chosen.choice(("mute", "drawer")), []
    clock[0] = moment() + chosen.choice((0, 0.25, 0.75))
    SCOPE["GLib"].timeout_add = lambda wait, *_args: waits.append(wait)
    panel = SimpleNamespace(asb_end_timer=None, asb_time_slot=slot, asb_pages=SimpleNamespace(get_visible_child_name=lambda: "times"),
                            asb_times={choice: Widget(asb_end=Widget(get_label=lambda: None)) for choice in SCOPE["MUTE_CHOICES"]})
    window.update_mute_ends(panel)
    return {"now": clock[0], "slot": slot, "ends": [button.asb_end.label for button in panel.asb_times.values()], "wait": waits[0]}


print(json.dumps({"texts": texts, "panels": collect(250, panel_case), "modifiers": MODIFIERS, "cardKeys": card_keys(), "rowKeys": row_keys(), "panelKeys": panel_keys(),
                  "requests": sent_requests(), "answers": collect(200, answer_case), "opens": collect(300, open_case), "tokens": tokens, "drops": drop_cases(), "ends": collect(200, end_case),
                  "lists": collect(60, list_case)},
                 ensure_ascii=False, separators=(",", ":")))
