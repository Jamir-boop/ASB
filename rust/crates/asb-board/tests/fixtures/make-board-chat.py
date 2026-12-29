#!/usr/bin/env python3
"""Makes board-chat.json: what the chat pane of the baseline board does in programs of steps, with its real widgets, a made-up engine, and a clock of its own.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-chat.py > board-chat.json
More made-up programs: `make-board-chat.py <first seed> <count>`. `make-board-chat.py <part of a name>` makes only these scenes.
The Rust test `chat_programs` reads the steps and does the same. Another file: `ASB_BOARD_CHAT=<file>`.

A step is a list of actions. After it, the program waits until nothing runs, and takes the state. Then the clock of the timers goes on by STEP_MS, and it takes
the state again. A state has the requests, one line with the values of the pane (`kept` has the old place of each block, or `n` for a new one), and a line for
each widget. A scene also has a hash of the picture. A made-up program has only a hash of the lines of the widgets: `ASB_CHAT_LINES=1` keeps them."""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import random
import re
import sys
import threading
import time
from pathlib import Path

ARGUMENTS, sys.argv = sys.argv[1:], [sys.argv[0], "(no scene)"]
SPEC = importlib.util.spec_from_file_location("window_scenes", Path(__file__).with_name("make-board-window-scenes.py"))
scenes = importlib.util.module_from_spec(SPEC)
with contextlib.redirect_stdout(io.StringIO()):
    SPEC.loader.exec_module(scenes)
asb, GLib, Gtk, Adw, NOW, run_idle_work = scenes.asb, scenes.GLib, scenes.Gtk, scenes.Adw, scenes.NOW, scenes.run_idle_work

# The times of the pane are 1,000, 2,000, and 5,000 ms. None of them ends in the first second after a step, so a slow run of the Rust test gives the same.
STEP_MS = 3000
ROW_ID = "m:studio:one"
ROUTE = "/api/threads/" + asb.quote(ROW_ID, safe="")
# The requests of the session that can wait in the engine
ACTIONS = ("message", "answer", "chat")
# The overlay scrollbars fade in real time.
PROVIDER = Gtk.CssProvider()
PROVIDER.load_from_string(".asb-chat scrollbar { opacity: 0; }")
Gtk.StyleContext.add_provider_for_display(scenes.Gdk.Display.get_default(), PROVIDER, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1)


class Timers:
    """GLib with timers that end only in `jump`"""

    def __init__(self):
        self.now, self.number, self.waiting = 0, 10**9, {}
        self.measures = None

    def __getattr__(self, name):
        return getattr(GLib, name)

    def timeout_add(self, milliseconds, work, *arguments):
        self.number += 1
        self.waiting[self.number] = self.now + milliseconds, milliseconds, lambda: work(*arguments)
        return self.number

    def timeout_add_seconds(self, seconds, work, *arguments):
        return self.timeout_add(seconds * 1000, work, *arguments)

    def source_remove(self, number):
        return bool(self.waiting.pop(number, None)) or GLib.source_remove(number)

    def idle_add(self, work, *arguments, **options):
        name = getattr(work, "__qualname__", "")
        if self.measures is not None and name.endswith(".measured"):
            self.measures.append(work)
            return 0
        if name != "RemoteChat.render.<locals>.fill":
            return GLib.idle_add(work, *arguments, **options)

        # The pane builds one block in each idle step. A frame between two steps can move the list or end the pin and the dot, and the speed of the PC decides
        # if one comes. So all steps run with no frame between them, as they do on a fast PC. The same for the measure of each long tool text of these blocks.
        def fill():
            self.measures = []
            while work():
                pass
            measures, self.measures = self.measures, None
            for measure in measures:
                measure()
            return False
        return GLib.idle_add(fill)

    def jump(self):
        self.now += STEP_MS
        for number in sorted(self.waiting, key=lambda number: (self.waiting[number][0], number)):
            end, milliseconds, work = self.waiting.get(number, (self.now + 1, 0, None))
            if end > self.now:
                continue
            if work() and number in self.waiting:
                self.waiting[number] = self.now + milliseconds, milliseconds, work
            else:
                self.waiting.pop(number, None)


TIMERS = asb.GLib = Timers()


class Replies(dict):
    """The replies of the engine: `chat`, `older`, `message`, and `answer` of the session can wait, and status 0 closes the connection."""

    def __init__(self, engine):
        super().__init__()
        self.engine, self.held, self.waiting, self.lock = engine, set(), {}, threading.Condition()

    def get(self, route, default=None):
        action = route.rsplit("/", 1)[1] if route.startswith(ROUTE + "/") else None
        if action == "chat":
            last = next(line for line in reversed(self.engine.requests) if line.startswith(f"GET {route}?"))
            if "&before=" in last:
                route += "?before"
        if action:
            with self.lock:
                self.waiting[action] = self.waiting.get(action, 0) + 1
                self.lock.wait_for(lambda: action not in self.held)
                self.waiting[action] -= 1
        reply = super().get(route, default)
        if reply[0] == 0:
            raise ConnectionError
        return reply

    def hold(self, action, is_held):
        with self.lock:
            (self.held.add if is_held else self.held.discard)(action)
            self.lock.notify_all()


def make_frame_due():
    """The next change of the window gets its layout at once, before the idle work."""
    time.sleep(.04)


def wait_until(is_done):
    # GTK needs more than 30 s for one layout of a message with a word of some thousand characters in a narrow pane.
    limit = time.monotonic() + 300
    tick = GLib.timeout_add(5, lambda: True)
    while not is_done():
        assert time.monotonic() < limit, "the condition did not become true"
        GLib.MainContext.default().iteration(True)
    GLib.source_remove(tick)


def frames(window, count):
    left = [count]

    def tick(*_arguments):
        left[0] -= 1
        if left[0] > 0:
            window.queue_draw()
        return left[0] > 0
    window.add_tick_callback(tick)
    wait_until(lambda: left[0] <= 0)


def short(text):
    return text if len(text) <= 60 else f"{len(text)}:{hashlib.sha256(text.encode()).hexdigest()[:16]}"


number = lambda value: f"{value:.2f}"
children = lambda widget: [child for child in widget]
COLORS = [None, scenes.CUSTOM, {**scenes.CUSTOM, "background": "#101418", "divider": "#2c343c"}]


def descendants(widget, css_class):
    found = [widget] if css_class in widget.get_css_classes() else []
    for child in widget:
        found += descendants(child, css_class)
    return found


def without_hidden_places(lines):
    """A hidden widget keeps the place of its last layout, and this can be a layout that only one of the two boards had time for."""
    result, hidden_depth = [], None
    for line in lines:
        words = line.split(" ", 4)
        if words[1] != "+":
            depth = int(words[0])
            if hidden_depth is None or depth <= hidden_depth:
                hidden_depth = depth if " visible=0" in line else None
            if hidden_depth is not None:
                line = line.replace(words[3], "hidden", 1)
        result.append(line)
    return result


class Program:
    def __init__(self, name, row, size, has_picture):
        self.name, self.row, self.size, self.has_picture = name, dict(row), size, has_picture
        self.has_digest = not has_picture and "ASB_CHAT_LINES" not in os.environ
        self.first_row = dict(row)
        self.steps, self.states, self.blocks, self.cards, self.message_ids = [], [], [], [], {}
        # The replies that wait for longer than a step, and the reads of closed panes that wait
        self.held, self.old_reads = set(), 0
        self.scene = scenes.Scene(name)
        self.engine = self.scene.engine
        self.engine.server.handle_error = lambda *_arguments: None
        self.engine.replies = Replies(self.engine)
        self.say_row()
        self.scene.open()
        self.window = self.scene.window
        # The pointer of the display can be over the pane.
        self.window.set_can_target(False)
        self.window.set_default_size(*size)
        wait_until(lambda: self.window.get_width() == size[0] and self.window.card_for(ROW_ID) and self.scene.is_idle())
        self.engine.requests.clear()

    chat = property(lambda self: self.window.chat)

    def say_row(self, is_there=True):
        self.engine.say("/api/dashboard", scenes.dashboard(threads=[self.row] if is_there else []))

    def is_quiet(self):
        chat, replies = self.chat, self.engine.replies
        waiting = lambda action: replies.waiting.get(action, 0) if action in replies.held else 0
        sending = [item for items in self.window.chat_outboxes.values() for item in items if item["delivery"] == "sending"]
        answers = [card for card in chat.request_cards.values() if card.status == "sending"] if chat else []
        reads = self.old_reads + (1 if chat and chat.loading else 0)
        return (self.scene.is_idle() and not (chat and chat.fill_idle) and reads == waiting("chat") and len(sending) == waiting("message")
                and (len(answers) <= waiting("answer")))

    def draw(self):
        wait_until(self.is_quiet)
        if self.window.get_mapped():
            frames(self.window, 3)
        run_idle_work()
        wait_until(self.is_quiet)

    def tool_buttons(self, kind):
        """The buttons of the tool runs or of the long tool texts"""
        return [button for button in descendants(self.chat.blocks, "flat") if isinstance(button, Gtk.ToggleButton) and (button.get_size_request()[1] == 48) == (kind == "run")] if self.chat else []

    def quiet(self):
        self.draw()
        # A long tool text gets its button at an idle after its map: before or after its first layout. So each text maps again after the layout.
        details = [button.get_prev_sibling() for button in self.tool_buttons("detail")]
        for detail in details:
            if detail.get_mapped():
                detail.set_child_visible(False)
                detail.set_child_visible(True)
        if details:
            self.draw()
        # The tick of the board reads the list.
        if self.window.timer:
            TIMERS.source_remove(self.window.timer)
            self.window.timer = None

    def requests(self):
        lines = []
        for line in self.engine.requests:
            start, body = line.split(" [", 1)[0], line.split("] ", 1)[1]
            if " /api/threads/" in start:
                lines.append(re.sub(r'(?<="messageId": ")[0-9a-f]{32}', lambda found: str(self.message_ids.setdefault(found[0], len(self.message_ids))), f"{start} {body}"))
        self.engine.requests.clear()
        return sorted(lines)

    def pane_state(self):
        chat, drafts = self.chat, {name: short(text) for name, text in sorted(self.window.chat_drafts.items())}
        if chat is None:
            self.blocks = self.cards = []
            return {"drafts": drafts}
        blocks, cards = children(chat.blocks), list(chat.request_cards.values())
        kept = lambda old, new: [old.index(item) if item in old else "n" for item in new]
        adjustment, poll = chat.adjustment, TIMERS.waiting.get(chat.poll)
        state = {
            "drafts": drafts, "loading": chat.loading, "queued": chat.queued, "active": chat.active, "poll": poll and poll[1], "afterSend": bool(chat.after_send),
            "pinned": chat.pinned, "newReply": chat.new_reply, "anchor": chat.anchor is not None, "jump": chat.jump_request, "stale": chat.stale,
            "sendOnly": chat.send_only, "cursor": chat.cursor, "more": chat.more, "latest": None if chat.latest is None else len(chat.latest), "prefix": len(chat.prefix),
            "entries": len(chat.thread_entries), "built": [chat.thread_lo, chat.thread_hi + 1], "kept": kept(self.blocks, blocks),
            "scroll": [number(value) for value in (adjustment.get_value(), adjustment.get_page_size(), adjustment.get_upper())],
            "draft": short(chat.buffer.props.text), "preedit": chat.preedit, "sent": [[short(item["text"]), item["delivery"], item.get("reason")] for item in chat.pending],
            "keptCards": kept(self.cards, cards), "cards": [
                [key, card.status, card.server_text, *((card.armed,) if isinstance(card, asb.ChatApprovalCard) else (card.selected, card.other))]
                for key, card in chat.request_cards.items()]}
        self.blocks, self.cards = blocks, cards
        return state

    def hold(self):
        """A reply can come before or after the next layout. So the replies wait until the pane had its layout."""
        for action in ACTIONS:
            self.engine.replies.hold(action, True)

    def settle(self):
        self.quiet()
        for action in ACTIONS:
            if action not in self.held:
                if action == "chat":
                    self.old_reads = 0
                has_waiting = self.engine.replies.waiting.get(action, 0) > 0
                make_frame_due()
                self.engine.replies.hold(action, False)
                if has_waiting:
                    self.quiet()

    def take(self, has_picture):
        lines = [*self.requests(), json.dumps(self.pane_state(), ensure_ascii=False, separators=(",", ":"))]
        if self.chat:
            focus = self.window.get_focus()
            lines.append(f"focus {focus.get_css_name() if focus else '-'}")
            tree = without_hidden_places(scenes.tree(self.chat))
            lines += [hashlib.sha256("\n".join(tree).encode()).hexdigest()[:16]] if self.has_digest else tree
            if has_picture:
                lines.append(f"picture {scenes.picture(self.chat)}")
        self.states.append(lines)

    def step(self, *actions):
        self.hold()
        make_frame_due()
        for action in actions:
            self.act(*action)
        self.steps.append([list(action) for action in actions])
        self.settle()
        self.take(self.has_picture)
        self.hold()
        make_frame_due()
        TIMERS.jump()
        self.settle()
        self.take(self.has_picture)

    def act(self, name, *arguments):
        if name in ("row", "gone", "reply", "hold", "release", "size", "hide", "show", "open", "colors", "close", "scheme", "scale", "settle"):
            getattr(self, f"act_{name}")(*arguments)
        elif self.chat:
            getattr(self, f"act_{name}")(*arguments)

    # What the engine and the window do

    def act_row(self, fields):
        self.row.update(fields)
        self.say_row()
        self.window.refresh()

    def act_gone(self):
        self.say_row(False)
        self.window.refresh()

    def act_reply(self, action, status, body):
        self.engine.say(f"{ROUTE}/chat?before" if action == "older" else f"{ROUTE}/{action}", body, status)

    def act_hold(self, action):
        self.held.add(action)

    def act_release(self, action):
        self.held.discard(action)

    def act_settle(self):
        """Ends the work of the actions before it, also the replies."""
        self.settle()
        self.hold()

    def act_size(self, width, height):
        self.window.set_default_size(width, height)
        # The window can be wider, because its parts need their room.
        if self.window.get_mapped():
            frames(self.window, 6)

    def act_hide(self):
        self.window.set_visible(False)

    def act_show(self):
        self.window.present()

    def act_open(self):
        card = self.window.card_for(ROW_ID)
        if card:
            self.window.open_row(None, card)

    def act_close(self):
        if self.chat:
            self.old_reads += self.chat.loading
            self.window.close_chat()

    def act_colors(self, index):
        self.window.set_palette(COLORS[index])

    def act_scheme(self, is_dark):
        scenes.STYLE.set_color_scheme(Adw.ColorScheme.FORCE_DARK if is_dark else Adw.ColorScheme.FORCE_LIGHT)

    def act_scale(self, scale):
        Gtk.Settings.get_default().set_property("gtk-xft-dpi", int(96 * 1024 * scale))

    # What the user does in the pane

    def act_update(self, fields):
        """The session changes with no new list."""
        self.chat.update_row({**self.chat.row, **fields})

    def act_fetch(self):
        self.chat.fetch()

    def act_set(self, text):
        self.chat.buffer.set_text(text)

    def act_insert(self, text):
        self.chat.buffer.insert_at_cursor(text)

    def act_preedit(self, text):
        self.chat.entry.emit("preedit-changed", text)

    def act_key(self, name, has_shift=False):
        self.chat.entry_key(None, getattr(asb.Gdk, f"KEY_{name}"), 0, asb.Gdk.ModifierType(1 if has_shift else 0))

    def act_click(self, name):
        button = {"send": self.chat.send_button, "retry": self.chat.retry_button, "edit": self.chat.edit_button, "dismiss": self.chat.dismiss_button,
                  "older": self.chat.older, "jump": self.chat.jump_button}[name]
        if button.get_sensitive() and button.get_visible():
            button.emit("clicked")

    def card(self, index):
        cards = list(self.chat.request_cards.values())
        return cards[index] if index < len(cards) else None

    def act_choose(self, card, question, option):
        self.card(card).buttons[question][option].activate()

    def act_other(self, card, question, text):
        self.card(card).entries[question].set_text(text)

    def act_enter(self, card, question):
        self.card(card).entries[question].emit("activate")

    def act_send(self, card):
        self.card(card).send_button.emit("clicked")

    def act_note(self, card, text):
        self.card(card).entry.set_text(text)

    def act_decide(self, card, index):
        self.card(card).buttons[index].emit("clicked")

    def act_scroll(self, value):
        """A place from the start, or with a negative value from the end"""
        adjustment = self.chat.adjustment
        adjustment.set_value(value if value >= 0 else adjustment.get_upper() - adjustment.get_page_size() + value + 1)

    def act_toggle(self, css_class, index):
        """The button of a long code block, of a tool run, or of a long tool text"""
        buttons = descendants(self.chat.blocks, "chat-code-toggle") if css_class == "code" else self.tool_buttons(css_class)
        if buttons:
            button = buttons[index % len(buttons)]
            button.emit("clicked") if css_class == "code" else button.set_active(not button.get_active())

    def end(self):
        self.held.clear()
        self.act_close()
        self.settle()
        self.window.present()
        self.act_scheme(True)
        self.act_scale(1)
        self.scene.close()
        TIMERS.waiting.clear()
        return {"name": self.name, "size": self.size, "row": self.first_row, "hasPicture": self.has_picture, "hasDigest": self.has_digest, "steps": self.steps, "states": self.states}


# The made-up sessions

def session(**fields):
    return {"id": ROW_ID, "provider": "claude-desktop-code", "providerLabel": "Claude", "title": "Check the retry limits", "cwd": "/example/field-notes", "projectName": "field-notes",
            "state": "idle", "remote": True, "machineId": "studio", "machineName": "Studio", "canOpen": False, "chat": True, "canMessage": True, "updatedAtMs": NOW - 60_000, **fields}


CODE = "\n".join(f"let line_{index} = read(\"a file with a long name\", {index});  // a line that is wider than the pane" for index in range(30))
MARKDOWN = "\n".join([
    "# Release notes", "### Smaller heading", "Plain <b>tag</b> & <span>x</span> with **bold**, *italic*, ~~strike~~, `code`,",
    "[a site](https://example.test/a?b=1&c=2) and [a script](javascript:alert) <mailto:someone@example.test>.", "",
    "```python", CODE, "```", "- first item", "  - [x] a done task", "  - [ ] an open task", "1. numbered item", "",
    "> A quote with *style*", "> > and a nested quote", "> ```", "> code in a quote", "> ```", "", "---", "",
    "| Name | Count | State |", "|:--|--:|:-:|", "| alpha | 12 | ok |", "| beta | 3 | **slow** and a text that is much wider than the limit of a column |"])
TEXTS = ["OK.", "The build is done. Two tests failed.\n\nCheck the log now.", MARKDOWN, f"```\n{CODE}\n```", "```\nshort\n```", "مراجعة حدود إعادة المحاولة قبل الإصدار القادم.", "检查发布说明并更新构建日志。然后发送报告给团队。",
         "Ship it 🚀 with 👩‍💻👨‍👩‍👧 to the 🇲🇽 team", "Donaudampfschifffahrtselektrizitätenhauptbetriebswerkbauunterbeamtengesellschaft" * 2, "| a | b |\n|---|---|", "| a | b |\n|---|:-:|\n| 1 |\n| 1 | 2 | 3 |",
         "###### Six\n\n####### Seven", "", "   ", "a\0b <i>&amp;</i>", "word " * 120, "- a\n    - b\n        - c\n\n  text of an item\n* d", "> quote\ntext\n***\n~~~js\nx\n~~~"]
CLOSED = {"error": "This question is closed."}
# The board takes a reply without these words as an error.
SENT, ANSWERED = {"sent": True}, {"answered": True}
question = lambda identity="a", **fields: {"requestId": identity * 32, "questions": [
    {"header": "Checks", "question": "Which made-up checks should run?", "multiSelect": True, "allowOther": True,
     "options": [{"label": "Lint", "description": "Check the style of the sample files."}, {"label": "Unit tests", "description": "Run the fast sample tests."}, {"label": "Docs", "description": ""}]},
    {"header": "", "question": "Which sample branch?", "multiSelect": False, "allowOther": True, "options": [{"label": "main", "description": ""}, {"label": "next", "description": ""}]}], **fields}
approval = lambda identity="b", **fields: {"requestId": identity * 32, "kind": "tool", "title": "Run a made-up command?",
                                           "display": [{"label": "Command", "text": "npm run sample-check", "mono": True}, {"label": "Folder", "text": "/example/field-notes"}], "note": True, **fields}


def page(turns, older=None, more=None):
    return {"api": 1, "threadId": "one", "turns": turns, "more": bool(older) if more is None else more, **({"older": older} if older else {})}


def turn(role, text, at, **fields):
    return {"role": role, "text": text, "atMs": at, "cut": False, **({"name": "test"} if role == "peer" else {}), **fields}


phone = lambda text, at: turn("peer", f"[Sent from the owner's phone (Pixel) through ASB.]\n{text}", at, name="user", fromPhone=True)
tool = lambda name, state, at, **fields: {"role": "tool", "name": name, "label": "", "state": state, "atMs": at, **fields}
MORE = {"role": "tool", "more": 7}
STATES = ("done", "failed", "stopped", "running")


# The scenes

def scene_markdown(program):
    program.step(["reply", "chat", 200, page([turn("assistant", MARKDOWN, NOW), phone("**hi**", NOW + 1)])], ["open"])
    program.step(["toggle", "code", 0])
    program.step(["scroll", 0])
    program.step(["size", 1000, 900])
    program.step(["scroll", 500])
    # The code background of the markup changes with the colors, and the open code block stays open.
    program.step(["colors", 1])
    program.step(["colors", 2])
    program.step(["colors", 0], ["scheme", False])
    program.step(["scroll", -1])
    program.step(["size", 300, 500])


def scene_texts(program):
    turns = [turn(("assistant", "user", "peer")[index % 3], text, NOW + index, cut=index % 4 == 1) for index, text in enumerate(TEXTS)]
    program.step(["reply", "chat", 200, page(turns)], ["open"])
    program.step(["size", 360, 2000], ["scale", 1.5])
    program.step(["scroll", 0], ["scale", 1])


def scene_tools(program):
    run = [tool(name, state, NOW + index, text=text) for index, (name, state, text) in enumerate((
        ("Read", "done", "src/example/a-file.rs"), ("Bash", "failed", "npm run sample-check " * 12), ("Edit", "stopped", ""), ("<b>&", "running", "a & b"), ("Bash", "done", "echo " * 60)))]
    turns = [*run, turn("assistant", "Done.", NOW + 10), *run[1:3], MORE, turn("user", "Next.", NOW + 20), tool("Read", "running", NOW + 21, text="one"), turn("assistant", "Go.", NOW + 22),
             tool("Bash", "failed", NOW + 23, text="long " * 80), turn("peer", "x", NOW + 24, name=""), {"role": "tool", "more": 1}, turn("user", "End.", NOW + 25)]
    program.step(["reply", "chat", 200, page(turns)], ["open"])
    for index in range(3):
        program.step(["toggle", "run", index])
    program.step(["toggle", "detail", 0], ["toggle", "detail", 1])
    program.step(["toggle", "run", 0], ["toggle", "detail", 1])
    # An error line: a running call is only the last known one, and only the runs are built again.
    program.step(["reply", "chat", 503, {"error": "x"}], ["fetch"])
    program.step(["reply", "chat", 200, page(turns)], ["fetch"])
    program.step(["size", 900, 700])


def scene_question(program):
    program.step(["reply", "chat", 200, page([turn("assistant", f"Made-up turn {index}.", NOW + index) for index in range(15)])], ["open"])
    program.step(["row", {"question": question(), "approval": approval()}])
    program.step(["choose", 1, 0, 2], ["choose", 1, 0, 0], ["choose", 1, 1, 1])
    program.step(["other", 1, 1, "feature"])
    program.step(["choose", 1, 1, 0], ["other", 1, 0, " Spell\x01 check "])
    program.step(["hold", "answer"], ["send", 1], ["choose", 1, 0, 1], ["other", 1, 0, "late"])
    program.step(["reply", "answer", 200, ANSWERED], ["release", "answer"])
    program.step(["note", 0, "Use the sample script."], ["reply", "answer", 409, {"error": "Replaced by a newer request."}], ["decide", 0, 0])
    program.step(["row", {"approval": None}])
    program.step(["scroll", 0])
    program.step(["row", {"approval": approval("c", kind="plan", title="Approve the made-up plan?", display=[], note=False)}])
    program.step(["click", "jump"], ["decide", 0, 1])
    program.step(["click", "jump"])
    program.step(["row", {"approval": approval("d", allowAlwaysLabel="Always allow")}])
    program.step(["decide", 0, 2])
    program.step(["gone"])
    program.step(["close"])


def scene_answers(program):
    """Each reply of the engine for both cards"""
    replies = [(200, {}), (200, ANSWERED), (200, ANSWERED), (409, {"error": "This request is closed."}), (409, {"error": "agy shows no answer form."}), (409, {}), (409, {"error": "Replaced by a newer request."}), (400, {"error": "Invalid answer."}),
               (404, {"error": "Route is not available."}), (404, {"error": "Thread not found"}), (429, {"error": "Wait."}), (429, {}), (500, {"error": "Cannot save the answer."}), (0, None)]
    program.step(["reply", "chat", 200, page([])], ["open"])
    program.step(["row", {"approval": approval("1")}])
    for index, (status, reply) in enumerate(replies):
        is_next_step, identity = index % 2 == 1, "0123456789abcd"[index]
        fields = {"kind": "next-step", "appActions": ["Restart the app", "Look at the log"], "live": True} if is_next_step else {}
        program.step(["reply", "answer", status, reply], ["row", {"approval": approval(identity, note=index % 3 != 0, allowAlwaysLabel="" if index % 4 == 0 else None), "question": question(identity, **fields)}])
        program.step(["note", 0, "a note"] if index % 3 else ["fetch"], ["choose", 1, 0, 1], ["choose", 1, 1, 0], ["enter", 1, 0], ["decide", 0, index % 2])


def scene_question_forms(program):
    options = [{"label": "Same", "description": "one"}, {"label": "Same", "description": "two"}]
    forms = [question(live=False), question(live=False, unavailable="The session waits for a permission."), question(live=None, kind="next-step", appActions=None),
             question(questions=[{"question": "One option?", "options": [{"label": "Only"}]}]), question(questions=[{"question": "No options?", "options": []}, {"question": "None at all?"}]),
             question(questions=[{"question": "Two of the same?", "options": options, "allowOther": False}, {"question": "And many?", "options": options, "multiSelect": True, "allowOther": None}]),
             question(questions=[]), question(questions=[{"question": "x"}] * 5), question(questions=[{"question": "x", "options": None}]), question(questions=[{"question": 1}]), question(requestId=5), "text",
             question(questions=[{"question": "x", "options": [{"label": 1}]}]), question(questions=[{"question": "A question with a long text " * 6, "header": "A long header " * 9, "options": [
                 {"label": "Donaudampfschifffahrtselektrizitätenhauptbetriebswerk" * 2, "description": "مراجعة حدود إعادة المحاولة " * 5}, {"label": "a\0b", "description": "检查发布说明并更新构建日志。" * 4}]}])]
    program.step(["reply", "chat", 200, page([turn("assistant", "Look.", NOW)])], ["open"])
    for index, form in enumerate(forms):
        # The same request ID: the card is built again.
        program.step(["row", {"question": form}])
        if index in (3, 5, 13):
            program.step(["choose", 0, 0, 0])
            program.step(["choose", 0, 0, 0])
        if index == 5:
            program.step(["choose", 0, 1, 1])
            program.step(["send", 0])
            program.step(["row", {"question": None}])
    for form in (approval(title=None), approval(title="", display=None, note=1), approval(kind="plan", allowLabel="Go", display=[{}, {"label": "x", "mono": True}]), approval(allowLabel="Allow for this file", allowAlwaysLabel=5), 7):
        program.step(["row", {"question": None, "approval": form}])


def scene_messages(program):
    base = [turn("assistant", "Ready.", NOW - 1000)]
    program.step(["reply", "chat", 200, page(base)], ["open"])
    program.step(["set", "text\nmore"], ["key", "Return", True])
    program.step(["preedit", "a"], ["key", "Return"], ["click", "send"])
    program.step(["preedit", ""], ["hold", "message"], ["key", "Return"], ["click", "send"])
    program.step(["reply", "message", 503, {"error": "Not confirmed. Try again: the session gets it only once."}], ["release", "message"])
    program.step(["insert", "new draft"], ["click", "edit"])
    program.step(["set", ""], ["reply", "message", 409, {"error": "Open the session on the PC to send a message."}], ["click", "retry"])
    program.step(["click", "edit"])
    program.step(["reply", "message", 400, {"error": "Refused"}], ["key", "KP_Enter"])
    program.step(["click", "dismiss"], ["set", " \n\t "], ["key", "Return"])
    program.step(["set", "one  two\nthree"], ["reply", "message", 200, SENT], ["key", "Return"], ["key", "Return"])
    program.step(["row", {"state": "working"}])
    program.step(["insert", "four"], ["key", "Return"])
    # The transcript has both now: the first one only in the cut form.
    program.step(["reply", "chat", 200, page([*base, turn("user", "one two three and the rest", NOW + 5, cut=True), phone("four", NOW + 6)])])
    program.step(["reply", "message", 0, None], ["set", "five"], ["click", "send"])
    program.step(["row", {"provider": "antigravity", "chat": False}])
    program.step(["reply", "message", 200, SENT], ["click", "retry"])
    program.step(["row", {"provider": "antigravity", "chat": True}])
    program.step(["row", {"chat": False, "canMessage": False, "messageReason": "not-live"}])
    program.step(["row", {"messageReason": "relay", "machineName": ""}])
    program.step(["row", {"messageReason": "x", "machineName": None}])


def scene_same_time(program):
    """The long code block of a sent message is open. It stays open when the turn of the message has the same time, and closes with another time."""
    text, before = f"```\n{CODE}\n```", turn("assistant", "Ready.", NOW - 1000)
    program.step(["reply", "chat", 200, page([before])], ["reply", "message", 200, SENT], ["open"])
    program.step(["set", text], ["key", "Return"])
    program.step(["toggle", "code", 0])
    program.step(["reply", "chat", 200, page([before, turn("user", text, NOW + 1)])], ["fetch"])
    program.step(["reply", "chat", 200, page([before])], ["fetch"])
    # The clock of the board stands still, so this message has the key of the first one.
    program.step(["set", text], ["key", "Return"])
    program.step(["reply", "chat", 200, page([before, turn("user", text, NOW)])], ["fetch"])


def scene_limits(program):
    program.step(["reply", "chat", 200, page([])], ["open"])
    for count in (10_799, 10_800, 11_999, 12_000, 12_001, 19_999, 20_000):
        program.step(["set", "ä" * count])
    program.step(["insert", "x"])
    program.step(["set", "a" * 19_998], ["insert", "ä🚀c"])
    program.step(["set", "a" * 20_001])
    program.step(["row", {"provider": "mcode"}], ["set", "b" * 4_000])
    program.step(["set", "b" * 3_599], ["row", {"provider": "antigravity"}])
    program.step(["set", "b\n" * 60])
    program.step(["close"])
    program.step(["open"])


def scene_reads(program):
    """The errors, the older pages, the poll of a hidden window, and a close during a read"""
    turns = [turn("assistant", f"test {index} " * 12, NOW + index) for index in range(40)]
    program.step(["reply", "chat", 503, {}], ["open"])
    program.step(["reply", "chat", 200, page(turns[10:30], "a+/")], ["fetch"], ["fetch"])
    program.step(["reply", "chat", 500, {}], ["fetch"])
    program.step(["scroll", 0], ["reply", "older", 400, {"error": "x"}], ["click", "older"])
    program.step(["reply", "older", 200, page(turns[5:10], "b")], ["click", "older"])
    program.step(["reply", "chat", 200, page(turns[14:34], "c")], ["fetch"])
    # A click during a read asks only for the newest page.
    program.step(["hold", "chat"], ["fetch"], ["click", "older"])
    program.step(["reply", "older", 200, page(turns[:5], None, True)], ["release", "chat"])
    # The dot of a new reply goes when a layout comes before all blocks are there, and this is chance. So the reader sees the reply first.
    program.step(["click", "jump"], ["scroll", 0])
    program.step(["click", "older"])
    program.step(["click", "jump"])
    program.step(["scroll", -24])
    program.step(["scroll", -26])
    program.step(["hide"])
    program.step(["reply", "chat", 200, page(turns[16:36])], ["show"])
    program.step(["hold", "chat"], ["fetch"], ["close"])
    program.step(["open"])
    program.step(["release", "chat"])
    program.step(["reply", "chat", 404, {"error": "Route is not available."}], ["fetch"])
    program.step(["reply", "chat", 200, page(turns[:3])])
    program.step(["reply", "chat", 404, {"error": "x"}], ["row", {"updatedAtMs": NOW}])
    program.step(["reply", "chat", 200, page([])], ["fetch"])
    program.step(["gone"])


def scene_no_newest_turns(program):
    """An older page comes after the session took only messages for some time: 1.26.0 raises TypeError, so the pane draws nothing and has no next poll."""
    turns = [turn("assistant", f"test {index} " * 12, NOW + index) for index in range(40)]
    program.step(["reply", "chat", 200, page(turns[20:], "a")], ["reply", "older", 200, page(turns[10:20], "b")], ["row", {"provider": "antigravity"}], ["open"])
    # The second time a read waits in the queue.
    for index in range(2):
        program.step(["hold", "chat"], ["click", "older"])
        program.step(["row", {"chat": False}])
        program.step(["row", {"chat": True, "updatedAtMs": NOW + index}] if index else ["row", {"chat": True}])
        program.step(["release", "chat"])
        program.step(["row", {"updatedAtMs": NOW + 10 + index}])


def scene_history(program):
    """The limit of 300 turns"""
    turns = [turn(("assistant", "user")[index % 2], f"turn {index}", NOW + index) for index in range(330)]
    turns[200:200] = [tool("Read", "done", NOW + 200), MORE]
    program.step(["reply", "chat", 200, page(turns[-30:], "a")], ["reply", "older", 200, page(turns[-150:-30], "b")], ["open"])
    program.step(["click", "older"])
    program.step(["reply", "older", 200, page(turns[-303:-150], "c")], ["click", "older"])
    program.step(["set", "one more"], ["reply", "message", 200, SENT], ["click", "send"])
    program.step(["reply", "chat", 200, page([*turns[-29:], turn("assistant", "new", NOW + 999)], "d")], ["scroll", 0], ["fetch"])


SCENES = [("each Markdown block", scene_markdown, (900, 600)), ("texts of each kind in a narrow window", scene_texts, (360, 700)), ("tool runs", scene_tools, (400, 600)),
          ("both cards", scene_question, (900, 820)), ("each reply of an answer", scene_answers, (900, 900)), ("the forms of the requests", scene_question_forms, (420, 700)),
          ("messages", scene_messages, (900, 550)), ("a sent message and its turn", scene_same_time, (900, 700)), ("the limits of a message", scene_limits, (360, 600)), ("reads", scene_reads, (900, 600)), ("an older page with no newest turns", scene_no_newest_turns, (900, 600)),
          ("the limit of the history", scene_history, (800, 500))]


# The made-up programs

class Player:
    """Chooses the next step from what the pane shows."""

    def __init__(self, seed):
        self.random = random.Random(seed)
        self.turns, self.at, self.size = [], NOW - 1_000_000, self.random.randint(3, 30)
        self.add_turns(self.random.choice((0, 3, 12, 60)))
        row = session(**self.fields())
        self.program = Program(f"seed {seed}", {**row, "remote": True, "chat": True, "id": ROW_ID}, (self.random.choice((320, 360, 639, 640, 900)), self.random.choice((420, 700))), False)

    def add_turns(self, count):
        choice = self.random.choice
        for _ in range(count):
            self.at += self.random.randint(1, 5000)
            kind = self.random.random()
            if kind < .3:
                run = [tool(choice(("Read", "Bash", "a_long_tool_name")), choice(STATES), self.at + index, text=choice(("", "src/a.rs", "run the tests"))) for index in range(self.random.randint(1, 5))]
                self.turns += [*run, *([MORE] if kind < .05 else [])]
            else:
                role = choice(("user", "assistant", "assistant", "peer"))
                text = choice(TEXTS) if self.random.random() < .5 else f"Turn {len(self.turns)}. {'word ' * self.random.randint(0, 40)}"
                self.turns.append(phone(text, self.at) if kind > .9 else turn(role, text, self.at, cut=self.random.random() < .1))

    def fields(self):
        """Some changed fields of the session"""
        choice = self.random.choice
        values = {
            "title": lambda: choice(("Check the retry limits", "", "  ", "Größe\n 🚀 \u202eabc", "A long title " * 12)), "state": lambda: choice(("idle", "working", "waiting", "unknown")),
            "provider": lambda: choice(("codex", "claude-desktop-code", "claude-code", "opencode", "antigravity", "pi", "mcode", "other")), "machineName": lambda: choice(("Studio", "", None, "A machine with a very long name " * 2)),
            "sourceColor": lambda: choice(("#10a37f", "", None, "red", "#000000")), "canMessage": lambda: choice((True, True, True, False, None, 1)), "chat": lambda: choice((True, True, False, None, 1)),
            "messageReason": lambda: choice(("not-live", "relay", "other", None)), "updatedAtMs": lambda: NOW + self.random.randint(0, 5), "lastOutcome": lambda: choice(("failed", "stopped", "limit", None)),
            "question": self.make_question, "approval": self.make_approval}
        return {name: values[name]() for name in self.random.sample(sorted(values), self.random.randint(1, 3))}

    def make_question(self):
        choice, flag = self.random.choice, lambda: self.random.random() < .5
        if self.random.random() < .3:
            return choice((None, {}, "x", question(questions=[])))
        items = [{"question": choice(("Which one?", "", "A long question " * 9)), **({"header": choice(("", "Checks"))} if flag() else {}), **({"multiSelect": flag()} if flag() else {}),
                  **({"allowOther": choice((True, False, None))} if flag() else {}),
                  **({"options": [{"label": choice(("a", "b", "c", "long " * 20)), **({"description": choice(("", "words"))} if flag() else {})} for _ in range(self.random.randint(0, 4))]} if self.random.random() < .9 else {})}
                 for _ in range(self.random.randint(1, 4))]
        extra = {"live": choice((True, False, None)), "kind": choice(("next-step", "question")), "appActions": choice((None, [], ["Do it"])), "unavailable": choice((None, "", "Not now."))}
        return {"requestId": choice("ab") * 32, "questions": items, **{name: extra[name] for name in extra if flag()}}

    def make_approval(self):
        choice, flag = self.random.choice, lambda: self.random.random() < .5
        if self.random.random() < .3:
            return choice((None, {"requestId": 1}, {"requestId": "x"}))
        extra = {"kind": choice(("tool", "plan")), "note": choice((True, False, 1)), "allowLabel": choice(("", "Allow for now")), "allowAlwaysLabel": choice(("Always allow", "", None)),
                 "display": choice((None, [], [{"label": "Command", "text": "long " * 60, "mono": True}, {}]))}
        return {"requestId": choice("cd") * 32, "title": choice(("Run it?", "")), **{name: extra[name] for name in extra if flag()}}

    def chat_reply(self):
        last = self.turns[-self.size:]
        start = len(self.turns) - len(last)
        return ["reply", "chat", *self.random.choice(((200, page(last, f"c{start}" if start else None, self.random.random() < .5 or bool(start))),) * 5 + ((503, {}), (404, {}), (404, {"error": "Route is not available."}), (0, None)))]

    def older_reply(self):
        cursor = self.program.chat and self.program.chat.cursor
        if not cursor or self.random.random() < .2:
            return ["reply", "older", 503, {}]
        end = int(cursor[1:])
        start = max(0, end - self.random.randint(1, 40))
        return ["reply", "older", 200, page(self.turns[start:end], f"c{start}" if start else None)]

    def message_reply(self):
        return ["reply", "message", *self.random.choice(((200, SENT),) * 3 + ((200, {}), (0, None), (503, {}), (400, {"error": "Refused"}), (409, {"error": "Open the session on the PC to send a message."}),
                                                                             (504, {"error": "Not confirmed. Try again: the session gets it only once."})))]

    def answer_reply(self):
        return ["reply", "answer", *self.random.choice(((200, ANSWERED), (200, {}), (409, CLOSED), (409, {"error": "Other words."}), (409, {}), (409, {"error": "Replaced by a newer request."}), (400, {}), (404, {}),
                                                        (404, {"error": "Route is not available."}), (429, {"error": "Wait."}), (0, None)))]

    def card_action(self):
        cards = list(self.program.chat.request_cards.values())
        index = self.random.randrange(len(cards))
        card, choice = cards[index], self.random.choice
        if isinstance(card, asb.ChatApprovalCard):
            return choice(([["note", index, choice(("", " ", "Because\x07 of it"))]] if card.entry else [["click", "jump"]], [self.answer_reply(), ["decide", index, self.random.randrange(len(card.buttons))]]))
        if card.send_button is None:
            return [["fetch"]]
        actions = [["send", index]]
        for number, (buttons, entry) in enumerate(zip(card.buttons, card.entries)):
            if entry and self.random.random() < .4:
                actions.insert(0, ["other", index, number, choice(("", "  ", "Something else", "\x01"))])
            elif buttons and self.random.random() < .9:
                actions.insert(0, ["choose", index, number, self.random.randrange(len(buttons))])
            if entry and self.random.random() < .1:
                actions.append(["enter", index, number])
        return [self.answer_reply(), *actions[:self.random.randint(1, len(actions))]]

    def new_text(self):
        """The transcript gets a sent message."""
        items = self.program.chat.pending
        if items and self.random.random() < .7:
            self.at = max(self.at, NOW) + 1
            text = self.random.choice(items)["text"]
            self.turns.append(self.random.choice((turn("user", text.replace(" ", "\n"), self.at), phone(text, self.at), turn("user", text[:230], self.at, cut=True))))

    def step(self):
        chat, choice = self.program.chat, self.random.choice
        if chat is None:
            return [["row", {"chat": True, "canMessage": True}]] if self.program.window.card_for(ROW_ID) is None or self.program.row.get("chat") is not True else [["open"]]
        kinds = {
            "poll": 6, "row": 4, "update": 1, "write": 4, "scroll": 3, "toggle": 2, "size": 1, "hold": 2, "window": 1, "colors": 1,
            "sent": 5 if chat.pending else 0, "older": 4 if chat.cursor else 0, "jump": 3 if chat.jump.get_visible() else 0, "card": 9 if chat.request_cards else 0,
            "release": 4 if self.program.held else 0}
        kind = self.random.choices(list(kinds), kinds.values())[0]
        if kind == "poll":
            self.new_text()
            self.add_turns(self.random.randint(0, 3))
            return [self.chat_reply(), *([["fetch"]] * self.random.randint(0, 2))]
        if kind == "row":
            return [["gone"]] if self.random.random() < .05 else [["row", self.fields()]]
        if kind == "update":
            return [["update", {**self.fields(), "state": choice(("idle", "working", "strange", None)), "title": choice(("Other words", None))}], *(self.card_action()[-1:] if chat.request_cards and self.random.random() < .3 else [])]
        if kind == "write":
            text = choice(("a message", "two\n\nlines ", " ", "", "word " * 60, "x" * 3_700, "y" * 12_000, "ä🚀" * 60, "ä" * 20_002))
            return [self.message_reply(), *choice(([["preedit", "x"]], [["preedit", ""]], [], [], [])), [choice(("set", "set", "insert")), text], *choice(([], [["key", "Return"]], [["key", "KP_Enter"]], [["click", "send"]], [["key", "Return", True]]))]
        if kind == "scroll":
            return [["scroll", choice((0, 1, 40, 300, -1, -20, -26, -200))]]
        if kind == "toggle":
            return [["toggle", choice(("code", "run", "run", "detail")), self.random.randint(0, 5)]]
        if kind == "size":
            return [["size", choice((320, 639, 640, 900)), choice((420, 700))]]
        if kind == "hold":
            return [["hold", choice(("chat", "message", "answer"))]]
        if kind == "release":
            return [["release", choice(sorted(self.program.held))]]
        if kind == "window":
            return choice(([["hide"]], [["show"]], [["close"]], [["close"], ["open"]] if self.program.row.get("chat") is True and self.program.window.card_for(ROW_ID) else [["close"]]))
        if kind == "colors":
            return [["colors", self.random.randint(0, 2)]]
        if kind == "sent":
            return [self.message_reply(), ["click", choice(("retry", "edit", "dismiss"))]]
        if kind == "older":
            return [self.older_reply(), *([["fetch"]] if self.random.random() < .1 else []), ["click", "older"]]
        if kind == "jump":
            return [["click", "jump"], *(self.card_action()[-1:] if chat.request_cards and self.random.random() < .3 else [])]
        return self.card_action()

    def play(self):
        self.program.step(self.chat_reply(), ["open"])
        for _ in range(self.random.randint(6, 11)):
            self.program.step(*self.step())
        return self.program.end()


programs = []
is_seed = bool(ARGUMENTS) and ARGUMENTS[0].isdigit()
if not is_seed:
    for name, play, size in SCENES:
        if not ARGUMENTS or ARGUMENTS[0] in name:
            program = Program(name, session(), size, True)
            play(program)
            programs.append(program.end())
if is_seed or not ARGUMENTS:
    first, count = map(int, ARGUMENTS) if is_seed else (1, 40)
    for seed in range(first, first + count):
        programs.append(Player(seed).play())
        print(f"seed {seed}", file=sys.stderr)

# Most lines are in many states, so a state has the numbers of its lines.
numbers = {}
for program in programs:
    program["states"] = [[numbers.setdefault(line, len(numbers)) for line in state] for state in program["states"]]
compact = lambda value: json.dumps(value, ensure_ascii=False, separators=(",", ":"))
print('{"programs": [\n' + ",\n".join(map(compact, programs)) + '\n], "lines": [\n' + ",\n".join(map(compact, numbers)) + "\n]}")
