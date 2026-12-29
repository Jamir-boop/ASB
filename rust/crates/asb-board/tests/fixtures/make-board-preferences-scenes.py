#!/usr/bin/env python3
"""Makes board-preferences-scenes.json: the baseline editors of Preferences > Profiles, AI accounts, and Phone, step by step.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-preferences-scenes.py [<part of a scene name>]
The file has the steps themselves, and the Rust test `preferences_scenes` does them again: `run` here and in that file says what each one does. A step names a
widget by its number in the tree of the window. After each step come the requests, the commands, and the other calls, the clipboard, the place of the focus, the
widgets with all their properties that are not the default, and a hash of the picture. The random scenes have only a hash of these lines.
`ASB_PREFERENCES_FULL=1` writes the lines of the random scenes too, and `SEED` gives other random scenes. Everything is made up: the engine, `asb connector`, the browser, and the file chooser."""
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
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

WANTED = sys.argv[1] if len(sys.argv) > 1 else ""
FULL = bool(os.environ.get("ASB_PREFERENCES_FULL"))
# The board window has the same tree, picture, and main loop. Its own scenes do not run.
sys.argv = [sys.argv[0], "no scene"]
SPEC = importlib.util.spec_from_file_location("window_scenes", Path(__file__).with_name("make-board-window-scenes.py"))
tools = importlib.util.module_from_spec(SPEC)
with contextlib.redirect_stdout(io.StringIO()):
    SPEC.loader.exec_module(tools)
asb, Adw, Gdk, Gio, GLib, Gtk = tools.asb, tools.Adw, tools.Gdk, tools.Gio, tools.GLib, tools.Gtk
NOW, MINUTE = tools.NOW, tools.MINUTE
# The bar of an overlay goes away after some time.
Gtk.Settings.get_default().set_property("gtk-overlay-scrolling", False)
# A request waits for the step with its reply. On a busy computer, that can take longer than the limit of the board.
open_request = asb.LOCAL_HTTP.open
asb.LOCAL_HTTP = SimpleNamespace(open=lambda request, timeout: open_request(request, timeout=600))
HOME = os.environ["HOME"]
# The port draws the QR code without a Python package, so only the text for Windows stays.
asb.QR_HELP = "Windows shows no QR code. Use Copy link."
Path(HOME, "scene", "folder").mkdir(parents=True)
Path(HOME, "scene", "app").write_text("")
os.chdir(Path(HOME, "scene"))
# The CSS of the board window, as in the comparison of the widgets
PROVIDER = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), PROVIDER, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1)
PROVIDER.load_from_string(json.loads(Path(__file__).with_name("board-widgets.json").read_text())["css"][0])


class Engine:
    """A made-up engine. Each request waits for its reply, in the order of the steps, and those of one step in the order of their routes."""

    def __init__(self):
        self.requests, self.pending, self.step = [], [], 0
        engine = self

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.answer(b"")

            def do_POST(self):
                self.answer(self.rfile.read(int(self.headers.get("Content-Length", 0))))

            def answer(self, body):
                headers = " ".join(sorted(f"{name.lower()}={value}" for name, value in self.headers.items()))
                waiting = SimpleNamespace(place=(engine.step, self.path, self.command), path=self.path, is_answered=threading.Event(), reply=(500, "{}"))
                engine.requests.append(f"{self.command} {self.path} [{headers}] {body.decode()}".replace(f":{engine.server.server_port}", ":<port>"))
                engine.pending.append(waiting)
                waiting.is_answered.wait()
                status, reply = waiting.reply
                content = reply.encode()
                self.send_response(status)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                self.wfile.write(content)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.base = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": .01}, daemon=True).start()

    def answer(self, number, status, reply):
        waiting = self.pending.pop(number)
        waiting.reply = status, reply
        waiting.is_answered.set()

    def close(self):
        while self.pending:
            self.answer(0, 500, "{}")
        self.server.shutdown()
        self.server.server_close()


def request_threads():
    # The name of a thread has the name of its function.
    return sum("(work)" in thread.name for thread in threading.enumerate())


class Preferences(Adw.Window):
    def __init__(self, width):
        super().__init__(title="Preferences", default_width=width, default_height=700)
        self.closed = False
        self.set_size_request(420, 360)
        self.add_css_class("asb-column-flow")
        self.add_css_class("asb-preferences")
        self.page = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=16, margin_top=20, margin_bottom=20, margin_start=20, margin_end=20)
        self.set_content(Gtk.ScrolledWindow(child=self.page, hscrollbar_policy=Gtk.PolicyType.NEVER, vexpand=True))
        self.breakpoint = Adw.Breakpoint.new(Adw.BreakpointCondition.parse("max-width: 600px"))
        self.add_breakpoint(self.breakpoint)


EDITORS = {"profiles": asb.AppSourcesEditor, "accounts": asb.AIAccountsEditor, "phone": asb.PhoneEditor}
SURFACES = (("#303030", "#3a3a3a"), ("#fafafb", "#e0e0e0"))
make_choice, choices = asb.non_autohide_choice, []
scenes = []


def keep_choice(window, choice):
    make_choice(window, choice)
    choices.append(choice)


asb.non_autohide_choice = keep_choice


class Scene:
    def __init__(self, name, kind, width=900, is_light=False, is_random=False):
        self.name, self.kind, self.width, self.is_light, self.is_random = name, kind, width, is_light, is_random
        self.steps, self.lines, self.commands, self.choosers, self.calls = [], [], [], [], []
        tools.NOW = NOW
        tools.STYLE.set_color_scheme(Adw.ColorScheme.FORCE_LIGHT if is_light else Adw.ColorScheme.FORCE_DARK)
        # A focused entry that gets a new text gives up the PRIMARY selection and takes it again. In the same millisecond, the late X11 event of the
        # first one removes the new selection.
        Gtk.Settings.get_default().set_property("gtk-entry-select-on-focus", not is_random)
        self.engine = Engine()
        choices.clear()
        Gdk.Display.get_default().get_clipboard().set("start")
        self.owner = SimpleNamespace(
            closed=False, base=self.engine.base, profile_surfaces=SURFACES[0], badge_class=lambda color: f"badge-{color[1:]}",
            rgba=asb.rgba, hex_color=asb.hex_color, refresh=lambda force: self.calls.append(f"refresh {force}"),
            report_ui=self.report_ui, inbox_accounts={})
        self.window = Preferences(width)
        asb.open_uri = lambda _parent, url: self.calls.append(f"open {url}")
        asb.Gtk.FileDialog.select_folder = lambda chooser, *args: self.choose(chooser, True, *args[:3])
        asb.Gtk.FileDialog.open = lambda chooser, *args: self.choose(chooser, False, *args[:3])
        asb.Gtk.FileDialog.select_folder_finish = asb.Gtk.FileDialog.open_finish = lambda chooser, result, *args: self.chosen(chooser, result)
        self.editor = EDITORS[kind](self.owner, self.window)
        if kind == "accounts":
            self.editor.connectors.runner = self.run_command
        self.window.page.append(self.editor)
        self.window.present()
        self.window.set_focus(None)
        self.take(["show"])

    def report_ui(self):
        editor = getattr(self, "editor", None)
        # The first form of a profile reports before the editor has a name here.
        self.calls.append(f"report {editor.revision if editor.loaded else None} {editor.is_dirty()}" if editor else "report")

    def run_command(self, args, done):
        self.calls.append("asb connector " + json.dumps(args, ensure_ascii=False, separators=(",", ":")))
        self.commands.append((args, done))

    def choose(self, chooser, is_folder, _parent, cancellable, done):
        folder = chooser.get_initial_folder()
        folder = folder.get_path().replace(HOME, "<home>").replace(str(Path(HOME).parent), "<run>") if folder else None
        self.calls.append(f"choose {'folder' if is_folder else 'file'} {chooser.get_title()} {folder}")
        self.choosers.append((chooser, cancellable, done))

    def chosen(self, chooser, result):
        quark, code = {"dismissed": (Gtk.dialog_error_quark(), Gtk.DialogError.DISMISSED), "failed": (Gtk.dialog_error_quark(), Gtk.DialogError.FAILED),
                       "cancelled": (Gio.io_error_quark(), Gio.IOErrorEnum.CANCELLED), "missing": (Gio.io_error_quark(), Gio.IOErrorEnum.NOT_FOUND)}.get(result, (None, None))
        if quark:
            raise GLib.Error.new_literal(quark, "The chooser failed.", int(code))
        return Gio.File.new_for_uri(result) if "://" in result else Gio.File.new_for_path(result)

    # The steps

    def run(self, step):
        name, *args = step
        editor = self.editor
        widget = self.widgets()[args[0]] if name in WIDGET_STEPS else None
        match name:
            case "active": editor.set_active(args[0])
            case "answer": self.engine.answer(args[0], args[1], args[2].replace("<home>", HOME))
            case "finish":
                _args, done = self.commands.pop(args[0])
                done(None, args[1]) if isinstance(args[1], str) else done(json.loads(json.dumps(args[1])), None)
            case "chosen":
                chooser, _cancellable, done = self.choosers.pop(args[0])
                done(chooser, args[1])
            case "click": widget.emit("clicked")
            case "row": widget.get_parent().emit("row-activated", widget)
            case "text": widget.set_text(args[1])
            case "enter": widget.emit("entry-activated")
            case "set": widget.set_property(args[1], args[2])
            case "color": widget.set_rgba(asb.rgba(args[1]))
            case "focus": widget.grab_focus()
            case "close dialog": widget.close()
            case "escape": editor.dialog_key(None, Gdk.KEY_Escape, 0, Gdk.ModifierType.CONTROL_MASK if args[0] else 0)
            case "observe": editor.observe_revision(args[0])
            case "cancel dialogs": editor.cancel_dialogs()
            case "surfaces":
                self.owner.profile_surfaces = SURFACES[args[0]]
                editor.update_marker_colors()
            case "inbox":
                self.owner.inbox_accounts = {item["label"]: item for item in args[0]}
                editor.connectors.update_inbox()
            case "refresh": editor.connectors.refresh()
            case "poll": editor.poll_pairing()
            case "clock": tools.NOW = NOW + args[0]
            case "wait": tools.wait_until(lambda end=time.monotonic() + args[0] / 1000: time.monotonic() >= end)
            case "owner closed": self.owner.closed = True
            case "close": editor.close()
            case _: raise ValueError(name)

    def do(self, *step):
        self.run(step)
        self.take(list(step))

    def widgets(self):
        found = []

        def add(widget):
            found.append(widget)
            child = widget.get_first_child()
            while child:
                add(child)
                child = child.get_next_sibling()
        add(self.window)
        return found

    def is_quiet(self):
        return request_threads() == len(self.engine.pending)

    def sync(self):
        """Each request has its reply in the main loop, or waits in the engine."""
        is_quiet = False
        while not is_quiet:
            try:
                tools.wait_until(self.is_quiet)
            except AssertionError as error:
                threads = [thread.name for thread in threading.enumerate()]
                raise AssertionError(f"{self.name}: {threads}, {[waiting.path for waiting in self.engine.pending]}") from error
            count = len(self.engine.requests)
            tools.run_idle_work()
            is_quiet = self.is_quiet() and count == len(self.engine.requests)
        self.engine.pending.sort(key=lambda waiting: waiting.place)

    def stop_timers(self):
        """The scenes read the list and the phone themselves, so the time of a step does not count."""
        if self.kind == "accounts" and self.editor.connectors.refresh_timer:
            GLib.source_remove(self.editor.connectors.refresh_timer)
            self.editor.connectors.refresh_timer = 0
        if self.kind == "phone" and self.editor.poll_timer is not None:
            GLib.source_remove(self.editor.poll_timer)
            self.editor.poll_timer = GLib.timeout_add_seconds(100_000, lambda: False)

    def clipboard(self):
        texts = []
        def read(clipboard, result):
            try:
                texts.append(clipboard.read_text_finish(result))
            except GLib.Error:
                texts.append(None)
        Gdk.Display.get_default().get_clipboard().read_text_async(None, read)
        tools.wait_until(lambda: texts)
        return texts[0]

    def window_tree(self):
        lines = tools.tree(self.window)
        if self.kind == "accounts":
            # 1.26.0 never frees the row of an account that is gone, so its closed app list still has a controller on the window. The port frees it.
            for choice in choices:
                if choice.get_root() is None:
                    lines.remove("0 + GtkGestureClick button=0 propagation-phase=1")
        return lines

    def take(self, step):
        self.sync()
        self.stop_timers()
        tools.settle(self.window)
        count = len(self.engine.requests)
        self.sync()
        if count != len(self.engine.requests):
            tools.settle(self.window)
        requests, calls = sorted(self.engine.requests), self.calls[:]
        self.engine.requests.clear()
        self.engine.step += 1
        self.calls.clear()
        focus, widgets = self.window.get_focus(), self.widgets()
        lines = [*requests, *calls, f"clipboard {self.clipboard()}", f"focus {widgets.index(focus) if focus in widgets else None}",
                 *self.window_tree(), f"picture {tools.picture(self.window)}"]
        # The home folder has another name in each run, and the length of a body counts it.
        self.lines = [re.sub("content-length=[0-9]+", "content-length=<n>", line).replace(HOME, "<home>") if HOME in line else line for line in lines]
        lines = self.lines if FULL or not self.is_random else hashlib.sha256("\n".join(self.lines).encode()).hexdigest()[:16]
        self.steps.append([step, lines])

    # What a scene finds in the window

    def find(self, kind, text, is_all=False):
        numbers = [number for number, widget in enumerate(self.widgets()) if isinstance(widget, kind) and text in names(widget)]
        return numbers if is_all else numbers[-1]

    def click(self, text):
        self.do("click", self.find(Gtk.Button, text))

    def set(self, text, value):
        # The switches of a phone have the same titles as the switches of all phones, which come first.
        self.do("set", self.find(Adw.PreferencesRow, text, is_all=True)[0], "active", value)

    def write(self, title, text):
        self.do("text", self.find(Adw.EntryRow, title), text)

    def reply(self, body, status=200, number=0):
        self.do("answer", number, status, body if isinstance(body, str) else json.dumps(body, ensure_ascii=False))

    def finish(self, result, number=0):
        self.do("finish", number, result)

    def end(self):
        self.do("active", False)
        self.do("close")
        self.window.destroy()
        self.engine.close()
        scenes.append({"name": self.name, "kind": self.kind, "width": self.width, "light": self.is_light, "steps": self.steps})
        print(f"{self.name}: {len(self.steps)} steps", file=sys.stderr)


WIDGET_STEPS = {"click", "row", "text", "enter", "set", "color", "focus", "close dialog"}


def names(widget):
    label = tools.accessible_text(widget, Gtk.AccessibleProperty.LABEL, "")
    texts = [json.loads(label[2:])] if label else []
    if isinstance(widget, Gtk.Button):
        child = widget.get_child()
        texts += [widget.get_label(), widget.get_tooltip_text(), child.get_label() if isinstance(child, Adw.ButtonContent) else None]
        if child and widget.has_css_class("asb-copy-prompt"):
            texts.append(child.get_last_child().get_label())
    if isinstance(widget, Adw.PreferencesRow):
        texts.append(widget.get_title())
    return texts


def scene(name, kind, **options):
    def run(function):
        if WANTED in name:
            this = Scene(name, kind, **options)
            function(this)
            this.end()
    return run


# Profiles

REVISIONS = ["a" * 64, "b" * 64, "c" * 64]


def source(identity, provider="codex", label=None, **fields):
    return {"id": identity, "provider": provider, "label": label or identity.title(), "enabled": True, "dataDir": f"/example/profiles/{identity}", "launcher": "",
            "color": "#8296b4", "showMarker": True, "sessionCount": 3, "status": "ok", **fields}


CODEX = source("codex", builtin=True, label="Personal")
STUDIO = source("studio", "claude-desktop-code", launcher="/example/apps/studio.desktop", projectsDir="/example/transcripts", color="#b28f80", sessionCount=1,
                status="ready", remoteClaude="native")
OFF = source("off", label="Test", enabled=False, color="#a28caa", showMarker=False, sessionCount=0, status="disabled")
OPENCODE = source("opencode", "opencode", label="OpenCode", builtin=True, color="#899e91", sessionCount=2)
AGY = source("antigravity", "antigravity", label="Antigravity CLI", builtin=True, status="error", message="The folder does not open.")
PI = source("pi", "pi", label="Pi", builtin=True, color="#ae9c78")
MCODE = source("mcode", "mcode", label="MiniMax Code", builtin=True, color="no color")
CLAUDE = source("claude", "claude-desktop-code", builtin=True, status="missing folder.", message="Choose a folder. ")
ALL = [CODEX, STUDIO, OPENCODE, AGY, PI, MCODE, CLAUDE, OFF]


def profiles(items, revision=0, **fields):
    return {"changed": True, "sources": items, "maxSources": 8, "revision": REVISIONS[revision], **fields}


def bridge_app(identity, provider, state, **fields):
    return {"sourceId": identity, "label": identity.title(), "provider": provider, "state": state, "version": "0.8.0", "live": 0, "canInstall": True, **fields}


def bridge(*apps):
    return {"api": 1, "machines": [{"machineId": "b", "name": "desk", "isSelf": False, "state": "ok", "apps": []},
                                   {"machineId": "a", "name": "atlas", "isSelf": True, "state": "ok", "apps": list(apps)}]}


READY = bridge(bridge_app("codex", "codex", "ready", live=2), bridge_app("studio", "claude-desktop-code", "missing", version=None),
               bridge_app("opencode", "opencode", "update", version="0.7.0", live=1))
MANY = bridge(bridge_app("codex", "codex", "hooks"), bridge_app("studio", "claude-desktop-code", "unknown"), bridge_app("opencode", "opencode", "old-app"),
              bridge_app("antigravity", "antigravity", "off"), bridge_app("pi", "pi", "conflict", canInstall=False), bridge_app("mcode", "mcode", "update"),
              bridge_app("claude", "claude-desktop-code", "a new state"))


def open_profiles(this, items, states=READY):
    this.do("active", True)
    this.reply(profiles(items))
    this.reply(states)


def open_row(this, title):
    this.do("row", this.find(Adw.ActionRow, title))


@scene("profiles: the first load", "profiles")
def _(this):
    this.do("active", True)
    this.reply({"error": "The profiles do not open."}, 500)
    this.click("Refresh")
    this.reply("no JSON")
    this.click("Refresh")
    this.reply({"sources": {}})
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO]))
    this.reply({"api": 2})
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO]))
    this.reply({"api": 2})
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO], maxSources=2))
    this.reply({"error": "The check failed."}, 500)
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO], maxSources=2))
    this.reply(READY)
    this.click("Refresh")
    this.do("observe", REVISIONS[1])
    this.do("observe", REVISIONS[1])
    this.reply(profiles([CODEX], 1))
    this.reply(READY)
    this.reply(profiles([CODEX], 1))
    this.reply(READY)
    this.do("observe", None)
    this.do("observe", REVISIONS[2])
    this.reply({"error": "Cannot load app sources."}, 500)
    this.do("observe", REVISIONS[2])


for width, is_light in ((560, False), (900, True), (560, True), (900, False)):
    @scene(f"profiles: each profile, {width} px, {'light' if is_light else 'dark'}", "profiles", width=width, is_light=is_light)
    def _(this):
        open_profiles(this, ALL)
        this.do("surfaces", 1)
        for number, item in enumerate(ALL):
            open_row(this, item["label"])
            this.click("Cancel") if number % 2 else this.do("escape", False)
        this.click("Refresh")
        this.reply(profiles(ALL, 1))
        this.reply(MANY)
        for item in ALL:
            open_row(this, item["label"])
        this.do("active", False)
        this.do("active", True)
        this.reply(profiles(ALL[::-1], 1))
        this.reply(READY)
        this.do("surfaces", 0)


@scene("profiles: a new profile", "profiles")
def _(this):
    open_profiles(this, [CODEX, STUDIO])
    this.click("Add a profile")
    this.click("Add")
    this.write("Name", "  Work ")
    this.click("Add")
    this.write("Session folder", "work")
    this.click("Add")
    this.write("Name", "x" * 100)
    this.do("set", this.find(Adw.ComboRow, "App"), "selected", 1)
    this.write("Session folder", " /example/work ")
    this.write("Transcript folder", "transcripts")
    this.click("Add")
    this.write("Transcript folder", "")
    this.do("set", this.find(Adw.ComboRow, "Remote Claude sessions"), "selected", 1)
    this.click("Use Ochre profile color")
    this.do("color", this.find(Gtk.ColorDialogButton, "Profile color for new profile"), "#123456")
    this.do("observe", REVISIONS[1])
    this.reply(profiles([CODEX], 1))
    this.reply(READY)
    this.click("Add")
    this.do("escape", False)
    this.do("escape", True)
    this.do("close dialog", next(number for number, widget in enumerate(this.widgets()) if isinstance(widget, Adw.Dialog)))
    this.reply({"error": "This session store is already registered."}, 400)
    this.click("Add")
    this.reply(profiles([CODEX, source("work", "claude-desktop-code", "x" * 80)], 2))
    this.do("observe", REVISIONS[2])
    this.reply(profiles([CODEX, source("work", "claude-desktop-code", "x" * 80)], 2))
    this.reply(READY)
    this.click("Add a profile")
    this.do("close dialog", next(number for number, widget in enumerate(this.widgets()) if isinstance(widget, Adw.Dialog)))


@scene("profiles: an edit with a conflict", "profiles")
def _(this):
    open_profiles(this, [CODEX, STUDIO, OFF])
    open_row(this, "Studio")
    this.write("Name", "Draft")
    this.do("observe", REVISIONS[1])
    this.reply(profiles([CODEX, STUDIO | {"sessionCount": 7}, OFF], 1))
    this.reply(READY)
    this.do("observe", REVISIONS[2])
    this.reply(profiles([OFF, STUDIO | {"label": "Elsewhere"}, CODEX], 2))
    this.reply(READY)
    this.click("Save")
    this.click("Remove profile")
    this.click("Cancel")
    open_row(this, "Elsewhere")
    this.do("observe", REVISIONS[0])
    this.reply(profiles([OFF, STUDIO, CODEX]))
    this.reply(READY)
    this.do("observe", REVISIONS[1])
    this.reply(profiles([OFF, CODEX], 1))
    this.reply(READY)
    open_row(this, "Test")
    this.set("Show profile dot", True)
    this.do("observe", REVISIONS[2])
    this.reply(profiles([CODEX], 2))
    this.reply(READY)
    this.click("Save")


@scene("profiles: a save and a remove", "profiles", width=560)
def _(this):
    open_profiles(this, [CODEX, STUDIO, OFF, source("last", label="Last")])
    this.do("focus", this.find(Adw.ActionRow, "Test"))
    open_row(this, "Test")
    this.set("Enabled", True)
    this.write("Open with", "/example/apps/a.desktop")
    this.click("Save")
    this.reply({"sources": [CODEX], "revision": REVISIONS[1]})
    this.click("Save")
    this.reply(profiles([CODEX, STUDIO, OFF | {"enabled": True}, source("last", label="Last")], 1))
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO, OFF, source("last", label="Last")], 1))
    this.reply(READY)
    open_row(this, "Last")
    this.click("Remove profile")
    this.do("escape", False)
    this.reply({"error": "The store is in use."}, 409)
    this.click("Remove profile")
    this.reply(profiles([CODEX, STUDIO, OFF], 2))
    open_row(this, "Studio")
    this.click("Remove profile")
    this.reply(profiles([CODEX, OFF]))
    open_row(this, "Test")
    this.click("Cancel")
    this.click("Add a profile")
    this.click("Cancel")
    open_row(this, "Personal")
    this.do("active", False)
    this.do("active", True)
    this.reply(profiles([]))
    this.reply(READY)
    this.do("active", False)


@scene("profiles: a refused save and a new profile", "profiles")
def _(this):
    open_profiles(this, [CODEX, OFF])
    open_row(this, "Test")
    this.write("Open with", "/example/apps/a.desktop")
    this.click("Save")
    this.do("active", False)
    this.do("active", True)
    this.reply({"error": "This session store is already registered."}, 400)
    this.reply(profiles([CODEX, OFF]))
    this.reply(READY)
    this.click("Cancel")
    this.click("Add a profile")
    this.write("Name", "New")
    this.write("Session folder", "/new")
    this.write("Open with", "/example/apps/b.desktop")
    this.click("Add")
    this.reply(profiles([CODEX, source("new", label="New")], 1))
    open_row(this, "New")


@scene("profiles: the last profile goes", "profiles")
def _(this):
    open_profiles(this, [OFF])
    open_row(this, "Test")
    this.click("Remove profile")
    this.reply({"changed": True, "sources": [], "revision": 5})
    this.click("Add a profile")
    this.write("Name", "One")
    this.write("Session folder", "~/scene")
    this.click("Add")


@scene("profiles: the installs", "profiles")
def _(this):
    open_profiles(this, ALL)
    open_row(this, "Studio")
    this.click("Install")
    this.reply({"ok": True, "output": "done"})
    this.reply(READY)
    this.click("Install")
    this.reply({"ok": False, "output": "\n".join(f"line {number}" for number in range(20)) + "\r\nlast\x0bline\n"})
    this.click("Refresh")
    this.reply(READY)
    this.reply(profiles(ALL))
    this.reply(READY)
    this.click("Install")
    this.reply({"error": "ASB Bridge is not here."}, 500)
    this.reply(READY)
    this.click("Install")
    this.reply({"ok": 1})
    this.reply(READY)
    this.click("Cancel")
    open_row(this, "OpenCode")
    this.click("Update")
    this.click("Cancel")
    open_row(this, "Studio")
    this.reply({"ok": True})
    this.reply(READY)
    this.click("Install")
    this.click("Cancel")
    this.reply({"ok": False})
    this.click("Refresh")


@scene("profiles: the file choosers", "profiles")
def _(this):
    open_profiles(this, [CODEX, STUDIO, OPENCODE])
    open_row(this, "Studio")
    this.click("Choose session folder")
    this.do("observe", REVISIONS[1])
    this.do("chosen", 0, "/example/scene/folder")
    this.reply(profiles([CODEX, STUDIO, OPENCODE], 1))
    this.reply(READY)
    this.click("Choose session folder")
    this.do("chosen", 0, "dismissed")
    for text in ("~/scene/app", "~", "", "  /  ", "~nobody-here/x", "app", "/no folder/here/x"):
        this.write("Open with", text)
        this.click("Choose app launcher")
        this.do("chosen", 0, "cancelled")
        this.write("Transcript folder", text)
        this.click("Choose transcript folder")
        this.do("chosen", 0, "failed")
    this.click("Choose app launcher")
    this.do("chosen", 0, "https://example.net/app")
    this.click("Choose app launcher")
    this.do("chosen", 0, "missing")
    this.click("Choose app launcher")
    this.click("Refresh")
    this.do("cancel dialogs")
    this.do("chosen", 0, "/example/late")
    this.reply(profiles([CODEX, STUDIO, OPENCODE], 1))
    this.reply(READY)
    this.click("Choose app launcher")
    this.do("escape", False)
    this.do("chosen", 0, "/example/late")
    open_row(this, "Studio")
    this.click("Choose app launcher")


@scene("profiles: a chosen folder that is not UTF-8", "profiles")
def _(this):
    open_profiles(this, [CODEX, STUDIO])
    open_row(this, "Studio")
    for uri in ("file:///example/caf%E9/x", "file:///example/%F0%9F%A6%80%E2%82/x%FF", "file:///example/caf%C3%A9/x"):
        this.click("Choose session folder")
        this.do("chosen", 0, uri)


@scene("profiles: a path that the system refuses", "profiles")
def _(this):
    open_profiles(this, [CODEX, STUDIO])
    for number, (title, text, button) in enumerate((("Session folder", "/" + "a" * 300, "Choose session folder"),
                                                    ("Open with", f"/{'a' * 300}/x", "Choose app launcher")), 1):
        open_row(this, "Studio")
        this.write(title, text)
        this.click(button)
        # No file chooser opens, and the page waits.
        this.click(button)
        this.do("observe", REVISIONS[number])
        this.do("escape", False)
        this.reply(profiles([CODEX, STUDIO], number))
        this.reply(READY)


@scene("profiles: late replies", "profiles")
def _(this):
    this.do("active", True)
    this.do("active", False)
    this.reply(profiles([CODEX, STUDIO]))
    this.do("active", True)
    this.do("active", False)
    this.do("active", True)
    this.reply(READY)
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO]))
    this.reply(READY)
    open_row(this, "Studio")
    this.click("Install")
    this.click("Refresh")
    this.reply(profiles([CODEX, STUDIO], 1), number=1)
    this.reply({"ok": True})
    this.reply(READY)
    this.reply(READY)
    this.do("owner closed")
    this.click("Refresh")


# AI accounts

def account(label="work", app="chatgpt", **fields):
    app_name = {"chatgpt": "ChatGPT", "claude-duet": "Claude Duet", "other": "Other"}.get(app, "New app")
    return {"label": label, "app": app, "appName": app_name, "title": label.title(), "message": True, "deviceId": "000000000002", "deviceMissing": False,
            "lastRequestAtMs": 0, "requestCount": 0, "lastClient": None, "clientMismatch": False, **fields}


URL = "https://pc.example.net/mcp/0123456789abcdef0123456789abcdef"
DUET = account("duet-1", "claude-duet", title="Duet 1", lastRequestAtMs=NOW - 2 * MINUTE, requestCount=12, lastClient="claude-ai")
WORK = account(lastClient="claude-ai", clientMismatch=True)
OLD = account("old", "other", title="Old <b>tool</b>", deviceId="00000000ffff", deviceMissing=True)
FUTURE = account("new", "new-app", title="N" * 40, lastRequestAtMs=NOW - 3 * 86_400_000, requestCount=1, clientMismatch=True)


def accounts(*items, **fields):
    return {"publicUrl": "https://pc.example.net", "publicUrlSource": "saved", "port": 4631, "running": True, "accounts": list(items), **fields}


def tunnel(funnel="off", following="sign-in", platform="linux", **fields):
    return {"platform": platform, "next": following, "funnel": funnel, **fields}


PHONES = {"devices": [], "addresses": [], "message": True}


def open_accounts(this, *items, state=None, phone=PHONES, **fields):
    this.do("active", True)
    this.reply(phone)
    this.finish(accounts(*items, **fields))
    this.finish(state or tunnel())


def after_action(this, *items, state=None, **fields):
    """The list and the public address after an action"""
    this.finish(accounts(*items, **fields))
    this.finish(state or tunnel())


@scene("accounts: the first load", "accounts")
def _(this):
    this.do("active", True)
    this.finish("asb connector: cannot read the connector configuration")
    this.finish("asb connector: no tailscale")
    this.reply({"error": "Phone access does not open."}, 500)
    this.do("refresh")
    this.finish(accounts(publicUrl=None, publicUrlSource=None, running=False))
    this.finish(tunnel(platform="unsupported", following="unsupported"))
    this.do("refresh")
    this.finish(accounts(WORK, publicUrlSource=None))
    this.finish(tunnel("on", "done", publicUrl="https://pc.example.net"))
    this.do("active", False)
    this.do("active", True)
    this.reply({"devices": 5})
    this.finish(accounts(WORK))
    this.do("active", False)
    this.finish(tunnel())
    this.do("active", True)
    this.reply({**PHONES, "message": False})
    this.finish(accounts(WORK))
    this.finish(tunnel())


for width, is_light in ((560, True), (900, False)):
    @scene(f"accounts: 0, 1, and 4 accounts, {width} px", "accounts", width=width, is_light=is_light)
    def _(this):
        open_accounts(this)
        this.do("refresh")
        this.finish(accounts(WORK))
        this.finish(tunnel())
        this.do("refresh")
        this.finish(accounts(DUET, WORK, OLD, FUTURE, running=False))
        this.finish(tunnel("on", "done", publicUrl="https://pc.example.net:8443"))
        this.do("inbox", [{"label": "work", "waiting": 2, "oldestAtMs": NOW - 12 * MINUTE}, {"label": "old", "waiting": 1, "oldestAtMs": NOW}])
        this.do("set", this.find(Adw.ExpanderRow, "ChatGPT · Work"), "expanded", True)
        this.do("refresh")
        this.finish(accounts(DUET, WORK | {"lastRequestAtMs": NOW - MINUTE, "requestCount": 1, "clientMismatch": False}, OLD, FUTURE))
        this.finish(tunnel("on", "done", publicUrl="https://pc.example.net:8443"))
        this.do("inbox", [])
        this.do("refresh")
        this.finish(accounts(DUET, WORK | {"title": "Work 2"}))
        this.finish(tunnel())


@scene("accounts: each command", "accounts")
def _(this):
    open_accounts(this, DUET, WORK)
    row = lambda text: f"{text} (ChatGPT · Work)"
    this.click(row("Copy URL"))
    this.click(row("Test"))
    this.finish({"label": "work", "url": URL})
    after_action(this, DUET, WORK)
    this.click(row("Copy URL"))
    this.finish({"label": "work", "url": None})
    after_action(this, DUET, WORK)
    steps = [{"step": "local", "ok": True, "detail": "The connector answers with 4 tools."}, {"step": "public", "ok": False, "detail": "TLS failed: <expired>."}]
    for found in (steps, steps[:1]):
        this.click(row("Test"))
        this.finish({"accounts": [{"label": "duet-1", "steps": []}, {"label": "work", "ok": False, "steps": found}]})
        after_action(this, DUET, WORK)
    this.click(row("Test"))
    this.finish({"accounts": []})
    after_action(this, DUET, WORK)
    this.click(row("Test"))
    this.finish("asb connector: the test did not end")
    after_action(this, DUET, WORK)
    this.click(row("Rotate URL"))
    this.finish({"label": "work", "url": URL.replace("0123", "4567")})
    after_action(this, DUET, WORK)
    this.click(row("Rotate URL"))
    this.finish({"label": "work", "url": ""})
    after_action(this, DUET, WORK)
    this.do("set", this.find(Adw.ExpanderRow, "ChatGPT · Work"), "expanded", True)
    this.do("text", this.find(Adw.EntryRow, row("Rename")), "")
    this.do("enter", this.find(Adw.EntryRow, row("Rename")))
    this.do("text", this.find(Adw.EntryRow, row("Rename")), "  New title ")
    this.do("set", this.find(Gtk.DropDown, row("App")), "selected", 2)
    this.click(row("Save"))
    this.finish({"label": "work"})
    after_action(this, DUET, WORK | {"title": "New title", "app": "other", "appName": "Other"})
    this.click("Remove (Other · New title)")
    this.finish({"removed": ["work"]})
    this.finish(accounts(DUET))
    this.do("active", False)
    this.do("active", True)


@scene("accounts: a new account and the public address", "accounts", width=560)
def _(this):
    open_accounts(this, publicUrl=None, publicUrlSource=None)
    this.do("set", this.find(Adw.ExpanderRow, "Add account"), "expanded", True)
    for number, reply in enumerate((URL, None, URL)):
        this.do("text", this.find(Adw.EntryRow, "Title (Add account)"), "  Personal  ")
        this.do("set", this.find(Gtk.DropDown, "App (Add account)"), "selected", number)
        this.click("Add (Add account)") if number else this.do("enter", this.find(Adw.EntryRow, "Title (Add account)"))
        this.finish({"label": "personal", "url": reply})
        after_action(this)
        this.do("set", this.find(Adw.ExpanderRow, "Add account"), "expanded", True)
    this.do("text", this.find(Adw.EntryRow, "Title (Add account)"), "é" * 50)
    entry = "New public address (AI accounts)"
    this.do("enter", this.find(Adw.EntryRow, entry))
    this.do("text", this.find(Adw.EntryRow, entry), " https://pc.example.net ")
    this.click("Save (AI accounts)")
    this.finish("asb connector: the address is not valid")
    after_action(this)
    this.do("enter", this.find(Adw.EntryRow, entry))
    this.finish({})
    after_action(this)
    this.click("Clear (AI accounts)")
    this.finish({})
    after_action(this, publicUrl=None)


@scene("accounts: the tunnel", "accounts")
def _(this):
    open_accounts(this)
    plan = lambda name: {"next": name, "text": f"The step {name}.", "commands": [["pkexec", "apt-get", "update"], ["pkexec", name]]}
    this.click("Set up public address (AI accounts)")
    this.finish(plan("install"))
    after_action(this, state=tunnel(following="install"))
    this.click("Cancel (Public address)")
    this.click("Set up public address (AI accounts)")
    this.finish(plan("install"))
    after_action(this, state=tunnel(following="start"))
    this.click("Set up public address (AI accounts)")
    this.finish(plan("start"))
    after_action(this, state=tunnel(following="start"))
    this.click("Run step (Public address)")
    this.finish({"done": "start", "url": None, "next": "sign-in"})
    this.finish(plan("sign-in"))
    after_action(this, state=tunnel(following="sign-in"))
    this.click("Run step (Public address)")
    this.finish({"done": "sign-in", "url": "https://login.tailscale.com/private", "next": "sign-in"})
    after_action(this, state=tunnel(following="sign-in"))
    this.click("Continue (Public address)")
    this.finish(tunnel(following="funnel"))
    this.finish(plan("funnel"))
    after_action(this, state=tunnel(following="funnel"))
    this.click("Run step (Public address)")
    this.finish({"done": "funnel", "url": " HTTPS://login.tailscale.com/f\n", "next": "funnel"})
    after_action(this, state=tunnel(following="funnel"))
    this.click("Continue (Public address)")
    this.finish(tunnel("on", "done", publicUrl="https://pc.example.net:8443"))
    after_action(this, state=tunnel("on", "done", publicUrl="https://pc.example.net:8443"))
    this.click("Stop public address (AI accounts)")
    this.finish({"stopped": True})
    after_action(this, state=tunnel(following="funnel"))
    this.click("Set up public address (AI accounts)")
    this.finish(plan("funnel"))
    after_action(this, state=tunnel(following="funnel"))
    this.click("Run step (Public address)")
    this.finish({"done": "funnel", "url": None, "next": "done", "publicUrl": "https://pc.example.net"})
    after_action(this, state=tunnel("on", "done", publicUrl="https://pc.example.net"))
    this.click("Set up public address (AI accounts)")
    this.finish({"next": "done"})
    after_action(this)
    this.click("Set up public address (AI accounts)")
    this.finish(plan("funnel"))
    after_action(this, state=tunnel("on", "done", publicUrl="https://pc.example.net"))
    this.click("Set up public address (AI accounts)")
    this.finish(plan("sign-in"))
    this.do("active", False)
    this.do("active", True)


@scene("accounts: the last account goes", "accounts")
def _(this):
    is_on = tunnel("on", "done", publicUrl="https://pc.example.net")
    open_accounts(this, WORK, state=is_on)
    this.click("Remove (ChatGPT · Work)")
    this.finish({"removed": ["work"]})
    after_action(this, state=is_on)
    this.do("refresh")
    this.finish("asb connector: busy")
    this.finish(is_on)
    this.do("refresh")
    this.finish(accounts())
    this.finish(is_on)
    this.do("click", this.find(Gtk.Button, "Stop public address (AI accounts)"))
    this.finish("asb connector: cannot stop Funnel")
    after_action(this, state=tunnel(platform="unsupported", following="unsupported"))


BAD_VALUES = (None, 5, True, "", "text", [], {}, [5], [None], ["text"])


@scene("accounts: bad replies", "accounts")
def _(this):
    open_accounts(this, WORK)
    without = lambda reply, key: {name: value for name, value in reply.items() if name != key}
    used = WORK | {"lastRequestAtMs": NOW - MINUTE, "requestCount": 3}
    lists = [without(accounts(WORK), key) for key in accounts()] + [accounts(without(item, key)) for item in (used, WORK, OLD) for key in item]
    lists += [accounts(WORK | {key: value}) for key in ("label", "appName", "title") for value in (None, 5)]
    lists += [accounts(used | {"lastRequestAtMs": "text"})] + [accounts(used | {"lastClient": 5}), accounts(5), accounts("text")]
    lists += [accounts(accounts=value) for value in (None, 5, {}, "text")] + [accounts(publicUrl=5), accounts(port=None)]
    for reply in lists:
        this.do("refresh")
        this.finish(reply)
        this.finish(tunnel())
    states = [tunnel("on", "done", publicUrl="https://pc.example.net"), tunnel()]
    states = [without(state, key) for state in states for key in state]
    states += [tunnel("on", "done", publicUrl=address) for address in (None, 5, "http://pc.example.net", "https://pc.example.net/mcp/x", "https://", "https://a:b",
                                                                      "https://a:1\n", "https://a:1", "https://é.net", "https://a:")]
    states += [tunnel(platform="windows"), tunnel(platform=None, following=None), {}]
    this.click("Set up public address (AI accounts)")
    this.finish({"next": "sign-in", "text": "Text", "commands": []})
    after_action(this, WORK)
    for state in states:
        this.do("refresh")
        this.finish(accounts(WORK))
        this.finish(state)
    for port in ({}, {"port": None}):
        this.do("refresh")
        this.finish(accounts(WORK, **port))
        this.finish(tunnel(platform="unsupported", following="unsupported"))
    this.do("refresh")
    this.finish(accounts(WORK))
    this.finish(tunnel())
    plan = {"next": "start", "text": "Text", "commands": [["a", "b"], []]}
    plans = [without(plan, key) for key in plan] + [plan | {"text": None}, plan | {"text": 5}, plan | {"commands": 5}, plan | {"commands": [5]}, plan | {"commands": [["a", 5]]},
                                                    plan | {"next": None}, plan]
    for reply in plans:
        this.click("Set up public address (AI accounts)")
        this.finish(reply)
        after_action(this, WORK, state=tunnel(following="start"))
    step = {"done": "funnel", "url": "https://login.tailscale.com/x", "next": "funnel"}
    done = {"done": "funnel", "url": None, "next": "done", "publicUrl": "https://pc.example.net"}
    results = [without(step, key) for key in step] + [without(done, key) for key in done] + [step | {"done": "start"}, step | {"done": None}, step | {"url": "http://a"},
               step | {"url": "x"}, done | {"publicUrl": "no"}]
    for reply in results:
        this.click("Run step (Public address)")
        this.finish(reply)
        if this.commands[0][0] == ["tunnel", "plan"]:
            this.finish(plan)
        after_action(this, WORK, state=tunnel(following="start"))
        this.click("Set up public address (AI accounts)")
        this.finish(plan)
        after_action(this, WORK, state=tunnel(following="start"))
    tests = {"accounts": [{"label": "work", "steps": [{"ok": True, "detail": "One"}]}]}
    for reply in (tests, {}, {"accounts": 5}, {"accounts": [{}]}, {"accounts": [5]}, {"accounts": [{"label": "work"}]}, tests, {"accounts": [{"label": "work", "steps": [{"ok": True}]}]},
                  {"accounts": [{"label": "work", "steps": [{"detail": "x"}]}]}, {"accounts": [{"label": "work", "steps": [{"ok": 1, "detail": 5}]}]}, tests):
        this.click("Test (ChatGPT · Work)")
        this.finish(reply)
        after_action(this, WORK)
    this.click("Copy URL (ChatGPT · Work)")
    this.finish({})
    after_action(this, WORK)


@scene("accounts: the prompt button", "accounts")
def _(this):
    open_accounts(this, WORK)
    this.do("inbox", [{"label": "work", "waiting": 1, "oldestAtMs": NOW - 100 * MINUTE}])
    this.click("Copy prompt")
    this.do("wait", 2200)


# Phone

LAN = {"address": "192.168.50.4", "interface": "enp0s1", "kind": "lan"}
ZEROTIER = {"address": "10.147.17.4", "interface": "zt0", "kind": "zerotier"}
TAILSCALE = {"address": "100.101.102.103", "interface": "ts0", "kind": "tailscale"}
PIXEL = {"id": "012345abcdef", "name": "Pixel", "createdAtMs": NOW - 90_000 * MINUTE, "lastSeenAtMs": NOW - 5 * MINUTE, "answer": True, "approve": True, "message": True}
OLDER = {"id": "a/b c", "name": "Old <b>phone</b> with a very long name that does not fit on one line of the list", "createdAtMs": 0, "message": False}
CONNECTOR = {"id": "000000000002", "name": "Claude connector (work)", "createdAtMs": NOW}


def phone(**fields):
    return {"enabled": True, "bindAddresses": [LAN["address"]], "port": 4630, "addresses": [LAN, ZEROTIER], "listening": [LAN], "running": True, "error": "", "warning": "",
            "fingerprint": "abcd1234" * 8, "devices": [], "pairing": {"expiresAtMs": 0}, "sendText": True, "answer": True, "approve": False, "message": True,
            "claudeHook": [{"dir": "<home>/.claude", "state": "installed"}, {"dir": "/srv/claude", "state": "other launcher"}],
            "codexHook": [{"dir": "<home>", "state": "not installed"}], **fields}


FILES = {"count": 2, "bytes": 4096}


def open_phone(this, files=FILES, **fields):
    this.do("active", True)
    this.reply(phone(**fields))
    this.reply(files)


for width, is_light in ((560, True), (900, False)):
    @scene(f"phone: the states, {width} px", "phone", width=width, is_light=is_light)
    def _(this):
        this.do("active", True)
        this.reply({"error": "Phone access does not open."}, 500)
        this.click("Retry")
        this.reply({"devices": []})
        this.click("Retry")
        this.reply(phone(enabled=False, running=False, listening=[], sendText=False, answer=True, approve=True, bindAddresses=[], claudeHook=None, codexHook=None))
        this.reply({"error": "Not found"}, 404)
        fields = {"addresses": [], "listening": [], "running": False, "fingerprint": ""}
        for state in (fields, fields | {"error": "The port is in use.", "warning": "Old settings."}, {"addresses": [ZEROTIER, TAILSCALE], "listening": [ZEROTIER, TAILSCALE]},
                      {"addresses": [LAN], "devices": [PIXEL]}, {"devices": [PIXEL, CONNECTOR, OLDER], "error": "One address does not answer."}, {"devices": [CONNECTOR]}):
            this.do("active", False)
            this.do("active", True)
            this.reply(phone(**state))
            this.reply(FILES)
        this.do("active", False)
        this.do("active", True)
        this.reply({"devices": [], "addresses": []})
        this.reply({"count": "2"})


@scene("phone: the settings", "phone")
def _(this):
    open_phone(this, devices=[PIXEL])
    this.set("Send message text to phones", False)
    this.set("Send message text to phones", True)
    this.set("Approve requests from phones", True)
    this.set("Answer questions from phones", False)
    this.set("Answer questions from phones", True)
    this.set("Allow phone access", False)
    this.do("set", this.find(Adw.SpinRow, "Port"), "value", 4700)
    checks = [number for number, widget in enumerate(this.widgets()) if isinstance(widget, Gtk.CheckButton)]
    this.do("set", checks[1], "active", True)
    this.do("active", False)
    this.do("active", True)
    this.reply(phone(addresses=[TAILSCALE], devices=[PIXEL]))
    this.reply(FILES)
    this.click("Apply")
    this.reply({"error": "The port is not free."}, 400)
    this.click("Apply")
    this.reply(phone(port=4701, warning="Restart the engine.", devices=[PIXEL]))
    this.reply(FILES)
    this.do("active", False)
    this.do("active", True)
    this.reply(phone(port=4702, message=False, bindAddresses=[]))
    this.reply(FILES)
    without_message = phone()
    del without_message["message"]
    this.do("active", False)
    this.do("active", True)
    this.reply(without_message)
    this.reply(FILES)
    this.click("Apply")


@scene("phone: the paired phones", "phone")
def _(this):
    open_phone(this, devices=[PIXEL, OLDER], approve=True)
    title = "Approve requests from phones (Pixel)"
    this.set(title, False)
    this.reply({"error": "Cannot save."}, 500)
    this.set(title, False)
    this.reply(phone(devices=[PIXEL | {"approve": False}, OLDER], approve=True))
    this.set("Send messages from phones (" + OLDER["name"] + ")", True)
    this.reply(phone(devices=[PIXEL, OLDER | {"message": True}], approve=True, warning="A warning."))
    this.do("focus", this.find(Gtk.Button, "Remove " + OLDER["name"]))
    this.click("Remove " + OLDER["name"])
    this.reply(phone(devices=[PIXEL]))
    this.click("Remove Pixel")
    this.reply({"devices": 5, "addresses": []})


@scene("phone: the files", "phone")
def _(this):
    open_phone(this)
    this.click("Delete phone files now")
    this.click("Cancel")
    this.click("Delete phone files now")
    this.click("Delete")
    this.reply({"error": "The folder is in use."}, 500)
    this.click("Delete phone files now")
    this.click("Delete")
    this.reply({"count": 0, "bytes": 0})
    this.reply({"count": 1, "bytes": 1536 * 1024})
    this.click("Delete phone files now")
    this.do("active", False)
    this.do("active", True)
    this.reply(phone())
    this.reply({"count": 0, "bytes": 0})
    for files in ({"count": True, "bytes": 5}, {"count": -1, "bytes": 5}, {"count": 3, "bytes": 1023}):
        this.do("active", False)
        this.do("active", True)
        this.reply(phone())
        this.reply(files)
    this.click("Delete phone files now")
    this.do("close dialog", next(number for number, widget in enumerate(this.widgets()) if isinstance(widget, Adw.AlertDialog)))
    this.click("Delete phone files now")


CODE = {"uri": "asb://pair?v=1&host=192.168.50.4&port=4630&token=0123456789abcdef0123456789abcdef&pin=" + "ab" * 32, "expiresAtMs": NOW + 10 * MINUTE}


@scene("phone: the pairing", "phone")
def _(this):
    open_phone(this, devices=[PIXEL])
    for bad in ({}, {"uri": "https://a", "expiresAtMs": NOW + 1}, CODE | {"expiresAtMs": NOW}, CODE | {"expiresAtMs": True}, CODE | {"expiresAtMs": NOW + 1000.5}, CODE | {"uri": 5}):
        this.click("Pair a phone")
        this.reply(bad)
    paired = {"devices": [PIXEL], "pairing": {"expiresAtMs": CODE["expiresAtMs"]}}
    this.click("Pair a phone")
    this.reply(CODE)
    this.click("Copy link")
    this.do("poll")
    this.do("poll")
    this.reply(phone(**paired))
    this.do("poll")
    this.reply({"error": "ASB is not answering."}, 500)
    this.do("poll")
    this.reply(phone(**paired | {"warning": "A warning.", "port": 4999}))
    this.do("poll")
    this.reply(phone(**paired | {"devices": [PIXEL, OLDER, CONNECTOR | {"id": "new"}]}))
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("poll")
    this.reply(phone(devices=[PIXEL, OLDER], pairing=None))
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("poll")
    this.reply(phone(**paired | {"running": False}))
    this.do("active", False)
    open_phone(this, devices=[PIXEL])
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("poll")
    this.do("clock", 10 * MINUTE)
    this.reply(phone(**paired))
    this.do("clock", 0)
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("clock", 10 * MINUTE)
    this.do("poll")
    this.do("clock", 0)
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("clock", 10 * MINUTE)
    this.click("Copy link")
    this.do("clock", 0)
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("poll")
    this.click("Apply")
    this.reply(phone(**paired), number=0)
    this.reply(phone(**paired), number=0)
    this.reply(FILES)
    this.click("Pair a phone")
    this.reply(CODE)
    this.do("poll")
    this.do("active", False)


# Random steps

class Chance(random.Random):
    def some(self, items):
        return self.sample(items, self.randrange(len(items) + 1))


def random_source(chance, identity):
    item = dict(next(known for known in ALL + [source("work"), source("home", "claude-desktop-code")] if known["id"] == identity))
    for key, values in (("label", ("One", "Two\nlines", "<b>Three</b>")), ("enabled", (True, False)), ("color", ("#404040", "#8296B4", None, "red")), ("showMarker", (True, False)),
                        ("sessionCount", (0, 1, 7)), ("status", ("ok", "ready", "disabled", "a problem", "")), ("message", ("", "Text", "Text. ")),
                        ("remoteClaude", ("auto", "bridge", "native", "new")), ("dataDir", ("/a", "/b"))):
        if chance.random() < .15:
            item[key] = chance.choice(values)
        elif chance.random() < .03:
            item.pop(key, None) if key not in ("label", "enabled") else None
    return item


def profile_reply(chance, waiting):
    route = waiting.path.split("?")[0]
    if chance.random() < .15:
        return chance.choice(((500, {"error": "Made-up error."}), (404, {}), (200, []), (200, {"ok": None, "sources": None})))
    if route == "/api/bridge/install":
        return 200, {"ok": chance.choice((True, True, False)), "output": "\n".join(map(str, range(chance.randrange(16))))}
    identities = [item["id"] for item in ALL] + ["work", "home"]
    if route == "/api/bridge":
        apps = [bridge_app(identity, "codex", chance.choice([*asb.BRIDGE_STATES, "new"]), live=chance.randrange(3), canInstall=chance.random() < .8) for identity in chance.some(identities)]
        return 200, bridge(*apps)
    found = [random_source(chance, identity) for identity in chance.some(identities)[:8]]
    reply = {"changed": chance.random() < .9, "sources": found, "revision": chance.choice([*REVISIONS, None])}
    if chance.random() < .3:
        reply["maxSources"] = chance.choice((1, 4, 8))
    return 200, reply


def phone_reply(chance, waiting):
    if chance.random() < .12:
        return chance.choice(((500, {"error": "Made-up error."}), (404, {}), (200, []), (200, {"devices": []})))
    if waiting.path.startswith("/api/phone/files"):
        return 200, {"count": chance.choice((0, 1, 5)), "bytes": chance.choice((0, 700, 5_000, 3_000_000))}
    if waiting.path == "/api/phone/pairing":
        return 200, CODE
    fields = {key: chance.random() < .5 for key in ("enabled", "sendText", "answer", "approve", "message") if chance.random() < .4}
    if chance.random() < .3:
        fields["port"] = chance.choice((4630, 4700, 5000))
    fields |= {"addresses": chance.some([LAN, ZEROTIER, TAILSCALE]), "bindAddresses": chance.some([item["address"] for item in (LAN, ZEROTIER, TAILSCALE)])}
    devices = [item | {key: chance.random() < .5 for key in chance.some(["answer", "approve", "message"])} for item in chance.some([PIXEL, OLDER, CONNECTOR])]
    pairing = {"expiresAtMs": CODE["expiresAtMs"] if chance.random() < .8 else 0}
    return 200, phone(devices=devices, pairing=pairing, running=chance.random() < .9, warning=chance.choice(("", "", "A warning.")), **fields)


def command_reply(chance, args):
    if chance.random() < .1:
        return chance.choice(("asb connector: made-up error", {}, {"accounts": 5}))
    state = chance.choice((tunnel(), tunnel(following="install"), tunnel(following="funnel"), tunnel("on", "done", publicUrl="https://pc.example.net"),
                           tunnel(platform="unsupported", following="unsupported")))
    if args[0] == "list":
        items = [item | ({"title": "Other title"} if chance.random() < .1 else {}) | ({"lastRequestAtMs": NOW - MINUTE, "requestCount": 2} if chance.random() < .2 else {})
                 for item in ([DUET, WORK, OLD, FUTURE] if chance.random() < .6 else chance.some([DUET, WORK, OLD, FUTURE]))]
        return accounts(*items, running=chance.random() < .8)
    if args[0] == "tunnel":
        following = chance.choice(("install", "start", "sign-in", "funnel", "done"))
        return {"status": state, "stop": {}, "plan": {"next": following, "text": f"The step {following}.", "commands": [["pkexec", following]]},
                "setup": {"done": chance.choice(("sign-in", "funnel")), "url": chance.choice((None, "https://login.tailscale.com/x")), "next": following, "publicUrl": "https://a.net"}}[args[1]]
    if args[0] == "check":
        return {"accounts": [{"label": args[2], "steps": [{"ok": chance.random() < .5, "detail": f"Step {number}"} for number in range(chance.randrange(4))]}]}
    return {"label": "x", "url": chance.choice((URL, None))}


TEXTS = ("", "Work", "  Home ", "/example/x", "~/scene/folder", "https://pc.example.net")


def random_step(chance, this):
    editor, waiting, commands = this.editor, this.engine.pending, this.commands
    if not (editor.active or this.kind != "accounts" and waiting) or chance.random() < .02:
        return "active", not editor.active
    if (waiting or commands) and chance.random() < .6:
        number = chance.randrange(len(waiting) + len(commands))
        if number >= len(waiting):
            number -= len(waiting)
            return "finish", number, command_reply(chance, commands[number][0])
        status, reply = {"profiles": profile_reply, "phone": phone_reply}.get(this.kind, lambda *_args: (200, chance.choice((PHONES, phone(message=False)))))(chance, waiting[number])
        return "answer", number, status, json.dumps(reply)
    if this.choosers and chance.random() < .5:
        return "chosen", 0, chance.choice(("dismissed", "cancelled", "failed", "/example/chosen", "https://example.net/x"))
    if chance.random() < .15:
        return chance.choice({
            "profiles": [("observe", chance.choice(REVISIONS)), ("surfaces", chance.randrange(2)), ("cancel dialogs",)] + [("escape", False)] * (this.kind == "profiles" and editor.dialog is not None and editor.dialog.get_mapped()),
            "accounts": [("refresh",), ("inbox", [{"label": label, "waiting": 1, "oldestAtMs": NOW - 7 * MINUTE} for label in chance.some(["work", "old", "gone"])])],
            "phone": [("poll",) if this.kind == "phone" and editor.pairing_uri else ("clock", 0), ("clock", chance.choice((0, 0, 9 * MINUTE, 10 * MINUTE)))]}[this.kind])
    choices = []
    for number, widget in enumerate(this.widgets()):
        if not widget.get_mapped() or not widget.is_sensitive():
            continue
        if isinstance(widget, Gtk.ColorDialogButton):
            choices.append(("color", number, chance.choice(("#404040", "#8296b4", "#b28f80"))))
        elif isinstance(widget, Gtk.Button) and any(names(widget)) and not isinstance(widget, (Gtk.MenuButton, Gtk.ToggleButton)):
            # The prompt has a timer, and the picker of a color is a window of its own.
            if not widget.has_css_class("asb-copy-prompt") and not isinstance(widget.get_parent(), (Gtk.ColorDialogButton, Gtk.SpinButton)):
                choices.append(("click", number))
        elif isinstance(widget, Adw.EntryRow):
            choices += [("text", number, chance.choice(TEXTS)), ("enter", number)]
        elif isinstance(widget, Adw.SpinRow):
            choices.append(("set", number, "value", chance.choice((4630, 4700, 70_000))))
        elif isinstance(widget, (Adw.SwitchRow, Gtk.CheckButton)):
            choices.append(("set", number, "active", not widget.get_active()))
        elif isinstance(widget, (Adw.ComboRow, Gtk.DropDown)):
            choices.append(("set", number, "selected", chance.randrange(widget.get_model().get_n_items())))
        elif isinstance(widget, Adw.ExpanderRow):
            choices.append(("set", number, "expanded", not widget.get_expanded()))
        elif isinstance(widget, Adw.ActionRow) and widget.get_activatable() and this.kind == "profiles":
            choices += [("row", number)] * 2
    return chance.choice(choices) if choices else ("active", not editor.active)


for kind, seeds in (("profiles", 3), ("accounts", 2), ("phone", 2)):
    for seed in range(seeds):
        @scene(f"{kind}: random steps {seed}", kind, width=560 if seed % 2 else 900, is_light=seed == 2, is_random=True)
        def _(this):
            chance = Chance(this.name + os.environ.get("SEED", ""))
            for _number in range(int(os.environ.get("ASB_PREFERENCES_STEPS", "280"))):
                this.do(*random_step(chance, this))


numbers = {}
for made in scenes:
    made["steps"] = [[step, lines if isinstance(lines, str) else [numbers.setdefault(line, len(numbers)) for line in lines]] for step, lines in made["steps"]]
output = ",\n".join(json.dumps(made, ensure_ascii=False, separators=(",", ":")) for made in scenes)
print(f'{{"scenes": [\n{output}\n], "lines": [\n' + ",\n".join(json.dumps(line, ensure_ascii=False) for line in numbers) + "\n]}")
