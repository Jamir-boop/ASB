#!/usr/bin/env python3
"""Makes board-start-tray.json: what the tray of ASB 1.26.0 does on a private bus, and the start rules of its board and tray.

    ASB_BASELINE=<checkout of 1.26.0> python3 make-board-start-tray.py > board-start-tray.json
    ... make-board-start-tray.py --compare <asb-tray> [programs] [seed]    runs more random programs on both trays and prints each difference

It needs PyGObject and dbus-daemon. Each tray gets its own bus, home, and engine, never the ones of the user."""
import importlib.util
import json
import os
import random
import re
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

from gi.repository import Gio, GLib

BASELINE = Path(os.environ["ASB_BASELINE"]).resolve()
TOKEN = "ab" * 32
WATCHER, PANEL = "org.kde.StatusNotifierWatcher", "local.asb.AgentSwitchBoard.Panel"
ITEM, MENU = "org.kde.StatusNotifierItem", "com.canonical.dbusmenu"
WATCHER_XML = f"""<node><interface name="{WATCHER}"><method name="RegisterStatusNotifierItem"><arg type="s" direction="in"/></method></interface></node>"""
BUS_CONFIG = """<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig><type>session</type><listen>unix:path=%s</listen><auth>EXTERNAL</auth><policy context="default"><allow send_destination="*" eavesdrop="true"/>
<allow eavesdrop="true"/><allow own="*"/>%s</policy></busconfig>"""
# Installs a seccomp filter that refuses prctl(PR_SET_PDEATHSIG) with EPERM, as a container can, and then starts the program of its arguments.
# The numbers 157 and 0xC000003E are prctl and the processor of x86_64.
REFUSE_DEATH_SIGNAL = """import ctypes, os, struct, sys
code = [(0x20, 0, 0, 4), (0x15, 0, 5, 0xC000003E), (0x20, 0, 0, 0), (0x15, 0, 3, 157), (0x20, 0, 0, 16), (0x15, 0, 1, 1), (6, 0, 0, 0x50001), (6, 0, 0, 0x7FFF0000)]
code = ctypes.create_string_buffer(b"".join(struct.pack("HBBI", *line) for line in code))
libc = ctypes.CDLL(None, use_errno=True)
assert libc.prctl(38, 1, 0, 0, 0) == 0 and libc.prctl(22, 2, struct.pack("HP", 8, ctypes.addressof(code))) == 0, ctypes.get_errno()
assert libc.prctl(1, 15, 0, 0, 0) == -1
os.execvp(sys.argv[1], sys.argv[1:])"""
LAUNCHER = (Path(__file__).resolve().parents[1] / "baseline/launcher.sh").read_text()


class Engine:
    """Answers each route with the raw text that the step gives."""

    def __init__(self):
        self.socket = socket.create_server(("127.0.0.1", 0))
        self.port = self.socket.getsockname()[1]
        self.replies, self.requests, self.active, self.held = {}, [], 0, []
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        while True:
            try:
                client, _address = self.socket.accept()
            except OSError:
                return
            self.active += 1
            threading.Thread(target=self.answer, args=(client,), daemon=True).start()

    def answer(self, client):
        data = b""
        while b"\r\n\r\n" not in data:
            chunk = client.recv(65536)
            if not chunk:
                break
            data += chunk
        head, _, body = data.partition(b"\r\n\r\n")
        lines = head.decode("latin-1").split("\r\n")
        headers = sorted(f"{name.lower()}: {value.strip()}" for name, _, value in (line.partition(":") for line in lines[1:]))
        length = next((int(line.split(": ")[1]) for line in headers if line.startswith("content-length")), 0)
        while len(body) < length:
            chunk = client.recv(65536)
            if not chunk:
                return
            body += chunk
        self.requests.append([lines[0], headers, body.decode("latin-1")])
        reply = self.replies.get(lines[0].split(" ")[1], self.replies.get("*", ok('{"running":false}')))
        if reply == "hang":
            self.held.append(client)
        else:
            if reply == "reset":
                client.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b"\1\0\0\0\0\0\0\0")
            else:
                client.sendall(reply.encode("latin-1"))
            client.close()
        self.active -= 1


def ok(body, status="200 OK"):
    return f"HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n{body}"


class Run:
    """One tray on its own bus. `steps` gives what each step causes."""

    # Seconds with no news at the end of a step. The comparison makes it longer for a second look at a difference.
    quiet = 0.3

    def __init__(self, command, root, program, folder):
        self.command, self.root, self.program, self.folder = command, root, program, folder
        self.engine = Engine()
        self.signals, self.registrations, self.names, self.ended = [], [], {}, None
        (folder / "bin").mkdir()
        for name in ("asb", "bin/systemd-run"):
            (folder / name).write_text(LAUNCHER)
            (folder / name).chmod(0o755)
        (folder / "plain").write_text("no program")
        (folder / "bus.conf").write_text(BUS_CONFIG % (folder / "bus", program.get("policy", "")))
        self.bus = subprocess.Popen(["dbus-daemon", f"--config-file={folder}/bus.conf", "--nofork", "--nopidfile", "--print-address=1"],
                                    stdout=subprocess.PIPE)
        self.bus.stdout.readline()
        self.client = self.connect()
        self.client.signal_subscribe(None, None, None, None, None, Gio.DBusSignalFlags.NONE, self.on_signal)

    def connect(self):
        flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
        return Gio.DBusConnection.new_for_address_sync(f"unix:path={self.folder}/bus", flags, None, None)

    def on_signal(self, _connection, _sender, path, interface, name, parameters):
        if not interface.startswith("org.freedesktop.DBus"):
            self.signals.append([path, interface, name, parameters.print_(True)])

    def clean(self, text):
        for value, name in ((str(self.root), "<root>"), (str(self.folder), "<folder>"), (f"127.0.0.1:{self.engine.port}", "127.0.0.1:<port>"),
                            (f"-{self.pid}-1", "-<pid>-1")):
            text = text.replace(value, name)
        return re.sub(r"Python-urllib/[0-9.]+", "Python-urllib/<version>", text)

    def start(self):
        folder, program = self.folder, self.program
        pid = "$PPID" if program.get("parent") == "shell" else str(os.getpid())
        self.other_engine = None
        if program.get("parent") == "other":
            self.other_engine = subprocess.Popen(["sleep", "100"])
            pid = str(self.other_engine.pid)
        if program.get("parent") == "gone":
            gone = subprocess.Popen(["true"])
            gone.wait()
            pid = str(gone.pid)
        env = {"PATH": f"{folder}/bin:/usr/bin:/bin", "HOME": str(folder), **{f"XDG_{key}_HOME": str(folder / key) for key in ("DATA", "CONFIG", "STATE", "CACHE")}, "XDG_RUNTIME_DIR": str(folder), "LANG": "C.UTF-8",
               "DBUS_SESSION_BUS_ADDRESS": f"unix:path={folder}/bus", "ASB_ENGINE_PID": pid, "ASB_ENGINE_URL": f"http://127.0.0.1:{self.engine.port}",
               "ASB_SOURCE_TOKEN": TOKEN, "ASB_LAUNCHER": f"{folder}/asb"}
        for name, value in program.get("env", {}).items():
            env.pop(name, None)
            if value is not None:
                env[name] = value.replace("<folder>", str(folder))
        assert not env.get("INVOCATION_ID") or env["PATH"].split(":")[0] == str(folder / "bin")
        env = {name.encode(): value.encode() for name, value in env.items()}
        self.engine.replies = {"*": program["first"]} if "first" in program else {}
        # The shell tells the PID before the tray starts. As the engine, it stays the parent.
        wait = 'echo $$; read go; ' + ('exec "$@"' if program.get("parent") != "shell" else
                                       'ASB_ENGINE_PID=$$ "$@" 3>&- <&0 & echo $!; wait')
        output, errors = (open(folder / name, "wb") for name in ("stdout", "stderr"))
        if program.get("full"):
            errors = open("/dev/full", "wb")
        refuse = [sys.executable, "-c", REFUSE_DEATH_SIGNAL] if program.get("refused") else []
        self.tray = subprocess.Popen([*refuse, "sh", "-c", wait, "sh", *self.command], env=env, stdin=subprocess.PIPE, stdout=output,
                                     stderr=errors, cwd=folder)
        read = lambda count: self.wait(lambda: len((folder / "stdout").read_text().split("\n")) > count) and (folder / "stdout").read_text().split()
        self.pid = int(read(1)[0])
        if program.get("taken"):
            self.taken = self.connect()
            self.own(self.taken, f"{ITEM}-{self.pid}-1")
        for step in program.get("before", []):
            self.act(step)
        self.tray.stdin.write(b"go\n")
        self.tray.stdin.flush()
        if program.get("parent") == "shell":
            self.pid = int(read(2)[1])

    def own(self, connection, name):
        return connection.call_sync("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
                                    GLib.Variant("(su)", (name, 4)), None, Gio.DBusCallFlags.NONE, 5000, None)

    def wait(self, is_done, seconds=20):
        end = time.monotonic() + seconds
        while not is_done():
            if time.monotonic() > end:
                return False
            self.turn()
        return True

    @staticmethod
    def turn():
        while GLib.MainContext.default().iteration(False):
            pass
        time.sleep(0.002)

    def settle(self):
        """Waits until nothing new came for a while and each request has its answer."""
        last, since = None, time.monotonic()
        while time.monotonic() - since < self.quiet:
            state = (len(self.engine.requests), self.engine.active, len(self.signals), len(self.registrations), len(list(self.folder.glob("launch-*"))),
                     (self.folder / "stderr").stat().st_size, self.tray.poll())
            if state != last or self.engine.active:
                last, since = state, time.monotonic()
            self.turn()

    def act(self, step):
        kind = step[0]
        if kind == "call":
            _, path, interface, method, arguments = step
            try:
                value = GLib.Variant.parse(None, arguments, None, None)
                reply = self.client.call_sync(f"{ITEM}-{self.pid}-1", path, interface, method, value, None, Gio.DBusCallFlags.NO_AUTO_START, 10000, None)
                return self.clean(reply.print_(True))
            except GLib.Error as error:
                return self.clean(error.message)
        elif kind == "own":
            connection = self.names[step[1]] = self.connect()
            if step[1] == "watcher":
                def called(_connection, _sender, _path, _interface, _method, parameters, invocation):
                    self.registrations.append(parameters.print_(True))
                    if step[2] == "ok":
                        invocation.return_value(None)
                    elif step[2] == "error":
                        invocation.return_dbus_error("org.example.Error", "No icon, please.")
                connection.register_object("/StatusNotifierWatcher", Gio.DBusNodeInfo.new_for_xml(WATCHER_XML).interfaces[0], called, None, None)
            self.own(connection, WATCHER if step[1] == "watcher" else PANEL)
        elif kind == "release":
            self.names.pop(step[1]).close_sync(None)
        elif kind == "signal":
            os.kill(self.pid, getattr(signal, step[1]))
        elif kind == "bus":
            self.client.set_exit_on_close(False)
            self.bus.terminate()
            self.bus.wait()
        elif kind == "engine":
            if self.other_engine:
                self.other_engine.kill()
                self.other_engine.wait()
            else:
                self.tray.kill()
                self.tray.wait()
        elif kind == "wait":
            self.wait(lambda: self.is_ended(), step[1])
        return None

    def is_ended(self):
        if self.program.get("parent") == "shell":
            return not os.path.exists(f"/proc/{self.pid}")
        return self.tray.poll() is not None

    def result(self, step=None, replies=None):
        """What one step causes. The first one is the start."""
        counts = len(self.engine.requests), len(self.signals), len(self.registrations), len(self.errors())
        known = set(self.folder.glob("launch-*"))
        if replies is not None:
            self.engine.replies = replies
        if step is None:
            self.start()
            if "exit" not in self.program:
                self.wait(lambda: self.engine.requests or self.is_ended())
            else:
                self.wait(self.is_ended)
            reply = None
        else:
            reply = self.act(step)
        acted = time.monotonic()
        if any(value == "hang" for value in (replies or {}).values()):
            self.wait(lambda: False, 5.4)
        if step and step[0] in ("signal", "bus", "engine") and not (step[0] == "signal" and self.program.get("parent") == "shell"):
            self.wait(self.is_ended, 8)
        # The death signal ends the tray at once, and the check of the engine only after its 5 s.
        waited = time.monotonic() - acted > 2 if step and step[0] == "engine" else None
        self.settle()
        found = {"reply": reply, "requests": sorted([self.clean(line), [self.clean(item) for item in headers], body]
                                                    for line, headers, body in self.engine.requests[counts[0]:]),
                 "signals": self.signals[counts[1]:], "registrations": [self.clean(text) for text in self.registrations[counts[2]:]],
                 "launches": sorted(self.launch(path) for path in set(self.folder.glob("launch-*")) - known),
                 "errors": sorted(self.clean(line) for line in self.errors()[counts[3]:]), "waited": waited}
        if self.is_ended():
            found["code"] = self.tray.returncode if self.program.get("parent") != "shell" else "gone"
            if step is None:
                # The end of the program can come before the request of its tooltip.
                found["requests"] = []
        return {name: value for name, value in found.items() if value not in (None, [])}

    def errors(self):
        path = self.folder / "stderr"
        text = path.read_text(errors="replace") if path.exists() else ""
        # The port has no traceback, only its last line.
        return [line for line in re.sub(r"Traceback \(most recent call last\):\n(?:[ ].*\n)*", "", text).split("\n") if line]

    def launch(self, path):
        arguments, environment, files, signals = (part.strip("\n").split("\n") for part in path.read_text(errors="replace").split("--\n"))
        files = [line for line in files if not line.endswith(("/asb", "/systemd-run"))]
        return [self.clean("\n".join(part)) for part in (arguments, environment, files, signals)]

    def close(self):
        for process in (self.tray, self.other_engine, self.bus):
            if process and process.poll() is None:
                process.kill()
                process.wait()
        self.tray.stdin.close()
        self.bus.stdout.close()
        self.engine.socket.shutdown(socket.SHUT_RDWR)
        self.engine.socket.close()


def play(command, root, program):
    folder = Path(tempfile.mkdtemp(prefix="asb-tray-"))
    run = Run(command, root, program, folder)
    try:
        results = [run.result()]
        for step, replies in program["steps"]:
            if "code" in results[-1]:
                break
            results.append(run.result(step, replies))
        # The first two lines of stdout are the ones of the shell.
        output = (folder / "stdout").read_text().split("\n")[2 if program.get("parent") == "shell" else 1:]
        return results + [{"stdout": "\n".join(output)}]
    finally:
        run.close()
        shutil.rmtree(folder, ignore_errors=True)


SHOWN = [ok('{"shown":true}')] * 3 + [ok('{"shown":false}')] * 3 + [ok('{"shown":1}'), ok("[]"), ok("NaN"), ok(""), ok('{"shown":true}', "500 No"), "", "reset",
                                                                  ok('{"shown":true} x'), ok('{"shown":true,"shown":false}'), ok('{"shown":true}', "201 Created")]
STOPPED = [ok('{"stopping":true}'), ok("null"), ok(""), ok("<html>"), ok('{"ok":true}x'), ok("{}", "500 Internal Server Error"), ok("{}", "500 Own words"), ok("{}", "500"),
           ok("{}", "403 Forbidden"), ok("{}", "304 Not Modified"), ok("{}", "307 Temporary Redirect"), ok("{}", "999 Odd"), "", "reset", "garbage\r\n\r\n", "garbage",
           "HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\n{}", "HTTP/1.1 204 No Content\r\n\r\n", "HTTP/1.0 200 OK\r\n\r\n{}", "HTTP/1.1 200 OK\r\n\r\n[1,",
           "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{}\r\n0\r\n\r\n", "HTTP/1.1 100 Continue\r\n\r\n" + ok("{}"), ok("\xff\xfe"), ok("\xef\xbb\xbf{}"),
           ok("[" * 100000), ok('"\t"'), ok("{'a': 1}"), ok('{"a":1,}'), ok("\xe9"),
           "HTTP/1.1 302 Found\r\nLocation: /api/other\r\nContent-Length: 0\r\n\r\n"]
PHONES = [ok('{"running":true}')] * 3 + [ok('{"running":false}'), ok('{"running":"yes"}'), ok("[]"), ok(""), ok('{"running":true}', "500 No"), "", "reset"]


def calls(rng):
    number = lambda: rng.choice((0, 1, 2, 3, 4, 5, 6, -1, 2147483647, rng.randrange(-9, 9)))
    numbers = lambda: "@ai [" + ", ".join(str(number()) for _ in range(rng.randrange(5))) + "]"
    name = lambda: rng.choice(('"label"', '"type"', '"children-display"', '"enabled"', '""'))
    names = lambda: "@as [" + ", ".join(name() for _ in range(rng.randrange(3))) + "]"
    # A click on Quit is rare: it can end the program.
    event = lambda: (rng.choice((1, 4, 5, 1, 4, 5, 2, 0, 9, number())), rng.choice(('"clicked"',) * 5 + ('"hovered"', '"opened"', '""')))
    data = lambda: rng.choice(("<''>", "<0>", "<{'a': <1>}>", "<@av []>")) + f", uint32 {rng.choice((0, 1, 4294967295))}"
    properties = lambda interface: rng.choice((ITEM, MENU, "org.example.No") if rng.random() < .2 else (interface,))
    kinds = {"Category": 0, "Id": 0, "Title": 0, "Status": 0, "IconName": 0, "IconThemePath": 0, "ToolTip": 0, "ItemIsMenu": 0, "Menu": 0, "Version": 0, "TextDirection": 0,
             "IconPixmap": 0}
    path, interface = rng.choice((("/StatusNotifierItem", ITEM), ("/MenuBar", MENU)))
    choice = rng.randrange(24)
    if choice < 4:
        return "/StatusNotifierItem", ITEM, rng.choice(("Activate", "Activate", "ContextMenu", "SecondaryActivate")), f"({number()}, {number()})"
    if choice == 4:
        return "/StatusNotifierItem", ITEM, "Scroll", f"({number()}, {rng.choice(('\"vertical\"', '\"\"'))})"
    if choice == 5:
        return "/MenuBar", MENU, "GetLayout", f"({number()}, {number()}, {names()})"
    if choice < 8:
        return "/MenuBar", MENU, "GetGroupProperties", f"({numbers()}, {names()})"
    if choice < 10:
        return "/MenuBar", MENU, "GetProperty", f"({number()}, {name()})"
    if choice < 13:
        item, kind = event()
        return "/MenuBar", MENU, "Event", f"({item}, {kind}, {data()})"
    if choice < 15:
        events = ", ".join("({}, {}, {})".format(*event(), data()) for _ in range(rng.randrange(4)))
        return "/MenuBar", MENU, "EventGroup", f"(@a(isvu) [{events}],)"
    if choice == 15:
        return "/MenuBar", MENU, "AboutToShow", f"({number()},)"
    if choice == 16:
        return "/MenuBar", MENU, "AboutToShowGroup", f"({numbers()},)"
    if choice < 19:
        return path, "org.freedesktop.DBus.Properties", "Get", f'("{properties(interface)}", "{rng.choice(tuple(kinds))}")'
    if choice == 19:
        return path, "org.freedesktop.DBus.Properties", "GetAll", f'("{properties(interface)}",)'
    if choice == 20:
        return path, "org.freedesktop.DBus.Properties", "Set", f'("{interface}", "Status", <"x">)'
    if choice == 21:
        return rng.choice((path, "/", "/Other")), "org.freedesktop.DBus.Introspectable", "Introspect", "()"
    if choice == 22:
        return path, "org.freedesktop.DBus.Peer", "Ping", "()"
    return rng.choice(((path, interface, "Unknown", "()"), ("/StatusNotifierItem", ITEM, "Activate", '("a",)'), ("/MenuBar", ITEM, "Activate", "(0, 0)"),
                       ("/MenuBar", MENU, "Event", "(1,)"), ("/Other", ITEM, "Activate", "(0, 0)"), ("/MenuBar", MENU, "GetLayout", "()"),
                       ("/MenuBar", MENU, "AboutToShow", "(uint32 1,)")))


ENVIRONMENTS = [{}, {"INVOCATION_ID": "a1"}, {"INVOCATION_ID": ""}, {"ASB_BOARD": "0"}, {"ASB_BOARD": ""}, {"ASB_BOARD": "1"}, {"ASB_OPEN_WINDOW": "usage"},
                {"ASB_LAUNCHER": "/made-up/asb"}, {"ASB_LAUNCHER": "<folder>/plain"}, {"ASB_LAUNCHER": "<folder>/bin"}, {"ASB_LAUNCHER": "/made-up/asb", "INVOCATION_ID": "a1"},
                {"PATH": "<folder>/bin:/usr/bin:/made-up", "INVOCATION_ID": "a1", "ASB_NODE": "/n", "ASB_INSTALLED_LAUNCHER": "/i"}, {"http_proxy": "http://127.0.0.1:1"}, {"LANG": "C"},
                {"LANG": None, "LC_MESSAGES": "es_MX.UTF-8", "ASB_LAUNCHER": "/made-up/asb"}, {"LANG": "es_MX.UTF-8", "ASB_LAUNCHER": "/made-up/asb"},
                {"LC_ALL": "C"}, {"LC_ALL": "", "LANG": "xx_XX", "MALLOC_ARENA_MAX": "2"}]


def random_program(rng):
    steps, has = [], set()
    for _ in range(rng.randrange(3, 9)):
        choice, replies = rng.random(), {"/api/phone": rng.choice(PHONES), "/api/engine/show-window": rng.choice(SHOWN), "/api/engine/stop": rng.choice(STOPPED)}
        if choice < .06:
            steps.append([["call", "/MenuBar", MENU, "Event", '(3, "clicked", <"">, uint32 0)'], replies])
        elif choice < .2:
            name = rng.choice(("watcher", "panel"))
            if name in has:
                has.remove(name)
                steps.append([["release", name], replies])
            else:
                has.add(name)
                steps.append([["own", name, rng.choice(("ok", "ok", "error", "none"))], replies])
        else:
            steps.append([["call", *calls(rng)], replies])
    if rng.random() < .3:
        steps.append([["signal", "SIGTERM"], {}])
    return {"env": rng.choice(ENVIRONMENTS), "first": rng.choice(PHONES), "steps": steps}


CLICK = lambda item, event="clicked": ["call", "/MenuBar", MENU, "Event", f'({item}, "{event}", <"">, uint32 0)']
TOOLTIP = ["call", "/StatusNotifierItem", "org.freedesktop.DBus.Properties", "Get", f'("{ITEM}", "ToolTip")']
QUIT, SHOW = "/api/engine/stop", "/api/engine/show-window"


def fixed_programs():
    """The ends of the tray, the names on the bus, and each reply of the engine to a click."""
    term = [["signal", "SIGTERM"], {}]
    yield {"steps": [[CLICK(3), {QUIT: reply}] for reply in STOPPED[2:]] + [[CLICK(3), {QUIT: STOPPED[1]}]]}
    yield {"steps": [[CLICK(item), {SHOW: reply}] for item, reply in zip((1, 4, 5) * 6, SHOWN[2:])] + [term]}
    yield {"steps": [[CLICK(3), {QUIT: "hang"}], [CLICK(4), {SHOW: "hang"}], [TOOLTIP, {}]], "first": "hang"}
    yield {"steps": [[TOOLTIP, {}], [["own", "panel"], {}], [["release", "panel"], {"*": ok('{"running":true}')}], [TOOLTIP, {}], term], "first": ok('{"running":true}')}
    yield {"before": [["own", "watcher", "ok"], ["own", "panel"]], "steps": [[["release", "watcher"], {}], [["own", "watcher", "error"], {}], [["release", "panel"], {}], term]}
    yield {"before": [["own", "watcher", "error"]], "env": {"LANG": "es_MX.UTF-8"}, "steps": [term]}
    yield {"steps": [[["bus"], {}]]}
    yield {"parent": "shell", "steps": [[["engine"], {}]]}
    # This shell starts the tray with a SIGINT that is ignored.
    yield {"parent": "shell", "steps": [[["signal", "SIGINT"], {}], [TOOLTIP, {}], [["engine"], {}]]}
    yield {"steps": [[["signal", "SIGINT"], {}]]}
    yield {"parent": "other", "steps": [[["engine"], {}]]}
    for parent in ("shell", "other"):
        yield {"parent": parent, "refused": True, "steps": [[["engine"], {}]]}
    yield {"parent": "gone", "exit": 0, "steps": []}
    yield {"taken": True, "exit": 1, "steps": []}
    yield {"policy": '<deny own_prefix="org.kde"/>', "exit": 1, "steps": []}
    yield {"full": True, "steps": [[CLICK(3), {QUIT: ""}], term]}
    yield {"env": {"ASB_ENGINE_PID": "9999999999"}, "exit": 1, "steps": []}
    yield {"env": {"ASB_ENGINE_PID": "0"}, "exit": 2, "steps": []}
    yield {"env": {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/made-up/bus"}, "exit": 1, "steps": []}
    yield {"env": {"DBUS_SESSION_BUS_ADDRESS": "made up"}, "exit": 1, "steps": []}
    yield {"env": {"DBUS_SESSION_BUS_ADDRESS": "unix:path=/made-up/bus"}, "full": True, "exit": 120, "steps": []}
    for environment in ENVIRONMENTS:
        yield {"env": environment, "steps": [[CLICK(1), {SHOW: ok("{}")}], [CLICK(5), {SHOW: ok("{}")}], term]}


def baseline_tray():
    spec = importlib.util.spec_from_file_location("asb_tray", BASELINE / "scripts/asb-tray.py")
    tray = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(tray)
    return tray


def settings_cases(tray, rng):
    good = {"ASB_ENGINE_PID": "42", "ASB_ENGINE_URL": "http://127.0.0.1:4629", "ASB_SOURCE_TOKEN": TOKEN, "ASB_LAUNCHER": "/opt/asb/bin/asb"}
    odd = {"ASB_ENGINE_PID": ["", "0", "01", "x", "1 ", "42\n", "\u0664\u0662", "1234567890", "12345678901", "9999999999", "4294967296", "+1", "1_0"],
           "ASB_ENGINE_URL": ["", "http://127.0.0.1:0", "http://127.0.0.1:1", "http://127.0.0.1:99999", "http://127.0.0.1:123456", "http://127.0.0.1:4629/", "http://127.0.0.1:4629\n",
                              "HTTP://127.0.0.1:4629", "https://127.0.0.1:4629", "http://localhost:4629", "http://127.0.0.1:\u0664", "http://127.0.0.1:", "http://127a0.0.1:80"],
           "ASB_SOURCE_TOKEN": ["", "A" * 64, "a" * 63, "a" * 65, "a" * 64 + "\n", "g" * 64, "0123456789abcdef" * 4, "\u0664" * 64],
           "ASB_LAUNCHER": ["", "asb", "./asb", "/", "//asb", " /asb", "~/asb", "/a b/\u00e9"]}
    for name, values in odd.items():
        for value in [None, *values]:
            env = {key: item for key, item in {**good, name: value}.items() if item is not None}
            yield env, tray.engine_settings(env)
    for _ in range(300):
        env = {name: rng.choice([good[name], good[name], good[name], *values]) for name, values in odd.items()}
        yield env, tray.engine_settings(env)


def rule_cases(rng):
    """`prefer_cairo` and `limit_malloc_arenas` of asb-board.py, which starts the board at its import, so its functions run alone."""
    import ast
    from types import SimpleNamespace
    tree = ast.parse((BASELINE / "scripts/asb-board.py").read_text())
    calls = []
    fake = SimpleNamespace(CDLL=lambda _name: SimpleNamespace(mallopt=lambda *arguments: calls.append(arguments)))
    values = {"GSK_RENDERER": ["", "gl", "cairo"], "GDK_DEBUG": ["", "events", "dcomp", "a,DComp", "DCOMP ", "dcom"], "GDK_DISABLE": ["", "vulkan"],
              "GDK_BACKEND": ["", "x11", "*", "wayland", " x11 ,wayland", "x11,wayland", "wayland,x11", "X11", ",x11", "\u00a0x11", "* ", "\tx11"],
              "WAYLAND_DISPLAY": ["", "wayland-0"], "DISPLAY": ["", ":0"], "MALLOC_ARENA_MAX": ["", "4"], "GLIBC_TUNABLES": ["", "a=b"]}
    for _ in range(1500):
        nvidia, system = rng.random() < .5, rng.choice(("linux", "linux", "win32", "darwin"))
        env = {name: rng.choice(items) for name, items in values.items() if rng.random() < (.12 if name in ("GSK_RENDERER", "GDK_DISABLE") else .5)}
        os_name = "nt" if system == "win32" else "posix"
        scope = {"os": SimpleNamespace(name=os_name, path=SimpleNamespace(exists=lambda path: nvidia and path == "/proc/driver/nvidia/version")),
                 "sys": SimpleNamespace(platform=system)}
        rules = [node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name in ("prefer_cairo", "limit_malloc_arenas")]
        exec(compile(ast.Module(body=rules, type_ignores=[]), "asb-board.py", "exec"), scope)
        changed = dict(env)
        scope["prefer_cairo"](changed)
        calls.clear()
        real, sys.modules["ctypes"] = sys.modules.get("ctypes"), fake
        try:
            scope["limit_malloc_arenas"](env)
        finally:
            sys.modules["ctypes"] = real
        yield [system, nvidia, env, {name: value for name, value in changed.items() if env.get(name) != value}, calls == [(-8, 2)]]


def locale_cases():
    """What Python gives its own process and the programs that it starts (PEP 538)."""
    child = "import os; os.execvp('sh', ['sh', '-c', 'echo ${LC_CTYPE-none}'])"
    for env in ({}, {"LANG": "C"}, {"LANG": "POSIX"}, {"LANG": "C.UTF-8"}, {"LANG": "xx_XX.UTF-8"}, {"LANG": "C.UTF-8", "LC_CTYPE": "C"}, {"LANG": "C.UTF-8", "LC_CTYPE": "xx"},
                {"LC_ALL": "C"}, {"LC_ALL": "xx"}, {"LC_ALL": "", "LANG": "C"}, {"LC_ALL": "C", "LC_CTYPE": "C.UTF-8"}, {"LC_CTYPE": "C.UTF-8"}, {"LC_CTYPE": "", "LANG": ""}):
        done = subprocess.run([sys.executable, "-c", child], env={"PATH": "/usr/bin:/bin", **env}, capture_output=True, text=True)
        yield [env, done.stdout.strip()]


def baseline(program):
    return play([sys.executable, str(BASELINE / "scripts/asb-tray.py")], BASELINE, program)


def main():
    # A shell can start this program with a SIGINT that is ignored, which the trays would get too.
    signal.signal(signal.SIGINT, signal.default_int_handler)
    if sys.argv[1:2] == ["--compare"]:
        port = Path(sys.argv[2]).resolve()
        count, seed = int((sys.argv + ["200"])[3] if len(sys.argv) > 3 else 200), int(sys.argv[4]) if len(sys.argv) > 4 else 2
        rng = random.Random(seed)
        programs = [*fixed_programs(), *(random_program(rng) for _ in range(count))]
        differences = steps = repeated = 0
        Run.quiet = 0.15
        for number, program in enumerate(programs):
            both = lambda: (baseline(program), play([str(port)], port.parents[1], program))
            old, new = both()
            if old != new:
                # On a busy PC, an event can come after its step.
                repeated, Run.quiet = repeated + 1, 1
                old, new = both()
                Run.quiet = 0.15
            steps += len(old)
            for index, (a, b) in enumerate(zip(old, new)):
                if a != b:
                    differences += 1
                    step = program["steps"][index - 1] if 0 < index <= len(program["steps"]) else program.get("env")
                    print(f"program {number} step {index}: {json.dumps(step)}")
                    for name in sorted({*a, *b}):
                        if a.get(name) != b.get(name):
                            print(f"  {name}\n    1.26.0 {json.dumps(a.get(name))}\n    port   {json.dumps(b.get(name))}")
            if len(old) != len(new):
                differences += 1
                print(f"program {number}: {len(old)} and {len(new)} results")
        print(f"{len(programs)} programs, {steps} results, {differences} differences, {repeated} programs played again with more time")
        return
    rng = random.Random(1)
    tray = baseline_tray()
    # The Spanish texts of GLib depend on the languages of the PC.
    programs = [program for program in (*fixed_programs(), *(random_program(rng) for _ in range(30))) if "es_MX" not in str(program)]
    print("{")
    for name, rows in (("settings", settings_cases(tray, rng)), ("rules", rule_cases(rng)), ("locales", locale_cases()),
                       ("programs", ([program, baseline(program)] for program in programs))):
        print(f' "{name}": [')
        print(",\n".join(json.dumps(row) for row in rows))
        print(" ]" + ("," if name != "programs" else ""))
    print("}")


if __name__ == "__main__":
    main()
