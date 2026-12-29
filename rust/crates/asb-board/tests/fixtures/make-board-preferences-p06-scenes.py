#!/usr/bin/env python3
"""Makes board-preferences-p06-scenes.json: the baseline editors of Preferences > Machines, Usage, and Features, step by step.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-preferences-p06-scenes.py [<part of a scene name>]
"""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
import random
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

WANTED = sys.argv[1] if len(sys.argv) > 1 else ""
FULL = bool(os.environ.get("ASB_PREFERENCES_FULL"))
sys.argv = [sys.argv[0], "no scene"]
SPEC = importlib.util.spec_from_file_location("window_scenes", Path(__file__).with_name("make-board-window-scenes.py"))
tools = importlib.util.module_from_spec(SPEC)
with contextlib.redirect_stdout(io.StringIO()):
    SPEC.loader.exec_module(tools)
asb, Adw, Gdk, Gio, GLib, Gtk = tools.asb, tools.Adw, tools.Gdk, tools.Gio, tools.GLib, tools.Gtk
NOW, MINUTE = tools.NOW, tools.MINUTE
Gtk.Settings.get_default().set_property("gtk-overlay-scrolling", False)
open_request = asb.LOCAL_HTTP.open
asb.LOCAL_HTTP = SimpleNamespace(open=lambda request, timeout: open_request(request, timeout=600))
HOME = os.environ["HOME"]
asb.QR_HELP = "Windows shows no QR code. Use Copy link."
Path(HOME, "scene", "folder").mkdir(parents=True)
Path(HOME, "scene", "app").write_text("")
os.chdir(Path(HOME, "scene"))
PROVIDER = Gtk.CssProvider()
Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), PROVIDER, Gtk.STYLE_PROVIDER_PRIORITY_USER + 1)
PROVIDER.load_from_string(json.loads(Path(__file__).with_name("board-widgets.json").read_text())["css"][0])


class Engine:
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
                waiting = SimpleNamespace(
                    place=(engine.step, self.path, self.command), path=self.path,
                    is_answered=threading.Event(), reply=(500, "{}"))
                engine.requests.append(
                    f"{self.command} {self.path} [{headers}] {body.decode()}".replace(
                        f":{engine.server.server_port}", ":<port>"))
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
    return sum("(work)" in thread.name for thread in threading.enumerate())


class Preferences(Adw.Window):
    def __init__(self, width, calls):
        super().__init__(title="Preferences", default_width=width, default_height=700)
        self.closed = False
        self.calls = calls
        self.set_size_request(420, 360)
        self.add_css_class("asb-column-flow")
        self.add_css_class("asb-preferences")
        self.page = Gtk.Box(
            orientation=Gtk.Orientation.VERTICAL, spacing=16,
            margin_top=20, margin_bottom=20, margin_start=20, margin_end=20)
        self.set_content(Gtk.ScrolledWindow(child=self.page, hscrollbar_policy=Gtk.PolicyType.NEVER, vexpand=True))
        self.breakpoint = Adw.Breakpoint.new(Adw.BreakpointCondition.parse("max-width: 600px"))
        self.add_breakpoint(self.breakpoint)

    def show_section(self, name):
        self.calls.append(f"show_section {name}")


EDITORS = {
    "machines": asb.MachinesEditor,
    "backup": asb.UsageBackupEditor,
    "features": asb.FeaturesEditor,
}
WIDGET_STEPS = {"click", "row", "text", "enter", "set", "focus", "close dialog", "response"}
scenes = []


class Scene:
    def __init__(self, name, kind, width=780, is_light=False, is_random=False):
        self.name, self.kind, self.width, self.is_light, self.is_random = name, kind, width, is_light, is_random
        self.steps, self.commands, self.choosers, self.launches, self.file_jobs, self.calls = [], [], [], [], [], []
        tools.NOW = NOW
        tools.STYLE.set_color_scheme(Adw.ColorScheme.FORCE_LIGHT if is_light else Adw.ColorScheme.FORCE_DARK)
        Gtk.Settings.get_default().set_property("gtk-entry-select-on-focus", not is_random)
        self.engine = Engine()
        Gdk.Display.get_default().get_clipboard().set("start")
        self.owner = SimpleNamespace(closed=False, base=self.engine.base)
        self.window = Preferences(width, self.calls)

        asb.Gtk.FileDialog.select_folder = lambda chooser, *args: self.choose(chooser, True, False, *args[:3])
        asb.Gtk.FileDialog.open = lambda chooser, *args: self.choose(chooser, False, False, *args[:3])
        asb.Gtk.FileDialog.save = lambda chooser, *args: self.choose(chooser, False, True, *args[:3])
        asb.Gtk.FileDialog.select_folder_finish = asb.Gtk.FileDialog.open_finish = asb.Gtk.FileDialog.save_finish = (
            lambda chooser, result, *args: self.chosen(chooser, result))
        asb.Gtk.FileLauncher.launch = lambda launcher, *args: self.launch(launcher, *args[:3])
        asb.Gtk.FileLauncher.launch_finish = lambda launcher, result, *args: self.launched(launcher, result)

        self.editor = EDITORS[kind](self.owner, self.window)
        if kind == "features":
            self.editor.runner = lambda args, done: self.run_features(args, done)
        if kind == "backup":
            self.editor.run_file_job = lambda work, path, label_text: self.run_file_job(work, path, label_text)

        self.window.page.append(self.editor)
        self.window.present()
        self.window.set_focus(None)
        self.take(["show"])

    def run_features(self, args, done):
        self.calls.append("asb features " + json.dumps(args, ensure_ascii=False, separators=(",", ":")))
        self.commands.append((args, done))

    def choose(self, chooser, is_folder, is_save, _parent, cancellable, done):
        if is_save:
            name = chooser.get_initial_name() or "None"
            self.calls.append(f"save {chooser.get_title()} {name}")
        else:
            folder = chooser.get_initial_folder()
            folder = folder.get_path().replace(HOME, "<home>").replace(str(Path(HOME).parent), "<run>") if folder else None
            self.calls.append(f"choose {'folder' if is_folder else 'file'} {chooser.get_title()} {folder}")
        self.choosers.append((chooser, cancellable, done))

    def chosen(self, _chooser, result):
        quark, code = {
            "dismissed": (Gtk.dialog_error_quark(), Gtk.DialogError.DISMISSED),
            "failed": (Gtk.dialog_error_quark(), Gtk.DialogError.FAILED),
            "cancelled": (Gio.io_error_quark(), Gio.IOErrorEnum.CANCELLED),
        }.get(result, (None, None))
        if quark:
            raise GLib.Error.new_literal(quark, "The chooser failed.", int(code))
        return Gio.File.new_for_uri(result) if "://" in result else Gio.File.new_for_path(result.replace("<home>", HOME))

    def launch(self, launcher, _parent, cancellable, done):
        path = launcher.get_file().get_path() if launcher.get_file() else None
        self.calls.append(f"launch {path or 'None'}")
        self.launches.append((launcher, cancellable, done))

    def launched(self, _launcher, result):
        if result == "ok":
            return True
        quark, code = {
            "cancelled": (Gio.io_error_quark(), Gio.IOErrorEnum.CANCELLED),
            "failed": (Gio.io_error_quark(), Gio.IOErrorEnum.NOT_SUPPORTED),
        }[result]
        raise GLib.Error.new_literal(quark, "Launch failed.", int(code))

    def run_file_job(self, work, path, label_text):
        editor = self.editor
        if editor.closed or not editor.active or editor.loading:
            return
        editor.generation += 1
        editor.loading = True
        editor.message.set_label(label_text)
        editor.update_controls()
        generation = editor.generation
        kind = "export" if work is asb.export_usage_file else "import"
        self.calls.append(f"file_job {kind} {path}")

        def finished(is_ok, text):
            if editor.closed or editor.owner.closed or not editor.active or generation != editor.generation:
                return
            editor.loading = False
            editor.message.set_label(text)
            editor.update_controls()

        self.file_jobs.append(finished)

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
            case "launched":
                launcher, _cancellable, done = self.launches.pop(args[0])
                done(launcher, args[1])
            case "file_job":
                finished = self.file_jobs.pop(args[0])
                finished(args[1], args[2])
            case "click": widget.emit("clicked")
            case "row": widget.get_parent().emit("row-activated", widget)
            case "text": widget.set_text(args[1])
            case "enter": widget.emit("entry-activated")
            case "set": widget.set_property(args[1], args[2])
            case "focus": widget.grab_focus()
            case "close dialog": widget.force_close()
            case "response":
                widget.emit("response", args[1])
                widget.force_close()
            case "poll": editor.poll()
            case "refresh_now": editor.refresh_due()
            case "clock": tools.NOW = NOW + args[0]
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
        while True:
            tools.wait_until(self.is_quiet)
            count = len(self.engine.requests)
            while GLib.MainContext.default().iteration(False):
                pass
            if self.is_quiet() and count == len(self.engine.requests):
                break
        self.engine.pending.sort(key=lambda waiting: waiting.place)

    def take(self, step):
        self.sync()
        if self.kind == "machines" and self.editor.poll_timer:
            GLib.source_remove(self.editor.poll_timer)
            self.editor.poll_timer = None
        if self.kind == "backup" and self.editor.refresh_timer:
            GLib.source_remove(self.editor.refresh_timer)
            self.editor.refresh_timer = None
        tools.settle(self.window)
        count = len(self.engine.requests)
        self.sync()
        if count != len(self.engine.requests):
            tools.settle(self.window)
        lines = sorted(self.engine.requests)
        self.engine.requests.clear()
        self.engine.step += 1
        lines.extend(self.calls)
        self.calls.clear()
        lines.append("clipboard " + clipboard_text())
        focus = self.window.get_focus()
        found = self.widgets()
        lines.append(f"focus {found.index(focus) if focus in found else None}")
        lines.extend(tools.tree(self.window))
        lines.append("picture " + tools.picture(self.window))
        for index, line in enumerate(lines):
            if HOME in line:
                line = line.replace(HOME, "<home>")
                if "content-length=" in line:
                    before, after = line.split("content-length=", 1)
                    rest = after.lstrip("0123456789")
                    line = f"{before}content-length=<n>{rest}"
                lines[index] = line
        if self.is_random and not FULL:
            digest = hashlib.sha256("\n".join(lines).encode()).hexdigest()[:16]
            self.steps.append([step, digest])
        else:
            self.steps.append([step, lines])

    def find(self, kind, **match):
        for number, widget in enumerate(self.widgets()):
            if isinstance(widget, kind) and all(getattr(widget, f"get_{k}")() == v for k, v in match.items()):
                return number
        raise LookupError(f"no {kind} {match}")

    def close(self):
        self.engine.close()
        self.window.destroy()


def clipboard_text():
    box = [None]
    Gdk.Display.get_default().get_clipboard().read_text_async(
        None, lambda board, result: box.__setitem__(0, board.read_text_finish(result)))
    tools.wait_until(lambda: box[0] is not None)
    return box[0]


def scene(name, kind, width=780, is_light=False, is_random=False):
    def add(work):
        if WANTED and WANTED not in name:
            return work
        started = time.monotonic()
        this = Scene(name, kind, width=width, is_light=is_light, is_random=is_random)
        try:
            work(this)
        finally:
            this.close()
        scenes.append({"name": name, "kind": kind, "width": width, "light": is_light, "steps": this.steps})
        print(f"{name}: {len(this.steps)} steps in {time.monotonic() - started:.2f}s", file=sys.stderr)
        return work
    return add


# Fixtures

FP = "3f9a2c71e0b4d58a6c13f7e29b0d4a8851c6e3f70a9b2d4e8c1f5a7b3e6d9c20"
JOIN_LINK = f"asb://join?v=1&g=7d2e91c4b06fa358&a=lan:192.168.1.10&p=4630&f={FP}&c=Q3vX9kR2mT7wLp4sN8bYc1HfDj6Ga0Ze5Uo&n=atlas"
OWN = {"machineId": "3f9a2c71e0b4d58a", "name": "atlas", "asbVersion": "1.26.0", "asbBuild": "a" * 40, "asbBuildAtMs": 2000,
       "canUpdate": True, "update": {"state": "idle", "error": ""}}
LAPTOP = {**OWN, "machineId": "8c41e9d27b3a05f6", "name": "laptop", "isSelf": False, "online": True, "lastOkAtMs": NOW,
          "asbBuild": "b" * 40, "asbBuildAtMs": 1000, "addresses": [{"kind": "lan", "address": "192.168.1.24"}]}
STUDIO = {**LAPTOP, "machineId": "51b7f0aa3c8e2d9b", "name": "studio", "online": False, "canUpdate": False, "lastOkAtMs": 0}


def group_reply(grouped=True, network=True, phones=None, auto_update=False, board_sync=True, members=None):
    if not grouped:
        return {"groupId": "", "self": OWN, "networkEnabled": network, "members": [], "phones": []}
    return {"groupId": "7d2e91c4b06fa358", "self": OWN, "networkEnabled": network,
            "phones": phones if phones is not None else [{"name": "Pixel 8"}],
            "boardSync": board_sync, "autoUpdate": auto_update,
            "members": members if members is not None else [{**OWN, "isSelf": True, "online": True, "lastOkAtMs": NOW, "addresses": []}, LAPTOP, STUDIO]}


def backup_reply(**changes):
    default = "<home>/.config/asb-test/usage/backups"
    old = NOW - 86_400_000
    return {"enabled": True, "time": "03:00", "keep": 5, "folder": "", "path": default, "defaultPath": default,
            "nextAtMs": NOW + 10 * 86_400_000, "running": False,
            "files": [{"name": "asb-usage-atlas-2025-03-04.json", "date": "2025-03-04", "bytes": 1_234_567, "modifiedAtMs": old},
                      {"name": "asb-usage-atlas-2025-03-03.json", "date": "2025-03-03", "bytes": 512, "modifiedAtMs": old - 86_400_000}],
            "lastError": {"atMs": old, "message": "Disk full."}, **changes}


def features_list(panel_state="off"):
    return {"features": [
        {"id": "phone-answers", "name": "Phone answers", "detail": "Claude hook is on.", "state": "on", "page": "phone", "switch": True},
        {"id": "bridge", "name": "ASB Bridge", "detail": "Install from Profiles.", "state": "off", "page": "profiles", "switch": False},
        {"id": "pi-sessions", "name": "Pi sessions", "detail": "Partly on.", "state": "partial", "page": None, "switch": True},
        {"id": "agy-sessions", "name": "Antigravity sessions", "detail": "Not installed.", "state": "unavailable", "page": None, "switch": True},
        {"id": "panel", "name": "Top-bar panel", "detail": "Panel detail.", "state": panel_state, "page": None, "switch": True},
        {"id": "plain", "name": "Plain info", "detail": "No switch or page.", "state": "off", "page": None, "switch": False},
    ]}


# Fixed scenes

@scene("machines: wide flows", "machines", width=780, is_light=False)
def _(this):
    this.do("active", True)
    this.do("answer", 0, 200, json.dumps({"api": 1, "machines": []}))
    this.do("answer", 0, 500, "{}")
    this.do("click", this.find(Gtk.Button, label="Retry"))
    this.do("answer", 0, 200, json.dumps(group_reply(grouped=False)))
    this.do("click", this.find(Gtk.Button, label="Add a machine"))
    this.do("answer", 0, 200, json.dumps({"link": JOIN_LINK, "fingerprint": FP, "expiresAtMs": NOW + 10 * MINUTE}))
    this.do("click", this.find(Gtk.Button, label="Copy link"))
    this.do("click", this.find(Gtk.Button, label="Cancel"))
    this.do("click", this.find(Gtk.Button, label="Join a group"))
    this.do("text", this.find(Adw.EntryRow, title="Join link"), "bad")
    this.do("text", this.find(Adw.EntryRow, title="Join link"), JOIN_LINK)
    this.do("set", this.find(Gtk.CheckButton, label="It is the same"), "active", True)
    this.do("click", this.find(Gtk.Button, label="Join"))
    this.do("answer", 0, 200, json.dumps({"joined": True}))
    this.do("answer", 0, 200, json.dumps(group_reply(grouped=True)))
    this.do("set", this.find(Adw.SwitchRow, title="Sync pins and marks"), "active", False)
    this.do("answer", 0, 200, json.dumps(group_reply(board_sync=False)))
    this.do("answer", 0, 200, json.dumps(group_reply(board_sync=False)))
    this.do("click", this.find(Gtk.Button, label="Leave the group"))
    this.do("response", this.find(Adw.AlertDialog, heading="Leave the group?"), "cancel")
    this.do("close")


@scene("machines: narrow light", "machines", width=420, is_light=True)
def _(this):
    this.do("active", True)
    this.do("answer", 0, 200, json.dumps({"api": 1, "machines": []}))
    this.do("answer", 0, 200, json.dumps(group_reply(grouped=False, network=False)))
    this.do("click", this.find(Gtk.Button, label="Open Phone settings"))
    this.do("close")


@scene("backup: wide flows", "backup", width=780, is_light=False)
def _(this):
    this.do("active", True)
    this.do("answer", 0, 200, json.dumps(backup_reply()))
    this.do("set", this.find(Adw.SwitchRow, title="Daily backup"), "active", False)
    this.do("set", this.find(Adw.SpinRow, title="Files to keep"), "value", 3.0)
    this.do("click", this.find(Gtk.Button, label="Apply"))
    this.do("answer", 0, 200, json.dumps(backup_reply(enabled=False, keep=3, nextAtMs=None)))
    this.do("click", this.find(Gtk.Button, label="Change…"))
    this.do("chosen", 0, "<home>/scene/folder")
    this.do("click", this.find(Gtk.Button, label="Use"))
    this.do("click", this.find(Gtk.Button, label="Back up now"))
    this.do("answer", 0, 200, json.dumps(backup_reply(made={"name": "a.json", "path": "/a.json", "machines": 2, "hours": 10})))
    this.do("click", this.find(Gtk.Button, label="Export…"))
    this.do("chosen", 0, "<home>/scene/out.json")
    this.do("file_job", 0, True, "Saved the usage of 2 machines (4 hours) to out.json.")
    this.do("click", this.find(Gtk.Button, label="Import…"))
    this.do("chosen", 0, "dismissed")
    this.do("close")


@scene("backup: narrow light", "backup", width=420, is_light=True)
def _(this):
    this.do("active", True)
    this.do("answer", 0, 500, "{}")
    this.do("click", this.find(Gtk.Button, label="Retry"))
    this.do("answer", 0, 200, json.dumps(backup_reply(folder="/srv/b", path="/srv/b", files=[], lastError=None)))
    this.do("close")


@scene("features: wide and narrow", "features", width=780, is_light=False)
def _(this):
    this.do("active", True)
    this.do("finish", 0, features_list())
    switches = [n for n, w in enumerate(this.widgets()) if isinstance(w, Gtk.Switch)]
    this.do("set", switches[3], "active", True)
    this.do("finish", 0, {"results": [{"id": "panel", "result": "done", "detail": "Turned on."}]})
    this.do("finish", 0, features_list("on"))
    this.do("set", switches[0], "active", False)
    this.do("finish", 0, {"results": [{"id": "phone-answers", "result": "failed", "detail": "Failed."}]})
    this.do("finish", 0, "List failed.")
    this.do("click", this.find(Gtk.Button, label="Open"))
    this.do("close")


@scene("features: narrow light", "features", width=420, is_light=True)
def _(this):
    this.do("active", True)
    this.do("finish", 0, "Cannot load.")
    this.do("active", False)
    this.do("active", True)
    this.do("finish", 0, {"features": []})
    this.do("close")


# Random scenes (400+ steps total across machines, backup, features)

class Chance(random.Random):
    def some(self, items):
        return [item for item in items if self.random() < .6]


def random_step(chance, this):
    editor, waiting, commands = this.editor, this.engine.pending, this.commands
    if not editor.active or chance.random() < .03:
        return "active", not editor.active
    if waiting and (len(waiting) >= 3 or chance.random() < .6):
        idx = 0 if len(waiting) >= 3 else chance.randrange(len(waiting))
        route = waiting[idx].path
        if route == "/api/bridge":
            return "answer", idx, 200, json.dumps({"api": 1, "machines": []})
        if route == "/api/group/invite":
            return "answer", idx, 200, json.dumps({"link": JOIN_LINK, "fingerprint": FP, "expiresAtMs": NOW + 10 * MINUTE})
        if route.startswith("/api/group"):
            if chance.random() < .15:
                return "answer", idx, 500, "{}"
            return "answer", idx, 200, json.dumps(group_reply(
                grouped=chance.random() < .6, network=chance.random() < .8,
                auto_update=chance.random() < .5, board_sync=chance.random() < .5))
        default = chance.choice((backup_reply()["defaultPath"], "/srv/default"))
        if route == "/api/usage/backup/now":
            if chance.random() < .2:
                return "answer", idx, 200, json.dumps(backup_reply())
            return "answer", idx, 200, json.dumps(backup_reply(defaultPath=default, made={"name": "a.json", "path": "/a.json", "machines": 1, "hours": 2}))
        if route.startswith("/api/usage/"):
            if chance.random() < .15:
                return "answer", idx, 500, "{}"
            return "answer", idx, 200, json.dumps(backup_reply(
                defaultPath=default, enabled=chance.random() < .7, keep=chance.choice((1, 5, 10)),
                folder=chance.choice(("", "/srv/backups")), lastError=None if chance.random() < .5 else {"atMs": NOW - 1000, "message": "Err."}))
    if commands and chance.random() < .6:
        idx = chance.randrange(len(commands))
        args = commands[idx][0]
        if args[0] == "list":
            if chance.random() < .15:
                return "finish", idx, "List error."
            return "finish", idx, features_list(chance.choice(("on", "off")))
        return "finish", idx, {"results": [{"id": args[1], "result": chance.choice(("done", "failed")), "detail": "Result."}]}
    if this.choosers and chance.random() < .6:
        return "chosen", 0, chance.choice(("dismissed", "failed", "<home>/scene/folder", "https://example.invalid/x"))
    if this.launches and chance.random() < .6:
        return "launched", 0, chance.choice(("ok", "failed", "cancelled"))
    if this.file_jobs and chance.random() < .6:
        return "file_job", 0, chance.random() < .6, chance.choice(("Done.", "Error."))
    if this.kind == "machines" and chance.random() < .12:
        return chance.choice((("poll",), ("clock", chance.choice((0, 10 * MINUTE)))))
    if this.kind == "backup" and chance.random() < .1:
        return ("refresh_now",)

    choices = []
    for number, widget in enumerate(this.widgets()):
        if not widget.get_mapped() or not widget.is_sensitive():
            continue
        if isinstance(widget, Adw.AlertDialog):
            choices.append(("response", number, "cancel"))
        elif isinstance(widget, Gtk.Button) and not isinstance(widget, (Gtk.MenuButton, Gtk.ToggleButton)):
            if not isinstance(widget.get_parent(), Gtk.SpinButton) and (widget.get_label() or widget.get_tooltip_text()):
                choices.append(("click", number))
        elif isinstance(widget, Adw.EntryRow):
            choices.append(("text", number, chance.choice(("", "bad", JOIN_LINK, "laptop", "bad name"))))
        elif isinstance(widget, (Adw.SwitchRow, Gtk.Switch, Gtk.CheckButton)):
            choices.append(("set", number, "active", not widget.get_active()))
        elif isinstance(widget, Adw.SpinRow):
            choices.append(("set", number, "value", chance.choice((1.0, 5.0, 12.0))))
    return chance.choice(choices) if choices else ("active", not editor.active)


for kind, count, width, is_light in (
    ("machines", 150, 780, False),
    ("backup", 150, 780, False),
    ("features", 120, 420, True),
):
    @scene(f"{kind}: random steps", kind, width=width, is_light=is_light, is_random=True)
    def _(this, count=count):
        chance = Chance(this.name + os.environ.get("SEED", ""))
        for _ in range(int(os.environ.get("ASB_PREFERENCES_STEPS", str(count)))):
            this.do(*random_step(chance, this))


numbers = {}
for made in scenes:
    made["steps"] = [[step, lines if isinstance(lines, str) else [numbers.setdefault(line, len(numbers)) for line in lines]] for step, lines in made["steps"]]
output = ",\n".join(json.dumps(made, ensure_ascii=False, separators=(",", ":")) for made in scenes)
print(f'{{"scenes": [\n{output}\n], "lines": [\n' + ",\n".join(json.dumps(line, ensure_ascii=False) for line in numbers) + "\n]}")
