"""Small native view checks. Session opens use a disposable mock server."""
import contextlib
import copy
import ctypes
import ctypes.util
import gc
import importlib.util
import io
import json
import math
import os
import queue
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import unittest
import weakref
from unittest.mock import Mock, call, patch
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

os.environ.setdefault("GTK_A11Y", "test")
SPEC = importlib.util.spec_from_file_location("asb_native", Path(__file__).parents[1] / "scripts" / "asb-native.py")
asb = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(asb)
NOW = 1_790_000_000_000
FIXTURE = {
    "generatedAtMs": NOW,
    "persistentUnread": False,
    "providers": [{"id": "codex", "label": "Codex", "message": ""},
                  {"id": "claude-desktop-code", "label": "Claude Desktop Code", "message": ""}],
    "threads": [
        {"id": "first", "provider": "codex", "providerLabel": "Codex", "title": "Verify native session switching",
         "cwd": "/example/ASB", "projectName": "ASB", "state": "working", "canOpen": True, "pinned": False,
         "updatedAtMs": NOW, "reason": "The local log has an open task.", "nativeUnread": True, "nativeAttention": True, "readStatus": "unread"},
        {"id": "second", "provider": "codex", "providerLabel": "Codex", "title": "Check keyboard focus after refresh",
         "cwd": "/example/ASB", "projectName": "ASB", "state": "idle", "canOpen": True, "updatedAtMs": NOW - 60_000,
         "pending": True, "unread": True, "pendingSource": "observed-completion"},
        {"id": "unknown", "provider": "codex", "providerLabel": "Codex", "title": "A session without a desktop link",
         "cwd": "/example/Tools", "projectName": "Tools", "state": "unknown", "canOpen": False, "updatedAtMs": NOW - 300_000},
        {"id": "claude:local_mock", "provider": "claude-desktop-code", "providerLabel": "Claude Desktop Code",
         "title": "Choose the folder for the next check", "cwd": "/example/Notes", "projectName": "Notes",
         "state": "waiting", "canOpen": True, "updatedAtMs": NOW - 120_000, "pending": True, "pendingSource": "user-action", "actionRequired": True,
         "actionAttention": True},
        {"id": "archive", "provider": "codex", "providerLabel": "Codex", "title": "Completed setup",
         "cwd": "/example/ASB", "projectName": "ASB", "state": "idle", "canOpen": True,
         "archived": True, "updatedAtMs": NOW - 3600_000},
    ],
}


CUSTOM = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}


GTK_WARNINGS = []


def keep_gtk_warnings(level, fields, n_fields, user_data):
    # GLib allows one writer for the process; the default writer still prints each message.
    if int(level) & 28:
        GTK_WARNINGS.extend(ctypes.string_at(field.value).decode(errors="replace") for field in fields[:n_fields] if field.key == "MESSAGE")
    return asb.GLib.log_writer_default(level, fields, user_data)


asb.GLib.log_set_writer_func(keep_gtk_warnings, None)


def icon_name(image):
    """The icon of a Gtk.Image: its theme icon name, or the base name of an ASB file icon."""
    gicon = image.get_gicon()
    if isinstance(gicon, asb.Gio.FileIcon):
        return gicon.get_file().get_basename().removesuffix(".svg")
    return image.get_icon_name()


def board_children(column):
    cards, card = [], column.get_first_child()
    while card:
        cards.append(card)
        card = card.get_next_sibling()
    return cards


def board_listed(column):
    cards, card = [], column.get_row_at_index(0)
    while card is not None:
        cards.append(card)
        card = column.get_row_at_index(len(cards))
    return cards

def descendants(widget):
    yield widget
    child = widget.get_first_child()
    while child:
        yield from descendants(child)
        child = child.get_next_sibling()


CONNECTOR_URL = "https://pc.example.net/mcp/0123456789abcdef0123456789abcdef"


def connector_account(**changes):
    """One account of `asb connector list --json`, with made-up values."""
    return {"label": "work", "app": "chatgpt", "appName": "ChatGPT", "title": "Work", "message": True, "deviceId": "000000000002",
            "deviceMissing": False, "lastRequestAtMs": 0, "requestCount": 0, "lastClient": None, "clientMismatch": False, **changes}


def features_reply():
    """One reply of `asb features list --json`, with made-up values: a feature of each kind."""
    features = (("bridge", "ASB Bridge", "on", "Installed for 2 apps.", "profiles", False),
                ("phone", "Phone access", "off", "No phone can connect.", "phone", False),
                ("phone-answers", "Phone answers", "partial", "The hook is installed. The switch is off.", None, True),
                ("agy-sessions", "Antigravity sessions", "unavailable", "agy is not installed.", None, True),
                ("pi-sessions", "Pi sessions", "on", "The ASB Pi extension is installed.", None, True),
                ("panel", "Top-bar panel", "off", "The extension is not installed.", None, True),
                ("group", "Machine group", "off", "This PC is alone.", "machines", False),
                ("connector", "AI accounts", "on", "2 accounts.", "ai-accounts", False))
    return {"features": [{"id": identity, "name": name, "state": state, "detail": detail, "page": page, "switch": switch}
                         for identity, name, state, detail, page, switch in features]}


def board_rows(count):
    return [{"id": f"s{n}", "provider": "codex", "providerLabel": "Codex", "title": f"Sample session {n}",
             "cwd": f"/example/project-{n % 9}", "projectName": f"project-{n % 9}", "state": "working" if n < 6 else "idle",
             "canOpen": True, "updatedAtMs": NOW - n * 600_000, "readStatus": "unknown",
             "workingSinceMs": NOW - n * 900_000 if n < 6 else 0, "pending": 6 <= n < 20, "unread": 6 <= n < 20} for n in range(count)]


def mock_dashboard():
    titles = ["Account settings", "Build pipeline", "Cache invalidation", "Error messages", "Import parser",
              "Keyboard navigation", "Local sync", "Release checks", "Route migration", "Session history",
              "Theme controls", "Workspace search", "Document export", "Image preview"]
    parts = ["", " · build", " · client", " · docs", " · page", " · service", " · tests", " · worker"]
    rows = []
    for index in range(106):
        state = "waiting" if index < 4 else "idle" if index < 12 else "working" if index < 29 else "unknown" if index >= 94 else "idle"
        manual = index in (12, 94)
        pending = index < 12 or (manual and state != "working")
        provider = "claude-desktop-code" if index % 3 == 1 else "codex"
        rows.append({"id": f"sample-{index}", "provider": provider, "providerLabel": "Claude Desktop Code" if provider != "codex" else "Codex",
                     "title": titles[index // 8] + parts[index % 8], "cwd": "/example/" + ["ASB", "Tools", "Notes"][index % 3],
                     "projectName": ["ASB", "Tools", "Notes"][index % 3], "state": state, "canOpen": True,
                     "pending": pending, "unread": pending and state not in ("waiting", "working"), "manualUnread": manual,
                     "nativeUnread": True if index == 15 else None,
                     "nativeAttention": index == 15,
                     "pendingSource": "manual-unread" if manual and pending else "user-question" if index == 0 else "user-action" if state == "waiting" else "observed-completion" if pending else "",
                     "actionRequired": state == "waiting" and index != 0, "actionAttention": state == "waiting" and index != 0,
                     "questionPending": index == 0, "questionAttention": index == 0,
                     "readStatus": "read" if index == 0 else "unread" if index == 15 else "unknown", "updatedAtMs": NOW - index * 60_000})
    return {"generatedAtMs": NOW, "providers": [], "threads": rows, "persistentUnread": False}


class RequestChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.received = []
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                if self.path == "/error":
                    self.send_error(500)
                    return
                self.send_response(200)
                self.end_headers()
                self.wfile.write(b"invalid" if self.path == "/invalid" else json.dumps(FIXTURE).encode())

            def do_POST(self):
                body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
                cls.received.append((self.path, self.headers.get("Origin"), body))
                self.send_response(200)
                self.end_headers()
                result = {"marked": True} if self.path.endswith("/mark-unread") else {"changed": True} \
                    if self.path.endswith("/mark-read") or self.path == "/api/settings/unread" else {"opened": self.path != "/not-opened"}
                self.wfile.write(json.dumps(result).encode())
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        cls.base = f"http://127.0.0.1:{cls.server.server_port}"
        cls.worker = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.worker.start()

    @classmethod
    def tearDownClass(cls):
        cls.server.shutdown()
        cls.server.server_close()
        cls.worker.join(1)

    def test_async_read_open_origin_and_errors(self):
        callbacks = queue.Queue()
        dispatch = lambda callback, *args: callbacks.put((callback, args, threading.get_ident()))
        worker = asb.request_async(self.base, "/api/dashboard", lambda *_args: None, dispatch)
        _callback, (dashboard, error), thread_id = callbacks.get(timeout=2)
        worker.join(1)
        self.assertIsNone(error)
        self.assertEqual(dashboard["threads"][0]["id"], "first")
        self.assertNotEqual(thread_id, threading.get_ident())
        self.assertTrue(asb.request_json(self.base, "/api/threads/claude%3Alocal_mock/open", "POST")["opened"])
        self.assertEqual(self.received[-1], ("/api/threads/claude%3Alocal_mock/open", self.base, b"{}"))
        self.assertTrue(asb.request_json(self.base, "/api/threads/first/mark-unread", "POST")["marked"])
        self.assertTrue(asb.request_json(self.base, "/api/threads/first/mark-read", "POST")["changed"])
        self.assertTrue(asb.request_json(self.base, "/api/settings/unread", "POST", {"persistentUnread": True})["changed"])
        self.assertEqual(self.received[-1], ("/api/settings/unread", self.base, b'{"persistentUnread": true}'))
        for route, method in [("/error", "GET"), ("/invalid", "GET"), ("/not-opened", "POST")]:
            worker = asb.request_async(self.base, route, lambda *_args: None, dispatch, method)
            _callback, (result, error), _thread_id = callbacks.get(timeout=2)
            worker.join(1)
            self.assertIsNone(result)
            self.assertIn("Cannot", error)


class BoardProcessCheck(unittest.TestCase):
    """The real board process, started as the launcher starts it: the argument "-" and the engine address on stdin."""
    TOKEN = "ab" * 32

    def setUp(self):
        received, token = [], self.TOKEN
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def reply(self, body):
                self.send_response(200)
                self.send_header("ETag", '"first"')
                self.end_headers()
                self.wfile.write(json.dumps(body).encode())

            def do_GET(self):
                received.append(("GET", self.path, self.headers.get("X-ASB-Source-Token")))
                self.reply(FIXTURE)

            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length", 0)))
                received.append(("POST", self.path, self.headers.get("X-ASB-Source-Token")))
                self.reply({})
        self.received = received
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.base = f"http://127.0.0.1:{self.server.server_port}"
        worker = threading.Thread(target=self.server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 1)
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.directory = Path(tempfile.mkdtemp(prefix="asb-board-process-"))
        self.addCleanup(shutil.rmtree, self.directory, ignore_errors=True)
        # Temporary folders keep the user's configuration, cache, and theme out of the check.
        self.env = {**os.environ, "HOME": str(self.directory), "XDG_CONFIG_HOME": str(self.directory / "config"),
                    "XDG_CACHE_HOME": str(self.directory / "cache"), "XDG_STATE_HOME": str(self.directory / "state"),
                    "ASB_SNAPSHOT": str(self.directory / "board.png"), "PYTHONDONTWRITEBYTECODE": "1"}
        self.env.pop("ASB_SOURCE_TOKEN", None)

    def board(self, stdin):
        board = subprocess.Popen([sys.executable, str(Path(__file__).parents[1] / "scripts" / "asb-board.py"), "-"], stdin=stdin,
                                 stdout=subprocess.PIPE, stderr=subprocess.PIPE, env=self.env)
        self.addCleanup(self.stop, board)
        return board

    @staticmethod
    def stop(board):
        board.kill()
        board.wait(10)
        for stream in (board.stdin, board.stdout, board.stderr):
            if stream:
                stream.close()

    def test_the_board_gets_its_address_on_stdin_and_asks_for_the_first_dashboard_once(self):
        board = self.board(subprocess.PIPE)
        # The address comes after the start of the board: the board waits and shows nothing until then.
        time.sleep(1.5)
        self.assertIsNone(board.poll())
        self.assertEqual(self.received, [])
        self.assertFalse((self.directory / "board.png").exists())
        board.stdin.write(json.dumps({"url": self.base, "token": self.TOKEN}).encode() + b"\n")
        board.stdin.close()
        for _attempt in range(300):
            if (self.directory / "board.png").exists() and (self.directory / "board.png").stat().st_size > 0 or board.poll() is not None:
                break
            time.sleep(.1)
        self.assertIsNone(board.poll())
        self.assertGreater((self.directory / "board.png").stat().st_size, 0)
        dashboards = [item for item in self.received if item[0] == "GET" and item[1].split("?")[0] == "/api/dashboard"]
        # The early request is the only dashboard request until the next poll. It asks for the saved list too (stale=1);
        # an older engine ignores the query. Dashboard reads send no token.
        self.assertEqual(dashboards, [("GET", "/api/dashboard?stale=1", None)])
        # The token of the line is the token of later requests: the board shares its palette with it.
        for _attempt in range(50):
            if any(item[:2] == ("POST", "/api/palette") for item in self.received):
                break
            time.sleep(.1)
        self.assertEqual([item for item in self.received if item[:2] == ("POST", "/api/palette")][0][2], self.TOKEN)
        board.terminate()
        board.wait(10)
        output, errors = board.stdout.read().decode(), board.stderr.read().decode()
        self.assertIn("Saved the native ASB window image.", output)
        self.assertNotIn("Cannot save the native GTK image", errors)
        self.assertNotIn(self.TOKEN, output + errors)

    def test_the_board_ends_with_exit_code_1_and_a_message_when_the_launcher_sends_no_address(self):
        board = self.board(subprocess.DEVNULL)
        output, errors = board.communicate(timeout=60)
        self.assertEqual(board.returncode, 1)
        self.assertEqual(errors.decode().strip(), "ASB did not get the engine address from its launcher.")
        self.assertEqual(self.received, [])

    def test_the_board_ends_with_exit_code_1_when_the_line_is_not_a_local_address(self):
        board = self.board(subprocess.PIPE)
        line = json.dumps({"url": "http://example.com:4629", "token": self.TOKEN}).encode() + b"\n"
        output, errors = board.communicate(input=line, timeout=60)
        self.assertEqual(board.returncode, 1)
        self.assertEqual(errors.decode().strip(), "Use the local ASB address: http://127.0.0.1:<port>.")
        self.assertNotIn(self.TOKEN, errors.decode())
        self.assertEqual(self.received, [])


class SnapshotWatchCheck(unittest.TestCase):
    """The ASB_SNAPSHOT image comes after a drawn frame. A fake frame clock gives the frame times, so no check waits for real time."""
    NO_CONTENT = "The native window has no rendered content."

    def frames(self, results, times):
        """Calls tick for each frame time with a save_snapshot that gives the next of results (an exception is raised).
        Returns the answers of tick, the saves, the stdout text, and the stderr text."""
        watch, saves, answers = asb.SnapshotWatch("board.png"), iter(results), []
        def save(window, output):
            self.assertEqual((window, output), ("window", "board.png"))
            result = next(saves)
            if isinstance(result, Exception):
                raise result
        with patch.object(asb, "save_snapshot", side_effect=save) as saved, contextlib.redirect_stdout(io.StringIO()) as out, \
                contextlib.redirect_stderr(io.StringIO()) as errors:
            for time_us in times:
                answers.append(watch.tick("window", SimpleNamespace(get_frame_time=lambda: time_us)))
        return answers, saved.call_count, out.getvalue(), errors.getvalue()

    def test_nothing_is_saved_until_the_settle_time_after_the_first_frame_has_passed(self):
        # The first tick is the first frame with the dashboard; the time of the first frame is not the start of the clock.
        answers, saves, out, errors = self.frames([None], [5_000_000, 5_016_000, 5_100_000, 5_249_999])
        self.assertEqual((answers, saves, out, errors), ([True] * 4, 0, "", ""))
        answers, saves, out, errors = self.frames([None], [5_000_000, 5_249_999, 5_250_000])
        self.assertEqual((answers, saves, out, errors), ([True, True, False], 1, "Saved the native ASB window image.\n", ""))

    def test_a_save_with_no_content_runs_again_on_the_next_frame_and_the_image_is_saved_once(self):
        answers, saves, out, errors = self.frames(
            [RuntimeError(self.NO_CONTENT), RuntimeError(self.NO_CONTENT), None], [0, 250_000, 266_000, 282_000])
        # False ends the tick callback: GTK calls it no more, so there is no second save.
        self.assertEqual((answers, saves, out, errors), ([True, True, True, False], 3, "Saved the native ASB window image.\n", ""))

    def test_the_tries_stop_at_the_limit_with_the_error_line_and_no_image(self):
        times = list(range(0, 10_000_000, 16_000)) + [10_000_000]
        answers, saves, out, errors = self.frames([RuntimeError(self.NO_CONTENT)] * len(times), times)
        # The frames before 10 s keep the callback; the frame at 10 s prints the error once and ends it.
        self.assertEqual(answers, [True] * (len(times) - 1) + [False])
        self.assertEqual(saves, len([time_us for time_us in times if time_us >= 250_000]))
        self.assertEqual((out, errors), ("", "Cannot save the native GTK image: " + self.NO_CONTENT + "\n"))
        # One frame before the limit still tries again.
        self.assertEqual(self.frames([RuntimeError(self.NO_CONTENT)] * 2, [0, 250_000, 9_999_999])[0], [True, True, True])

    def test_an_error_that_is_not_a_missing_frame_ends_at_once(self):
        answers, saves, out, errors = self.frames([OSError("The disk is full.")], [0, 250_000])
        self.assertEqual((answers, saves, out, errors), ([True, False], 1, "", "Cannot save the native GTK image: The disk is full.\n"))


@unittest.skipUnless(asb.Gtk.init_check(), "A GTK display is not available.")
class WidgetCheck(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.poll_timer = patch.object(asb.GLib, "timeout_add_seconds", return_value=0)
        cls.poll_calls = cls.poll_timer.start()
        cls.addClassCleanup(cls.poll_timer.stop)
        # One application for all GTK check classes: a second one cannot export the same D-Bus path.
        if "shared_application" not in WidgetCheck.__dict__:
            WidgetCheck.shared_application = asb.SwitchboardApplication("http://127.0.0.1:1")
            WidgetCheck.shared_application.register(None)
        cls.application = WidgetCheck.shared_application
        # The ink checks read icon pixels, and the highest alpha of an icon is different in each icon theme.
        asb.Gtk.Settings.get_default().set_property("gtk-icon-theme-name", "Adwaita")
        if os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS"):
            Path(os.environ["ASB_NATIVE_TEST_SNAPSHOTS"]).mkdir(parents=True, exist_ok=True)
        cls.capsule_pointer = ctypes.pythonapi.PyCapsule_GetPointer
        cls.capsule_pointer.argtypes = (ctypes.py_object, ctypes.c_char_p)
        cls.capsule_pointer.restype = ctypes.c_void_p
        cls.gtk_check = ctypes.CDLL(ctypes.util.find_library("gtk-4")).gtk_test_accessible_check_property
        cls.gtk_check.argtypes = (ctypes.c_void_p, ctypes.c_int)
        cls.gtk_check.restype = ctypes.c_void_p
        cls.gtk_state = ctypes.CDLL(ctypes.util.find_library("gtk-4")).gtk_test_accessible_check_state
        cls.gtk_state.argtypes = (ctypes.c_void_p, ctypes.c_int)
        cls.gtk_state.restype = ctypes.c_void_p
        cls.gtk_has_property = ctypes.CDLL(ctypes.util.find_library("gtk-4")).gtk_test_accessible_has_property
        cls.gtk_has_property.argtypes = (ctypes.c_void_p, ctypes.c_int)
        cls.gtk_has_property.restype = ctypes.c_bool
        cls.g_free = ctypes.CDLL(ctypes.util.find_library("glib-2.0")).g_free
        cls.g_free.argtypes = (ctypes.c_void_p,)

    def setUp(self):
        settings = asb.Gtk.Settings.get_default()
        self.addCleanup(settings.set_property, "gtk-font-name", settings.get_property("gtk-font-name"))
        # Exact pixel checks use one font; the font-height test checks other metrics.
        settings.set_property("gtk-font-name", "Cantarell 11")
        # mock_dashboard() has more rows than the card limit; the limit test sets the real limit again.
        for target, name in ((asb, "DEFAULT_CARD_LIMIT"), (asb.SwitchboardWindow, "card_limit")):
            patcher = patch.object(target, name, 0)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.addCleanup(self.close_windows)
        if shutil.which("xdotool") and (os.environ.get("DISPLAY") in (":9", ":10") or os.environ.get("ASB_TEST_DISPOSABLE_DISPLAY") == "1"):
            # A pointer that an earlier test left where a later popover maps makes GTK log a Gdk-CRITICAL at a popover grab.
            # On a new X server the pointer starts in the screen center, over the test window, and hovers a card.
            subprocess.run(["xdotool", "mousemove", "9999", "9999"], check=True)

    def close_windows(self):
        # GTK does not close a window that was never shown, so its refresh timer would send requests in later tests.
        for window in self.application.get_windows():
            if isinstance(window, asb.SwitchboardWindow) and not window.closed:
                window.emit("close-request")
            window.destroy()
        self.drain(.03)

    def assert_accessible_label(self, widget, expected, prop=None):
        # GTK's exact property check is variadic and is not exposed by PyGObject.
        prop = asb.Gtk.AccessibleProperty.LABEL if prop is None else prop
        error = self.gtk_check(self.capsule_pointer(widget.__gpointer__, None), int(prop),
                               ctypes.c_char_p(expected.encode()))
        if error:
            message = ctypes.string_at(error).decode()
            self.g_free(error)
            self.fail(message)

    def assert_accessible_disabled(self, widget, expected):
        error = self.gtk_state(self.capsule_pointer(widget.__gpointer__, None), int(asb.Gtk.AccessibleState.DISABLED), ctypes.c_int(expected))
        if error:
            message = ctypes.string_at(error).decode()
            self.g_free(error)
            self.fail(message)

    def assert_accessible_busy(self, widget, expected):
        error = self.gtk_state(self.capsule_pointer(widget.__gpointer__, None), int(asb.Gtk.AccessibleState.BUSY), ctypes.c_int(expected))
        if error:
            message = ctypes.string_at(error).decode()
            self.g_free(error)
            self.fail(message)

    def drain(self, duration=0.18):
        end = time.monotonic() + duration
        context = asb.GLib.MainContext.default()
        while time.monotonic() < end:
            while context.pending():
                context.iteration(False)
            time.sleep(0.005)

    def drain_until(self, done):
        deadline = time.monotonic() + 2
        while not done() and time.monotonic() < deadline:
            self.drain(.01)
        self.assertTrue(done())

    def held_popover_click(self, window, widget):
        found, point = widget.compute_point(window, asb.Graphene.Point().init(widget.get_width() / 2, widget.get_height() / 2))
        self.assertTrue(found)
        left, top = window.get_surface_transform()
        subprocess.run(["xdotool", "mousemove", "--window", str(window.get_surface().get_xid()),
                        str(round(point.x + left)), str(round(point.y + top)), "mousedown", "1"], check=True)
        self.drain(.15)
        subprocess.run(["xdotool", "mouseup", "1"], check=True)
        self.drain(.3)

    def check_popover_lifetime(self, window, open_popover, anchor, outside):
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        def opened():
            popup = open_popover()
            self.drain(.3)
            self.assertTrue(popup.get_mapped())
            self.assertFalse(popup.get_autohide())
            self.assertIs(window.get_focus().get_ancestor(asb.Gtk.Popover), popup)
            return popup
        popup = opened()
        subprocess.run(["xdotool", "key", "Escape"], check=True); self.drain(.3)
        self.assertFalse(popup.get_visible())
        self.assertTrue(window.get_focus() is anchor or window.get_focus().is_ancestor(anchor))
        popup = opened()
        outside.grab_focus(); self.drain(.3)
        self.assertFalse(popup.get_visible())
        self.assertTrue(window.get_focus() is outside or window.get_focus().is_ancestor(outside))
        popup = opened()
        with patch.object(window, "is_active", return_value=False):
            window.notify("is-active")
            self.drain(.3)
        self.assertFalse(popup.get_visible())
        popup = opened()
        window.set_visible(False); self.drain(.3)
        self.assertFalse(popup.get_visible())
        window.present(); self.drain(.3)
        popup = opened()
        window.close(); self.drain(.3)
        self.assertFalse(popup.get_visible())

    def capture(self, window, path):
        for attempt in range(3):
            try:
                asb.save_snapshot(window, str(path))
                return
            except RuntimeError:
                if attempt == 2:
                    raise
                window.queue_draw()
                if hasattr(window, "check_geometry"):
                    window.check_geometry()
                self.drain(.15)

    def connector_editor(self, accounts, **data):
        """An AI accounts editor with a fake `asb connector` runner. Gives (editor, group, calls, state): calls has the arguments of each
        command, and state sets the reply of the next ones (the list, the URL, an error). The phone requests are a Mock."""
        GTK_WARNINGS.clear()
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.AIAccountsEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        self.addCleanup(editor.close)
        editor.active, editor.request_phone = True, Mock()
        state = SimpleNamespace(url=CONNECTOR_URL, error=None, list_error=None,
                                tunnel={"status": {"platform": "linux", "next": "sign-in", "funnel": "off"}},
                                data={"publicUrl": "https://pc.example.net", "publicUrlSource": "saved", "port": 4631, "running": True,
                                      "accounts": accounts, **data})
        calls = []
        def run(args, done):
            calls.append(args)
            if args[0] == "list":
                done(None, state.list_error) if state.list_error else done(copy.deepcopy(state.data), None)
            elif args[0] == "tunnel":
                result = state.tunnel[args[1]]
                done(None, result) if isinstance(result, str) else done(result, None)
            elif state.error:
                done(None, state.error)
            elif args[0] in ("url", "rotate", "pair"):
                done({"label": "x", "url": state.url, "path": "/mcp/x"}, None)
            elif args[0] == "check":
                done({"accounts": [{"label": args[2], "ok": False, "steps": [
                    {"step": "local", "ok": True, "detail": "The connector answers on 127.0.0.1:4631 with 4 tools."},
                    {"step": "public", "ok": False, "detail": "TLS failed: certificate has expired."}]}]}, None)
            elif args[0] == "unpair":
                state.data["accounts"] = [item for item in state.data["accounts"] if item["label"] != args[2]]
                done({"removed": [args[2]]}, None)
            else:
                done({"label": "x"}, None)
        editor.connectors.runner = run
        return editor, editor.connectors, calls, state

    def connector_button(self, parent, text):
        return next(widget for widget in descendants(parent) if isinstance(widget, asb.Gtk.Button)
                    and text in (widget.get_tooltip_text(), widget.get_label()))

    def clipboard_text(self):
        copied = []
        asb.Gdk.Display.get_default().get_clipboard().read_text_async(
            None, lambda source, result: copied.append(source.read_text_finish(result)))
        end = time.monotonic() + 2
        while not copied and time.monotonic() < end:
            self.drain(.02)
        return copied[0] if copied else None

    def phone_status(self, editor, status):
        """The phone status that the AI accounts editor has read."""
        editor.status, editor.loaded = status, True
        editor.connectors.update_message_hint()

    def phone_row_titles(self, editor):
        titles, row = [], editor.devices.get_row_at_index(0)
        while row is not None:
            if not isinstance(row, asb.Adw.SwitchRow):
                titles.append(row.get_title())
            row = row.get_next_sibling()
        return titles

    def test_connector_inbox_button_rows_prompt_and_preferences(self):
        window = self.board_window(1)
        self.assertFalse(window.inbox_button.get_visible())
        now = int(time.time() * 1000)
        work = {**connector_account(waiting=2, oldestAtMs=now - 720000), "from": ["one", "two"]}
        duet = dict(work, label="duet", app="claude-duet", appName="Claude Duet", title="Team", waiting=1,
                    oldestAtMs=now - 10800000)
        with patch.object(asb, "request_async") as request:
            window.refresh_inbox()
            self.assertEqual(request.call_args.args[1], "/api/connector/inbox")
            request.call_args.args[2]({"accounts": [duet, work, connector_account(label="empty", waiting=0)]}, None)
        self.assertTrue(window.inbox_button.get_visible())
        self.assertEqual(window.inbox_count.get_text(), "3")
        self.assert_accessible_label(window.inbox_button, "3 messages wait for AI accounts")
        self.drain(.1)
        found, accent = window.inbox_count.get_style_context().lookup_color("accent_color")
        self.assertTrue(found)
        self.assertEqual(window.inbox_count.get_color().to_string(), accent.to_string())
        real_input = shutil.which("xdotool") and os.environ.get("ASB_TEST_DISPOSABLE_DISPLAY") == "1"
        if real_input:
            subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
            self.held_popover_click(window, window.inbox_button)
        else:
            window.inbox_button.popup(); self.drain(.2)
        panel = window.inbox_button.get_popover()
        self.assertTrue(panel.get_mapped())
        self.assertFalse(panel.get_autohide())
        labels = [widget.get_text() for widget in descendants(window.inbox_rows) if isinstance(widget, asb.Gtk.Label)]
        self.assertEqual(labels, ["Claude Duet · Team", "from one, two", "1 · 3h", "Copy prompt",
                                  "ChatGPT · Work", "from one, two", "2 · 12m", "Copy prompt"])
        prompt = window.inbox_rows.get_first_child().get_last_child()
        caption = prompt.get_child().get_last_child()
        prompt.emit("clicked")
        self.assertEqual(self.clipboard_text(), "Check your ASB inbox.")
        self.assertEqual(caption.get_label(), "Copied")
        self.drain(2.1)
        self.assertEqual(caption.get_label(), "Copy prompt")
        if real_input:
            subprocess.run(["xdotool", "key", "Escape"], check=True); self.drain(.2)
        else:
            self.assertTrue(window.inbox_key(None, asb.Gdk.KEY_Escape, 0, 0))
        self.assertFalse(panel.get_visible())
        window.inbox_button.popup(); self.drain(.1)
        editor, group, _, _ = self.connector_editor([connector_account()])
        editor.owner.inbox_accounts = window.inbox_accounts
        group.refresh()
        row = group.account_rows["work"]
        self.assertTrue(row.get_subtitle().endswith("\n2 waiting · oldest 12m"))
        self.assertTrue(row.prompt.get_visible())
        subtitle = group.subtitle_labels["work"]
        found, accent = subtitle.get_style_context().lookup_color("accent_color")
        self.assertTrue(found)
        foreground = subtitle.get_attributes().get_attributes()[0]
        color = foreground.as_color().color
        for actual, expected in zip((color.red, color.green, color.blue), (accent.red, accent.green, accent.blue)):
            self.assertAlmostEqual(actual / 65535, min(1, max(0, expected)), places=4)
        window.show_inbox([dict(work, waiting=1, oldestAtMs=now)])
        self.assertEqual(window.inbox_labels["work"].get_text(), "1 · now")
        editor.owner.inbox_accounts = window.inbox_accounts
        group.update_inbox()
        self.assertTrue(row.get_subtitle().endswith("\n1 waiting · oldest now"))
        window.show_inbox([])
        self.assertFalse(window.inbox_button.get_visible())
        self.assertFalse(panel.get_visible())
        editor.owner.inbox_accounts = window.inbox_accounts
        group.update_inbox()
        self.assertTrue(row.get_subtitle().endswith("\nNo messages"))
        self.assertFalse(row.prompt.get_visible())
        self.assertEqual(GTK_WARNINGS, [])

    def test_ai_accounts_page_holds_the_group_with_no_title_and_lists_the_accounts(self):
        now = int(time.time() * 1000)
        used = connector_account(label="duet-1", app="claude-duet", appName="Claude Duet", title="Duet 1", deviceId="000000000002",
                                 lastRequestAtMs=now - 120_000, requestCount=12, lastClient="claude-ai")
        waiting = connector_account(deviceId="000000000003", lastClient="claude-ai", clientMismatch=True)
        missing = connector_account(label="old", app="other", appName="Other", title="Old tool", deviceId="00000000ffff", deviceMissing=True)
        editor, group, calls, state = self.connector_editor([used, waiting, missing], running=False)
        self.assertEqual(group.public_address_row.get_subtitle(), "Not set")
        group.refresh()
        self.assertEqual(calls, [["list"], ["tunnel", "status"]])
        self.assertIsInstance(group, asb.Adw.PreferencesGroup)
        # The page heading says what the group is, so the group has no title of its own.
        self.assertIs(editor.get_first_child(), group)
        self.assertIsNone(group.get_next_sibling())
        self.assertEqual((group.get_title(), group.get_description()), ("",
            "Claude Duet, ChatGPT, and other AI accounts that use this PC through asb connector. Each account has its own URL."))
        self.assertEqual(group.public_address_row.get_subtitle(), "https://pc.example.net (saved)")
        self.assertEqual(group.service_row.get_title(), "The connector service does not run. Start it: systemctl --user start asb-connector")
        self.assertTrue(group.service_row.get_visible() and group.service_row.has_css_class("warning"))
        rows = list(group.account_rows.values())
        self.assertTrue(all(isinstance(row, asb.Adw.ExpanderRow) for row in rows))
        self.assertEqual([row.get_title() for row in rows], ["Claude Duet · Duet 1", "ChatGPT · Work", "Other · Old tool"])
        self.assertEqual([row.get_subtitle() for row in rows], [
            "Label duet-1 · Last request 2m ago · 12 requests · claude-ai\nNo messages",
            "Label work · Waiting for the first request from Work\nRequests come from claude-ai, which is not ChatGPT. "
            "This account may use the URL of another account.\nNo messages",
            "Label old · Its device was removed. Remove this account or pair it again.\nNo messages"])
        styles = [[group.subtitle_labels[label].has_css_class(name) for name in ("warning", "error")] for label in ("duet-1", "work", "old")]
        self.assertEqual(styles, [[False, False], [True, False], [False, True]])
        order, row = [], group.public_address_row
        while row is not None:
            order.append(row)
            row = row.get_next_sibling()
        self.assertEqual(order, [group.public_address_row, group.public_address_entry, group.service_row, group.messages_row, *rows,
                                 group.add_account_row])
        # A service that runs has no warning.
        state.data["running"] = True
        group.refresh()
        self.assertFalse(group.service_row.get_visible())
        self.assertEqual(GTK_WARNINGS, [])

    def test_the_phones_list_leaves_out_the_devices_named_like_connector_accounts_and_the_page_has_no_group(self):
        GTK_WARNINGS.clear()
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        self.addCleanup(editor.close)
        editor.active = True
        # The names of the engine rule (CONNECTOR_DEVICE in src/phone-gateway.mjs) are connector accounts. Close names are phones.
        accounts = ["Claude connector", "Claude connector (duet-1)", "Claude connector (a-b-9)", "Claude connector (" + "x" * 32 + ")"]
        phones = ["Pixel", "ChatGPT · Work", "Claude connector (Work)", "Claude connector ()", "Claude connector (" + "x" * 33 + ")",
                  "My Claude connector", "Claude connector 2", "Claude connector (work) "]
        names = [phones[0], *accounts[:2], *phones[1:5], *accounts[2:], *phones[5:]]
        editor.render_status({"devices": [{"id": f"{index:012x}", "name": name} for index, name in enumerate(names)], "addresses": []})
        self.assertEqual(self.phone_row_titles(editor), phones)
        # The page has no connector group, and it reads no connector list.
        self.assertFalse(hasattr(editor, "connectors"))
        self.assertFalse(any(isinstance(widget, asb.ConnectorAccounts) for widget in descendants(editor)))
        # With no phone left, the phones list says so.
        editor.render_status({"devices": [{"id": "000000000002", "name": "Claude connector (duet-1)"}], "addresses": []})
        self.assertTrue(editor.empty.get_visible())
        self.assertFalse(editor.devices.get_visible())
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_row_buttons_copy_test_rotate_and_remove_without_showing_the_url(self):
        editor, group, calls, state = self.connector_editor([connector_account()])
        group.refresh()
        row, calls[:] = group.account_rows["work"], []
        out, err = io.StringIO(), io.StringIO()
        def click(text):
            button = self.connector_button(row, text)
            self.assert_accessible_label(button, text + " (ChatGPT · Work)")
            button.emit("clicked")
        def only_on_the_clipboard(expected):
            self.assertEqual(self.clipboard_text(), expected)
            for widget in descendants(editor):
                for name in ("get_text", "get_title", "get_subtitle", "get_label", "get_tooltip_text", "get_description"):
                    with contextlib.suppress(TypeError):
                        self.assertNotIn("0123456789abcdef", getattr(widget, name, lambda: None)() or "")
            self.assertNotIn("0123456789abcdef", out.getvalue() + err.getvalue())
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            click("Copy URL")
            self.assertEqual(calls, [["url", "--name", "work"], ["list"], ["tunnel", "status"]])
            self.assertEqual(group.status_label.get_label(), "URL copied.")
            only_on_the_clipboard(CONNECTOR_URL)
            # No public address: the status says so, and the clipboard keeps its text.
            state.url = None
            click("Copy URL")
            self.assertEqual(group.status_label.get_label(), "Set a public address first.")
            only_on_the_clipboard(CONNECTOR_URL)
            calls[:] = []
            click("Test")
            self.assertEqual(calls, [["check", "--name", "work"], ["list"], ["tunnel", "status"]])
            self.assertTrue(row.get_expanded())
            steps = group.step_rows["work"]
            self.assertEqual([step.get_title() for step in steps], ["✓ The connector answers on 127.0.0.1:4631 with 4 tools.",
                                                                     "✗ TLS failed: certificate has expired."])
            self.assertEqual([step.has_css_class("error") for step in steps], [False, True])
            self.assertTrue(all(step.get_parent() is not None and not step.get_use_markup() for step in steps))
            click("Test")
            lines = [widget.get_title() for widget in descendants(row) if isinstance(widget, asb.Adw.ActionRow)
                     and widget.get_title().startswith(("✓", "✗"))]
            self.assertEqual(len(lines), 2)
            state.url = CONNECTOR_URL.replace("0123", "4567")
            click("Rotate URL")
            self.assertEqual(calls[-3:], [["rotate", "--name", "work"], ["list"], ["tunnel", "status"]])
            self.assertEqual(group.status_label.get_label(), "New URL copied. Paste it in Work again. The old URL no longer works.")
            only_on_the_clipboard(state.url)
            self.assertIs(group.account_rows["work"], row)
            # A command that fails shows its stderr line in the status, with the error style.
            state.error = "asb connector: no such account"
            click("Remove")
            self.assertEqual((group.status_label.get_label(), group.status_label.has_css_class("error")),
                             ("asb connector: no such account", True))
            self.assertIs(group.account_rows["work"], row)
            self.assertFalse(group.action_running)
            state.error = None
            click("Remove")
            self.assertEqual(calls[-3:], [["unpair", "--name", "work"], ["list"], ["tunnel", "status"]])
            self.assertEqual((group.status_label.get_label(), group.status_label.has_css_class("error")),
                             ("Work was removed. Its URL no longer works.", False))
            self.assertNotIn("work", group.account_rows)
            self.assertIsNone(row.get_parent())
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_add_account_pairs_copies_the_url_and_shows_the_setup_text_of_the_app(self):
        editor, group, calls, state = self.connector_editor([])
        group.refresh()
        self.assertEqual(group.add_account_row.get_title(), "Add account")
        setup = ["URL copied. In Claude, open Settings > Connectors > Add custom connector, paste the URL, and use no sign-in.",
                 "URL copied. In ChatGPT on the web, turn on Developer mode (Settings > Apps > Advanced settings), create a connector, "
                 "paste the URL, and choose No authentication.",
                 "URL copied. Add it as a remote MCP server (Streamable HTTP) with no sign-in."]
        entry, apps = group.new_account_title, group.new_account_apps
        add = self.connector_button(group.add_account_row, "Add")
        self.assertEqual((entry.get_title(), add.get_sensitive()), ("Title", False))
        # Every AI account can send messages, so Add account has no switch.
        self.assertFalse(any(isinstance(widget, asb.Adw.SwitchRow) for widget in descendants(group.add_account_row)))
        for widget, expected in ((entry, "Title (Add account)"), (apps, "App (Add account)"), (add, "Add (Add account)")):
            self.assert_accessible_label(widget, expected)
        self.assertEqual([item.get_string() for item in apps.get_model()], ["Claude Duet", "ChatGPT", "Other"])
        # A title has 1 to 40 characters.
        for text, valid in (("", False), ("   ", False), ("A", True), ("x" * 40, True), ("x" * 50, True)):
            entry.set_text(text)
            self.assertEqual(add.get_sensitive(), valid)
        self.assertEqual(len(entry.get_text()), 40)
        for index, (key, text) in enumerate(zip(("claude-duet", "chatgpt", "other"), setup)):
            state.url = CONNECTOR_URL.replace("0123", f"{index}000")
            entry.set_text("  Personal  ")
            apps.set_selected(index)
            group.add_account_row.set_expanded(True)
            add.emit("clicked")
            self.assertEqual(calls[-3:], [["pair", "--app", key, "--title", "Personal"], ["list"], ["tunnel", "status"]])
            self.assertEqual(group.status_label.get_label(), text)
            self.assertEqual(self.clipboard_text(), state.url)
            # The form is ready for the next account.
            self.assertEqual((entry.get_text(), group.add_account_row.get_expanded(), add.get_sensitive()), ("", False, False))
        copied = state.url
        entry.set_text("Second")
        entry.emit("entry-activated")
        self.assertEqual(calls[-3], ["pair", "--app", "other", "--title", "Second"])
        # No public address: the status says what to do first, and the clipboard keeps its text.
        state.url = None
        entry.set_text("Third")
        add.emit("clicked")
        self.assertEqual(group.status_label.get_label(), "Set a public address first, then use Copy URL.")
        self.assertEqual(self.clipboard_text(), copied)
        # An empty title sends nothing, also with the Enter key.
        count = len(calls)
        entry.set_text("")
        entry.emit("entry-activated")
        self.assertEqual(len(calls), count)
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_rows_have_no_message_switch_the_hint_follows_phone_messages_and_rename_saves_the_title_and_app(self):
        editor, group, calls, state = self.connector_editor([connector_account()])
        group.refresh()
        self.assertFalse(any(isinstance(widget, asb.Adw.SwitchRow) for widget in descendants(group)))
        hint = group.messages_row
        self.assertEqual(hint.get_title(),
                         'AI accounts cannot send messages to sessions until "Send messages from phones" is on in Preferences > Phone.')
        self.assertTrue(hint.has_css_class("warning") and not hint.get_use_markup())
        # Before the phone status is read, the hint stays hidden.
        self.assertFalse(hint.get_visible())
        status = {"devices": [], "addresses": [], "message": True}
        self.phone_status(editor, status)
        self.assertFalse(hint.get_visible())
        self.phone_status(editor, {**status, "message": False})
        self.assertTrue(hint.get_visible())
        self.phone_status(editor, status)
        self.assertFalse(hint.get_visible())
        row = group.account_rows["work"]
        entry = next(widget for widget in descendants(row) if isinstance(widget, asb.Adw.EntryRow))
        apps = next(widget for widget in descendants(row) if isinstance(widget, asb.Gtk.DropDown))
        save = self.connector_button(row, "Save")
        self.assertEqual((entry.get_title(), entry.get_text(), apps.get_selected(), save.get_sensitive()), ("Rename", "Work", 1, True))
        for widget, expected in ((entry, "Rename (ChatGPT · Work)"), (apps, "App (ChatGPT · Work)"), (save, "Save (ChatGPT · Work)")):
            self.assert_accessible_label(widget, expected)
        entry.set_text("New title")
        apps.set_selected(2)
        save.emit("clicked")
        self.assertEqual(calls[-3:], [["rename", "--name", "work", "--title", "New title", "--app", "other"], ["list"], ["tunnel", "status"]])
        self.assertEqual(group.status_label.get_label(), "Account saved.")
        entry.set_text("")
        self.assertFalse(save.get_sensitive())
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_tunnel_steps_browser_continue_and_stop(self):
        editor, group, calls, state = self.connector_editor([])
        group.open_uri = Mock()
        group.refresh()
        self.assertEqual(group.tunnel_row.get_title(), "Public address: off")
        self.assertTrue(group.setup_button.get_visible())
        self.assertFalse(group.stop_button.get_visible())
        state.tunnel["plan"] = {"next": "sign-in", "text": "Join the network.", "commands": [["tailscale", "up", "--accept-dns=false"]]}
        group.setup_button.emit("clicked")
        self.assertEqual(calls[-3], ["tunnel", "plan"])
        self.assertTrue(group.plan_row.get_visible())
        self.assertEqual(group.plan_text.get_label(), "Join the network.")
        self.assertEqual(group.commands.get_label(), "tailscale up --accept-dns=false")
        self.assertTrue(group.commands.get_selectable() and group.commands.has_css_class("monospace"))
        self.connector_button(group.plan_row, "Cancel").emit("clicked")
        self.assertFalse(group.plan_row.get_visible())
        group.setup_button.emit("clicked")
        url = "https://login.tailscale.com/private"
        state.tunnel["setup"] = {"done": "sign-in", "url": url, "next": "sign-in"}
        group.run_button.emit("clicked")
        self.assertEqual(calls[-3], ["tunnel", "setup"])
        group.open_uri.assert_called_once_with(url)
        self.assertTrue(group.continue_button.get_visible())
        self.assertEqual(group.plan_text.get_label(), "Finish this in the browser: Sign in to Tailscale. Then press Continue.")
        self.assertFalse(any(url in widget.get_label() for widget in descendants(group) if isinstance(widget, asb.Gtk.Label)))
        state.tunnel["status"].update(next="funnel")
        state.tunnel["plan"] = {"next": "funnel", "text": "Start Funnel.", "commands": [["tailscale", "funnel", "4631"]]}
        group.continue_button.emit("clicked")
        self.assertEqual(calls[-4:], [["tunnel", "status"], ["tunnel", "plan"], ["list"], ["tunnel", "status"]])
        self.assertEqual(group.commands.get_label(), "tailscale funnel 4631")
        origin = "https://pc.example.net:8443"
        state.data.update(publicUrl=origin, publicUrlSource="detected")
        state.tunnel["setup"] = {"done": "funnel", "url": None, "next": "done", "publicUrl": origin}
        state.tunnel["status"].update(funnel="on", next="done", publicUrl=origin)
        group.run_button.emit("clicked")
        self.assertEqual(calls[-3:], [["tunnel", "setup"], ["list"], ["tunnel", "status"]])
        self.assertEqual(group.status_label.get_label(), f"Public address is on: {origin}.")
        self.assertEqual(group.public_address_row.get_subtitle(), origin + " (detected)")
        self.assertFalse(group.plan_row.get_visible() or group.setup_button.get_visible())
        self.assertTrue(group.stop_button.get_visible())
        state.tunnel["stop"] = {"stopped": True, "httpsPort": 8443}
        state.tunnel["status"].update(funnel="off", next="funnel")
        group.stop_button.emit("clicked")
        self.assertEqual(calls[-3], ["tunnel", "stop"])
        self.assertEqual(group.status_label.get_label(),
                         "Public address is off. The account URLs do not work from outside until you set it up again.")
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_tunnel_next_step_needs_a_new_click_and_stale_commands_go(self):
        editor, group, calls, state = self.connector_editor([])
        state.tunnel["status"].update(next="install")
        state.tunnel["plan"] = {"next": "install", "text": "Install Tailscale.", "commands": [["pkexec", "apt", "install", "tailscale"]]}
        group.refresh()
        group.setup_button.emit("clicked")
        for button, name in ((group.setup_button, "AI accounts"), (group.stop_button, "AI accounts"),
                             (group.removal_stop, "AI accounts"), (group.run_button, "Public address"),
                             (group.continue_button, "Public address"), (self.connector_button(group.plan_row, "Cancel"), "Public address")):
            self.assert_accessible_label(button, f"{button.get_label()} ({name})")
            self.assertTrue(button.get_focusable())
        state.tunnel["setup"] = {"done": "install", "url": None, "next": "start"}
        state.tunnel["plan"] = {"next": "start", "text": "Start Tailscale.", "commands": [["pkexec", "systemctl", "start", "tailscaled"]]}
        state.tunnel["status"].update(next="start")
        group.run_button.emit("clicked")
        self.assertEqual(calls[-4:], [["tunnel", "setup"], ["tunnel", "plan"], ["list"], ["tunnel", "status"]])
        self.assertEqual(group.commands.get_label(), "pkexec systemctl start tailscaled")
        self.assertTrue(group.plan_row.get_visible())
        state.tunnel["status"].update(next="sign-in")
        group.refresh()
        self.assertFalse(group.plan_row.get_visible())
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_tunnel_last_removal_errors_and_unsupported(self):
        editor, group, calls, state = self.connector_editor([connector_account()], port=4645)
        state.tunnel["status"].update(funnel="on", next="done", publicUrl="https://pc.example.net")
        group.refresh()
        self.connector_button(group.account_rows["work"], "Remove").emit("clicked")
        self.assertTrue(group.removal_stop.get_visible())
        self.assertEqual(group.status_label.get_label(), "Work was removed. Its URL no longer works. The public address is still on.")
        state.tunnel["stop"] = "asb connector: cannot stop Funnel"
        group.removal_stop.emit("clicked")
        self.assertEqual(group.status_label.get_label(), state.tunnel["stop"])
        state.tunnel["status"] = {"platform": "unsupported", "next": "unsupported", "funnel": "off"}
        group.refresh()
        self.assertFalse(group.setup_button.get_visible() or group.stop_button.get_visible() or group.removal_stop.get_visible())
        self.assertEqual(group.tunnel_row.get_title(), "Public address setup works on Linux only. Set up a tunnel to 4645 yourself.")
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_public_address_saves_and_clears_through_the_command(self):
        editor, group, calls, state = self.connector_editor([], publicUrl=None, publicUrlSource=None)
        group.refresh()
        entry = group.public_address_entry
        save, clear = self.connector_button(entry, "Save"), self.connector_button(entry, "Clear")
        self.assertEqual((group.public_address_row.get_title(), group.public_address_row.get_subtitle(), save.get_sensitive()),
                         ("Public address", "Not set", False))
        for widget, expected in ((entry, "New public address (AI accounts)"), (save, "Save (AI accounts)"),
                                 (clear, "Clear (AI accounts)")):
            self.assert_accessible_label(widget, expected)
        entry.set_text("https://pc.example.net")
        self.assertTrue(save.get_sensitive())
        save.emit("clicked")
        self.assertEqual(calls[-3:], [["public-url", "https://pc.example.net"], ["list"], ["tunnel", "status"]])
        self.assertEqual((group.status_label.get_label(), entry.get_text()), ("Public address saved.", ""))
        state.data.update(publicUrl="https://pc.example.net", publicUrlSource="detected")
        clear.emit("clicked")
        self.assertEqual(calls[-3:], [["public-url", "--clear"], ["list"], ["tunnel", "status"]])
        self.assertEqual(group.public_address_row.get_subtitle(), "https://pc.example.net (detected)")
        entry.set_text("https://other.example.net")
        entry.emit("entry-activated")
        self.assertEqual(calls[-3], ["public-url", "https://other.example.net"])
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_refresh_keeps_unchanged_rows_shows_list_errors_and_stops_when_hidden(self):
        now = int(time.time() * 1000)
        accounts = [connector_account(label="duet-1", title="Duet 1", deviceId="000000000002", lastRequestAtMs=now - 120_000, requestCount=2),
                    connector_account(deviceId="000000000003")]
        editor, group, calls, state = self.connector_editor(accounts)
        group.refresh()
        rows = dict(group.account_rows)
        rows["work"].set_expanded(True)
        group.refresh()
        # The same data keeps the same rows and the open expander.
        self.assertTrue(all(group.account_rows[label] is row for label, row in rows.items()))
        self.assertTrue(rows["work"].get_expanded())
        # New numbers change the text and the style in place.
        state.data["accounts"][1].update(lastRequestAtMs=now - 60_000, requestCount=1, lastClient="chatgpt")
        group.refresh()
        self.assertTrue(all(group.account_rows[label] is row for label, row in rows.items()))
        self.assertEqual(rows["work"].get_subtitle(), "Label work · Last request 1m ago · 1 requests · chatgpt\nNo messages")
        self.assertFalse(group.subtitle_labels["work"].has_css_class("warning"))
        self.assertTrue(rows["work"].get_expanded())
        # A new title makes new rows.
        state.data["accounts"][1]["title"] = "Work 2"
        group.refresh()
        self.assertTrue(all(group.account_rows[label] is not row for label, row in rows.items()))
        self.assertEqual([row.get_title() for row in group.account_rows.values()], ["ChatGPT · Duet 1", "ChatGPT · Work 2"])
        # A list that fails shows its stderr line and takes the rows away.
        state.list_error = "asb connector: cannot read the connector configuration"
        group.refresh()
        self.assertEqual((group.status_label.get_label(), group.status_label.has_css_class("error")), (state.list_error, True))
        self.assertEqual((group.account_rows, group.accounts), ({}, []))
        # An action keeps its text after a list that works. The error text of a list goes.
        state.list_error = None
        group.refresh()
        self.assertEqual((group.status_label.get_label(), group.status_label.has_css_class("error")), ("", False))
        self.connector_button(group.account_rows["duet-1"], "Copy URL").emit("clicked")
        group.refresh()
        self.assertEqual(group.status_label.get_label(), "URL copied.")
        # A reply that is not valid shows a fixed text and no rows.
        group.runner = lambda args, done: done({"accounts": "no", "running": True}, None)
        group.refresh()
        self.assertEqual((group.status_label.get_label(), group.account_rows), ("The connector response is not valid.", {}))
        group.runner = lambda args, done: done({"accounts": [{"label": "x"}], "running": True}, None)
        group.refresh()
        self.assertEqual((group.status_label.get_label(), group.account_rows), ("The connector response is not valid.", {}))
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_refresh_runs_every_10_seconds_only_while_the_page_shows_and_one_command_runs_at_a_time(self):
        editor, group, calls, state = self.connector_editor([connector_account()])
        pending = []
        group.runner = lambda args, done: pending.append((args, done))
        editor.active = False
        with patch.object(asb.GLib, "timeout_add_seconds", return_value=41) as add, patch.object(asb.GLib, "source_remove") as remove:
            editor.set_active(True)
            add.assert_any_call(10, group.refresh)
            # Each open also reads the phone status, which has the switch "Send messages from phones".
            editor.request_phone.assert_called_once_with()
            self.assertEqual([args for args, _done in pending], [["list"]])
            pending[0][1](copy.deepcopy(state.data), None)
            self.assertEqual(list(group.account_rows), ["work"])
            # One command runs at a time: the others wait for their turn or never start.
            group.action(["url", "--name", "work"], lambda result: "Done.")
            group.action(["unpair", "--name", "work"], lambda result: "No.")
            self.assertTrue(group.refresh())
            self.assertEqual([args for args, _done in pending[2:]], [["url", "--name", "work"]])
            self.assertEqual(group.status_label.get_label(), "Working…")
            pending[2][1]({"url": None}, None)
            self.assertEqual((group.status_label.get_label(), pending[3][0]), ("Done.", ["list"]))
            # A reply after the page was hidden changes nothing, and the timer is gone.
            editor.set_active(False)
            remove.assert_called_once_with(41)
            self.assertIsNone(group.refresh_timer)
            pending[3][1]({**state.data, "accounts": []}, None)
            self.assertEqual(list(group.account_rows), ["work"])
            group.action(["url", "--name", "work"], lambda result: "Late.")
            late = pending[-1][1]
            editor.set_active(False)
            editor.active = True
            editor.set_active(False)
            late({"url": None}, None)
            self.assertEqual(group.status_label.get_label(), "Working…")
        self.assertEqual(GTK_WARNINGS, [])

    def test_connector_runner_calls_the_command_in_a_worker_thread_and_replies_in_the_main_loop(self):
        editor, group, _calls, _state = self.connector_editor([])
        main, seen, replies = threading.get_ident(), [], []
        def command(node, args):
            seen.append((node, args, threading.get_ident()))
            if args[0] == "bad":
                raise ValueError("asb connector: no such account")
            return {"url": "kept"}
        def wait_for(count):
            end = time.monotonic() + 5
            while len(replies) < count and time.monotonic() < end:
                self.drain(.02)
        reply = lambda result, error: replies.append((threading.get_ident(), result, error))
        with patch.object(self.application, "launcher", SimpleNamespace(node="/opt/node")), patch.object(asb, "connector_command", command):
            group.run_in_thread(["url", "--name", "work"], reply)
            wait_for(1)
            group.run_in_thread(["bad"], reply)
            wait_for(2)
        self.assertEqual([item[:2] for item in seen], [("/opt/node", ["url", "--name", "work"]), ("/opt/node", ["bad"])])
        self.assertNotIn(main, [item[2] for item in seen])
        self.assertEqual(replies, [(main, {"url": "kept"}, None), (main, None, "asb connector: no such account")])
        # A launcher without a Node path gives its error in the main loop and starts nothing.
        replies.clear()
        group.run_in_thread(["list"], reply)
        wait_for(1)
        self.assertEqual(replies, [(main, None, "ASB did not get the Node path from its launcher.")])
        self.assertEqual(GTK_WARNINGS, [])

    def test_ai_accounts_and_phone_in_both_orders_and_narrow_navigation(self):
        GTK_WARNINGS.clear()
        listed, requests = [], []
        def request(_base, route, callback, *_args, **_kwargs):
            if route == "/api/phone":
                requests.append(callback)
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", request),
                                   (asb.ConnectorAccounts, "run_in_thread", lambda _self, args, callback: listed.append((args, callback)))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        status = {"addresses": [], "devices": [{"id": "1", "name": "Pixel"}, {"id": "2", "name": "Claude connector"},
                                               {"id": "3", "name": "Claude connector (work)"}]}
        for phone_first in (True, False):
            listed.clear()
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                          theme_path=False, layout_path=False)
            self.addCleanup(window.close)
            window.present(); self.drain(.2)
            window.open_preferences(); self.drain(.2)
            preferences = window.preferences_window
            if phone_first:
                preferences.show_section("phone")
                requests.pop()(status, None)
                self.assertEqual(self.phone_row_titles(preferences.phone_editor), ["Pixel"])
                self.assertIsNone(preferences.ai_accounts_editor)
                self.assertEqual(listed, [])
            preferences.show_section("ai-accounts"); self.drain(.1)
            if not phone_first:
                self.assertIsNone(preferences.phone_editor)
            editor = preferences.ai_accounts_editor
            group = editor.connectors
            self.assertTrue(group.get_mapped())
            self.assertEqual(preferences.ai_accounts.get_prev_sibling().get_label(), "AI accounts")
            self.assertIn(call(10, group.refresh), self.poll_calls.call_args_list)
            self.assertIsNotNone(group.refresh_timer)
            self.assertEqual([args for args, _ in listed], [["list"]])
            late = requests.pop()
            preferences.show_section("phone"); self.drain(.1)
            requests.pop()(status, None)
            self.assertEqual(self.phone_row_titles(preferences.phone_editor), ["Pixel"])
            self.assertIsNone(group.refresh_timer)
            self.assertFalse(group.get_mapped())
            self.assertEqual(len(listed), 1)
            preferences.set_default_size(420, 560); self.drain(.3)
            row = board_listed(preferences.section_list)[4]
            preferences.section_list.emit("row-activated", row); self.drain(.1)
            self.assertEqual((preferences.stack.get_visible_child_name(), preferences.title.get_title()), ("ai-accounts", "AI accounts"))
            self.assertIsNotNone(group.refresh_timer)
            self.assertEqual(len(listed), 2)
            late(status, None)
            listed[0][1](None, "Old error")
            self.assertFalse(editor.loaded)
            self.assertEqual(group.status_label.get_label(), "")
            requests.pop()(status, None)
            self.assertTrue(editor.loaded)
            preferences.go_back()
            self.assertIs(preferences.get_focus(), row)
            self.assertIsNone(group.refresh_timer)
            preferences.show_section("ai-accounts")
            preferences.close(); self.drain(.1)
            self.assertIsNone(group.refresh_timer)
            window.close(); self.drain(.1)
            self.assertTrue(editor.closed)
        self.assertEqual(GTK_WARNINGS, [])

    def test_phone_device_switches_use_saved_global_flags_and_post_exact_permissions(self):
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        editor.active = True
        device = {"id": "012345abcdef", "name": "Pixel", "answer": True, "approve": True, "message": True}
        status = {"devices": [device], "addresses": [], "answer": True, "approve": False, "message": True}
        editor.render_status(status)
        editor.update_controls()
        switches = editor.device_switches[device["id"]]
        row = editor.devices.get_row_at_index(0)
        self.assertEqual(row.get_title(), "Pixel")
        for key, title in (("answer", "Answer questions from phones"), ("approve", "Approve requests from phones"),
                           ("message", "Send messages from phones")):
            row = row.get_next_sibling()
            self.assertIs(row, switches[key])
            self.assertEqual(row.get_title(), title)
            self.assertTrue(row.get_active())
            self.assertEqual(row.get_sensitive(), status[key])
        posted = []
        with patch.object(asb, "request_async",
                          lambda _base, route, callback, _dispatch, method, body: posted.append((route, method, body, callback))):
            switches["answer"].set_active(False)
            self.assertEqual(posted[0][:3], ("/api/phone/devices/012345abcdef/permissions", "POST",
                                            {"answer": False, "approve": True, "message": True}))
            self.assertFalse(switches["message"].get_sensitive())
            posted[0][3](None, "Cannot save.")
            self.assertTrue(switches["answer"].get_active())
            switches["answer"].set_active(False)
            posted[1][3]({**status, "devices": [{**device, "answer": False}]}, None)
        self.assertEqual(len(posted), 2)
        self.assertFalse(switches["answer"].get_active())
        self.assertEqual(editor.message.get_label(), "Saved.")
        editor.render_status({**status, "answer": False, "message": False, "devices": [{**device, "answer": False}]})
        editor.update_controls()
        self.assertTrue(all(not switch.get_sensitive() for switch in switches.values()))

    def test_phone_message_switch_is_independent_and_saves_with_the_form(self):
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        self.assertIs(editor.send_text.get_next_sibling(), editor.message_row)
        self.assertEqual(editor.message_row.get_title(), "Send messages from phones")
        self.assertEqual(editor.message_row.get_subtitle(),
                         "A paired phone can send a message into a supported session. Off by default.")
        self.assertEqual(editor.message_row.get_subtitle_lines(), 0)
        status = {"enabled": False, "port": 4630, "bindAddresses": [], "running": False, "devices": [], "addresses": []}
        # An older engine without the message field: off and insensitive.
        editor.render_status(status, True)
        self.assertFalse(editor.message_row.get_active())
        self.assertFalse(editor.message_row.get_sensitive())
        # The field comes from the engine: sensitive with the text switch off.
        editor.form_loaded = None
        editor.render_status({**status, "sendText": False, "message": False}, True)
        self.assertFalse(editor.message_row.get_active())
        self.assertTrue(editor.message_row.get_sensitive())
        editor.message_row.set_active(True)
        # The text switch does not change the message switch.
        editor.send_text.set_active(True)
        editor.send_text.set_active(False)
        self.assertTrue(editor.message_row.get_active())
        self.assertTrue(editor.message_row.get_sensitive())
        # A saved message loads with the text switch off, and saves without it.
        editor.form_loaded = None
        editor.render_status({**status, "sendText": False, "message": True}, True)
        self.assertTrue(editor.message_row.get_active())
        editor.loaded, editor.active = True, True
        editor.request_phone = Mock()
        editor.apply_settings()
        self.assertEqual(editor.request_phone.call_args.args[2],
                         {"enabled": False, "bindAddresses": [], "port": 4630, "sendText": False, "message": True,
                          "answer": False, "approve": False})

    def test_phone_message_key_is_saved_only_to_an_engine_that_has_it(self):
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        status = {"enabled": False, "port": 4630, "bindAddresses": [], "running": False, "devices": [], "addresses": []}
        editor.render_status(status, True)
        editor.loaded, editor.active, editor.loading = True, True, False
        editor.request_phone = Mock()
        editor.apply_settings()
        body = editor.request_phone.call_args.args[2]
        self.assertEqual(body, {"enabled": False, "bindAddresses": [], "port": 4630, "sendText": False,
                                "answer": False, "approve": False})
        self.assertNotIn("message", body)
        # An engine with the field gets the switch value.
        editor.render_status({**status, "message": False}, True)
        editor.apply_settings()
        self.assertEqual(editor.request_phone.call_args.args[2],
                         {"enabled": False, "bindAddresses": [], "port": 4630, "sendText": False,
                          "answer": False, "approve": False, "message": False})

    def test_phone_files_row_shows_summary_and_confirms_delete(self):
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        self.assertIs(editor.approve.get_next_sibling(), editor.files_row)
        self.assertEqual(editor.files_row.get_title(), "Phone files")
        self.assertEqual(editor.files_row.get_subtitle(),
                         "Files sent from the phone are kept on this PC for 7 days, then deleted.")
        self.assertEqual(editor.files_delete.get_label(), "Delete phone files now")
        self.assertFalse(editor.files_row.get_sensitive())
        self.assertFalse(editor.files_delete.get_sensitive())
        status = {"enabled": False, "port": 4630, "bindAddresses": [], "running": False, "devices": [], "addresses": []}
        editor.render_status(status, True)
        editor.active = True
        editor.render_files({"count": 2, "bytes": 4096})
        self.assertTrue(editor.files_row.get_sensitive())
        self.assertTrue(editor.files_delete.get_sensitive())
        self.assertEqual(editor.files_summary.get_label(), "2 files (4 KB)")
        # Clicking the button opens a confirm dialog; Cancel does nothing, Delete posts /api/phone/files/delete.
        posted = []
        with patch.object(asb, "request_async",
                          lambda _base, route, callback, _dispatch, method="GET", body=None: posted.append((route, method, body, callback))):
            with patch.object(asb.GLib, "idle_add", lambda function, *args: function(*args)):
                editor.confirm_delete_files()
                self.assertIsNotNone(editor.files_dialog)
                editor.files_dialog.emit("response", "cancel")
                self.assertEqual(posted, [])
                editor.files_dialog = None
                editor.confirm_delete_files()
                self.assertIsNotNone(editor.files_dialog)
                editor.files_dialog.emit("response", "delete")
                self.assertEqual(len(posted), 1)
                self.assertEqual(posted[0][:3], ("/api/phone/files/delete", "POST", {}))
                posted[0][3]({"count": 0, "bytes": 0}, None)
                # After delete, the board reads GET /api/phone/files for the real status.
                self.assertEqual(len(posted), 2)
                self.assertEqual(posted[1][:3], ("/api/phone/files", "GET", None))
                posted[1][3]({"count": 0, "bytes": 0}, None)
        self.assertEqual(editor.files_summary.get_label(), "No files (0 B)")
        self.assertFalse(editor.files_delete.get_sensitive())
        self.assertEqual(editor.message.get_label(), "Phone files deleted.")

    def test_phone_answer_switch_needs_the_text_switch_and_saves_with_the_form(self):
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        self.assertIs(editor.send_text.get_next_sibling(), editor.message_row)
        self.assertIs(editor.message_row.get_next_sibling(), editor.answer)
        self.assertIn("asb agent claude-hook install", editor.answer.get_subtitle())
        status = {"enabled": False, "port": 4630, "bindAddresses": [], "running": False, "devices": [], "addresses": []}
        editor.render_status(status, True)
        self.assertFalse(editor.answer.get_active())
        self.assertFalse(editor.answer.get_sensitive())
        editor.send_text.set_active(True)
        self.assertTrue(editor.answer.get_sensitive())
        editor.answer.set_active(True)
        # An unsaved edit stays; turning the text switch off clears it.
        editor.render_status(copy.deepcopy(status), True)
        self.assertTrue(editor.answer.get_active())
        editor.send_text.set_active(False)
        self.assertFalse(editor.answer.get_active())
        self.assertFalse(editor.answer.get_sensitive())
        # The server values load with an unedited form.
        editor.form_loaded = None
        editor.render_status({**status, "sendText": True, "answer": True}, True)
        self.assertTrue(editor.answer.get_active())
        self.assertTrue(editor.answer.get_sensitive())
        editor.loaded, editor.active = True, True
        editor.request_phone = Mock()
        editor.apply_settings()
        self.assertEqual(editor.request_phone.call_args.args[2],
                         {"enabled": False, "bindAddresses": [], "port": 4630, "sendText": True,
                          "answer": True, "approve": False})

    def test_phone_approve_switch_needs_the_answer_switch_and_saves_with_the_form(self):
        preferences = asb.Adw.Window(application=self.application)
        preferences.closed = False
        self.addCleanup(preferences.destroy)
        editor = asb.PhoneEditor(SimpleNamespace(closed=False, base="http://127.0.0.1:1"), preferences)
        preferences.set_content(editor)
        self.assertIs(editor.answer.get_next_sibling(), editor.approve)
        self.assertEqual(editor.approve.get_title(), "Approve requests from phones")
        self.assertEqual(editor.approve.get_subtitle(),
                         "A paired phone can allow or deny the tool requests and approve the plans of Claude Code sessions. The request on the PC stays. "
                         "Claude Code asks only in the Manual and accept-edits modes. Needs question answers on.")
        self.assertEqual(editor.approve.get_subtitle_lines(), 0)
        status = {"enabled": False, "port": 4630, "bindAddresses": [], "running": False, "devices": [], "addresses": []}
        editor.render_status(status, True)
        self.assertFalse(editor.approve.get_active())
        self.assertFalse(editor.approve.get_sensitive())
        editor.send_text.set_active(True)
        self.assertFalse(editor.approve.get_sensitive())
        editor.answer.set_active(True)
        self.assertTrue(editor.approve.get_sensitive())
        editor.approve.set_active(True)
        # An unsaved edit stays; turning the answer switch off clears it, and so does the text switch.
        editor.render_status(copy.deepcopy(status), True)
        self.assertTrue(editor.approve.get_active())
        editor.answer.set_active(False)
        self.assertFalse(editor.approve.get_active())
        self.assertFalse(editor.approve.get_sensitive())
        editor.answer.set_active(True)
        editor.approve.set_active(True)
        editor.send_text.set_active(False)
        self.assertFalse(editor.answer.get_active())
        self.assertFalse(editor.approve.get_active())
        self.assertFalse(editor.approve.get_sensitive())
        # A new install: the two switches show as off until message text is on, then follow the saved values, and nothing counts as an edit.
        fresh = {**status, "sendText": False, "answer": True, "approve": True}
        editor.form_loaded = None
        editor.render_status(fresh, True)
        self.assertEqual((editor.answer.get_active(), editor.approve.get_active()), (False, False))
        editor.render_status({**fresh, "port": 4700}, True)
        self.assertEqual(int(editor.port.get_value()), 4700)
        editor.send_text.set_active(True)
        self.assertEqual((editor.answer.get_active(), editor.approve.get_active()), (True, True))
        # The server values load with an unedited form; a saved approve without answer stays off.
        editor.form_loaded = None
        editor.render_status({**status, "sendText": True, "answer": False, "approve": True}, True)
        self.assertFalse(editor.approve.get_active())
        editor.form_loaded = None
        editor.render_status({**status, "sendText": True, "answer": True, "approve": True}, True)
        self.assertTrue(editor.approve.get_active())
        self.assertTrue(editor.approve.get_sensitive())
        editor.loaded, editor.active = True, True
        editor.request_phone = Mock()
        editor.apply_settings()
        self.assertEqual(editor.request_phone.call_args.args[2],
                         {"enabled": False, "bindAddresses": [], "port": 4630, "sendText": True,
                          "answer": True, "approve": True})

    def test_reconnect_keeps_the_board_and_preferences_and_uses_the_new_engine(self):
        received = [[], []]
        servers = []
        for index in range(2):
            class Handler(BaseHTTPRequestHandler):
                def do_GET(handler, index=index):
                    received[index].append((handler.path.split("?", 1)[0], handler.headers.get("X-ASB-Source-Token")))
                    handler.send_response(200)
                    handler.send_header("Content-Type", "text/event-stream" if handler.path.split("?", 1)[0] == "/api/events" else "application/json")
                    handler.end_headers()
                    if handler.path.split("?", 1)[0] == "/api/events":
                        handler.wfile.write(b": connected\n\n")
                    else:
                        body = mock_dashboard() if handler.path.startswith("/api/dashboard") else {"sources": [], "revision": "r1"}
                        if handler.path == "/api/phone":
                            body = {"devices": [], "addresses": [], "enabled": False, "port": 4630}
                        handler.wfile.write(json.dumps(body).encode())
                def do_POST(handler, index=index):
                    received[index].append((handler.path.split("?", 1)[0], handler.headers.get("X-ASB-Source-Token")))
                    handler.rfile.read(int(handler.headers.get("Content-Length", 0)))
                    handler.send_response(200)
                    handler.end_headers()
                    handler.wfile.write(b"{}")
                def log_message(handler, *_args):
                    pass
            server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
            servers.append(server)
            threading.Thread(target=server.serve_forever, daemon=True).start()
            self.addCleanup(server.server_close)
            self.addCleanup(server.shutdown)
        bases = [f"http://127.0.0.1:{server.server_port}" for server in servers]
        def wait(done):
            end = time.monotonic() + 6
            while not done() and time.monotonic() < end:
                self.drain(.02)
            self.assertTrue(done())
        with patch.object(asb, "SOURCE_TOKEN", "token-a"):
            window = asb.SwitchboardWindow(self.application, bases[0], theme_path=False, layout_path=False)
            self.addCleanup(window.close)
            window.present()
            wait(lambda: any(route == "/api/agent/ui" for route, _token in received[0]) and not window.loading)
            window.open_preferences()
            preferences = window.preferences_window
            preferences.stack.set_visible_child_name("profiles")
            wait(lambda: preferences.profiles_editor and not preferences.profiles_editor.loading)
            editor = preferences.profiles_editor
            preferences.stack.set_visible_child_name("phone")
            wait(lambda: preferences.phone_editor and not preferences.phone_editor.loading)
            phone = preferences.phone_editor
            messages = copy.copy(window.message_seen)
            old_events = window.events
            self.application.reconnect(bases[1], "token-b")
            editor.request_sources()
            phone.request_phone()
            wait(lambda: all(any(route == wanted for route, _token in received[1])
                             for wanted in ("/api/dashboard", "/api/agent/ui", "/api/events", "/api/sources", "/api/phone")))
            self.assertTrue(all(token == "token-b" for route, token in received[1] if route not in ("/api/dashboard", "/api/events", "/api/sources")))
            self.assertEqual(window.base, bases[1])
            self.assertIs(window.preferences_window, preferences)
            self.assertIs(preferences.profiles_editor, editor)
            self.assertFalse(window.closed)
            self.assertFalse(preferences.closed)
            self.assertTrue(old_events.stopped.is_set())
            self.assertEqual(window.events.address.port, servers[1].server_port)
            self.assertEqual(window.message_seen, messages)
            window.close()
            self.application.reconnect(bases[0], "ignored")
            self.assertEqual(window.base, bases[1])

    def test_a_lost_board_stream_follows_a_moved_engine_and_closes_the_board_on_a_quit(self):
        # The launcher start reads a line of a launcher that exits after the start; the follow helper is a fake process.
        token = "ab" * 32
        read, write = os.pipe()
        os.write(write, json.dumps({"url": "http://127.0.0.1:1", "token": token, "pid": 4242, "node": "/opt/node"}).encode() + b"\n")
        os.close(write)
        self.addCleanup(os.close, read)
        replies, inputs = [], []
        def helper(args, **_kwargs):
            written = io.BytesIO()
            return SimpleNamespace(stdin=SimpleNamespace(write=written.write, close=lambda: inputs.append(json.loads(written.getvalue()))),
                                   stdout=io.BytesIO(replies.pop(0)), wait=lambda: None, returncode=0, kill=lambda: None)
        streams = []
        def stream(base, *_args, **kwargs):
            streams.append((base, kwargs.get("on_lost")))
            return SimpleNamespace(close=lambda: None, connected=False)
        close = Mock(return_value=False)
        with patch.object(asb, "SOURCE_TOKEN", ""), patch.object(asb, "EventStream", stream), patch("subprocess.Popen", helper), \
                patch.object(asb, "request_async", lambda *_args, **_kwargs: SimpleNamespace(join=lambda _timeout: None)), \
                patch.object(asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None):
            start = asb.LauncherStart(read, Mock(return_value={"threads": []}))
            start.worker.join(5)
            self.assertEqual(start.address(), "http://127.0.0.1:1")
            start.reconnect(self.application.reconnect, asb.GLib.idle_add, close)
            with patch.object(self.application, "launcher", start):
                window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", theme_path=False, layout_path=False)
            self.addCleanup(window.close)
            # The board stream tells the launcher start through the board, which then checks its tick.
            self.assertEqual((streams, window.engine_lost), ([("http://127.0.0.1:1", window.stream_lost)], start.lost))
            def follow(reply):
                replies.append(reply)
                streams[-1][1]()
                end = time.monotonic() + 5
                while (replies or start.following) and time.monotonic() < end:
                    self.drain(.02)
                self.drain(.05)
            follow(b'{"state":"moved","url":"http://127.0.0.1:2","token":"token-b","pid":5151}\n')
            self.assertEqual(inputs, [{"pid": 4242, "token": token}])
            self.assertEqual((window.base, asb.SOURCE_TOKEN), ("http://127.0.0.1:2", "token-b"))
            # The new stream reports its loss too, and the next helper gets the new engine.
            self.assertEqual(streams[-1], ("http://127.0.0.1:2", window.stream_lost))
            follow(b'{"state":"quit"}\n')
            self.assertEqual(inputs[1], {"pid": 5151, "token": "token-b"})
            close.assert_called_once_with()
            self.assertEqual(window.base, "http://127.0.0.1:2")

    def test_close_reports_once_and_stops_ticks_and_inflight_callbacks(self):
        reports, callbacks, waits = [], [], []
        def request(_base, route, callback, _dispatch, method="GET", body=None, **_kwargs):
            if route == "/api/agent/ui":
                reports.append(body)
                callbacks.append(callback)
            return SimpleNamespace(join=waits.append)
        with patch.object(asb, "SOURCE_TOKEN", "fake-token"), \
                patch.object(asb, "request_async", request), \
                patch.object(asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)), \
                patch.object(asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None):
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", theme_path=False, layout_path=False)
            window.present()
            self.drain(.03)
            window.report_ui()
            self.assertEqual(len(callbacks), 1)
            self.assertTrue(window.ui_report_sending)
            window.close()
            self.assertTrue(window.closed)
            callbacks[0]({}, None)
            self.assertFalse(window.tick())
            window.report_ui()
            window.on_close()
            self.drain(.03)
            self.assertEqual(len(reports), 2)
            self.assertEqual(reports[-1], {"clientId": window.ui_client_id, "closed": True})
            self.assertEqual(waits, [.75])
            self.assertIsNone(window.timer)

    def test_toolbar_c_one_row_corners_search_filters_and_no_counters(self):
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        with tempfile.TemporaryDirectory(prefix="asb-toolbar-c-") as temporary:
            path = Path(temporary) / "layout.json"
            dashboard = mock_dashboard()
            dashboard.pop("persistentUnread")
            dashboard["threads"][30].update(drawer=True, unread=False, pending=False)
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard,
                                          theme_path=False, layout_path=path)
            self.addCleanup(window.close)
            window.present(); window.set_focus(None); self.drain(.3)
            window.make_preferences()
            border_width = window.get_default_size().width - window.get_width()
            self.assertTrue(window.persistent_unread.get_active())
            # Exactly two pills: Drawer and Filters. No app/Pending/Working pills.
            strip_children = []
            child = window.toolbar_strip.get_first_child()
            while child:
                strip_children.append(child)
                child = child.get_next_sibling()
            self.assertEqual(strip_children, [window.drawer_only, window.filters_pill])
            self.assertFalse(hasattr(window, "count"))
            self.assertFalse(hasattr(window, "feedback"))
            self.assertTrue(window.drawer_dot.get_visible())
            self.assertFalse(isinstance(window.drawer_dot, asb.Gtk.Label))
            # Filters pill opens the popover.
            self.assertIsNone(window.filter_popover)
            window.open_filters_popover(); self.drain(.3)
            self.assertIsNotNone(window.filter_popover)
            self.assertIsNotNone(window.filter_popover.get_child())
            # Popover closes and focuses Filters.
            window.filter_popover.popdown(); self.drain(.3)
            self.assertEqual(window.get_focus(), window.filters_pill)
            for width in (520, 680, 1182):
                with self.subTest(width=width):
                    window.set_default_size(width + border_width, 400); self.drain(.3); window.check_geometry(); self.drain(.1)
                    self.assertEqual(window.get_width(), width)
                    current_height = window.window_handle.get_height()
                    pills = [window.drawer_only, window.filters_pill,
                             *(chip for chip, _name in window.filter_chip_widgets.values())]
                    controls = [*pills, window.menu_button, window.window_controls]
                    controls += [window.search_button, window.refresh_button] if width >= 680 else [window.search_button]
                    tallest = max(control.measure(asb.Gtk.Orientation.VERTICAL, -1)[1]
                                  for control in controls if control.get_visible())
                    self.assertLessEqual(current_height, tallest + window.tools.get_margin_top() + window.tools.get_margin_bottom())
                    row_positions = []
                    for pill in pills:
                        if pill.get_visible():
                            found, bounds = pill.compute_bounds(window.toolbar_strip if pill in (window.drawer_only, window.filters_pill) else window.toolbar_scroll)
                            self.assertTrue(found)
                            row_positions.append(round(bounds.origin.y))
                    self.assertEqual(len(set(row_positions)), 1)
                    self.assertEqual(window.app_mark.get_visible(), width >= 320)
                    self.assertEqual(window.search_button.get_visible(), width >= 320)
                    found, before = window.toolbar_end.compute_bounds(window.tools)
                    self.assertTrue(found)
                    self.assertLessEqual(abs(before.origin.x + before.size.width - window.tools.get_width()), 1)
                    window.open_search_from_preferences(); self.drain(.1)
                    self.assertTrue(window.search.get_mapped())
                    self.assertTrue(window.search.has_focus() or window.get_focus().is_ancestor(window.search))
                    window.search.set_text("cx: example")
                    window.search.emit("stop-search")
                    self.drain(.1)
                    self.assertEqual(window.search.get_text(), "")
                    found, after = window.toolbar_end.compute_bounds(window.tools)
                    self.assertTrue(found)
                    self.assertEqual((round(before.origin.x), round(before.origin.y)), (round(after.origin.x), round(after.origin.y)))
            # Chips: Pending, states, profiles, archived, All cards. No digits in labels.
            window.set_pending(True)
            window.states = {"idle", "waiting"}
            window.set_archived(True)
            self.drain(.1)
            keys = set(window.filter_chip_widgets)
            self.assertIn("pending", keys)
            self.assertIn("state:idle", keys)
            self.assertIn("state:waiting", keys)
            self.assertIn("archive", keys)
            for _key, (chip, name) in window.filter_chip_widgets.items():
                label_text = name.get_text()
                self.assertFalse(any(c.isdigit() for c in label_text), label_text)
            # A chip click removes only its value.
            window.filter_chip_widgets["state:idle"][0].emit("clicked"); self.drain(.1)
            self.assertEqual(window.states, {"waiting"})
            self.assertNotIn("state:idle", window.filter_chip_widgets)
            # Delete removes only its value.
            window.filter_chip_widgets["state:waiting"][0].grab_focus(); self.drain(.1)
            window.chip_key(None, asb.Gdk.KEY_Delete, 0, 0, "state:waiting")
            self.assertEqual(window.states, set())
            self.assertNotIn("state:waiting", window.filter_chip_widgets)
            # Pending turns Drawer off and the reverse.
            window.set_pending(True)
            self.assertFalse(window.drawer_only.get_active())
            window.drawer_only.set_active(True); self.drain(.1)
            self.assertFalse(window.pending)
            self.assertNotIn("pending", window.filter_chip_widgets)
            # The search popover keeps its 240px field at wide widths too.
            window.set_default_size(1040 + border_width, 400); self.drain(.3); window.check_geometry(); self.drain(.1)
            self.assertTrue(window.wide_controls)
            window.open_search(); self.drain(.3)
            self.assertGreaterEqual(window.search.get_width(), 240)
            window.clear_search(); self.drain(.2)
            window.reset_width()
            self.assertNotIn("showAppPills", json.loads(path.read_text()) if path.exists() else {})
            window.view_filter.set_selected(1)
            self.assertNotIn("showAppPills", json.loads(path.read_text()) if path.exists() else {})

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_filters_outside_held_click_opens_card_once(self):
        window = self.snapshot_window()
        window.set_default_size(700, 600)
        window.present(); self.drain(.4)
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        window.open_filters_popover(); self.drain(.2)
        window.filter_popover_rows["state:working"].set_active(True)
        self.drain(.5)
        card = list(window.focus_widgets.values())[-1]
        found, point = card.compute_point(window, asb.Graphene.Point().init(card.get_width() / 2, card.get_height() / 2))
        self.assertTrue(found)
        with patch.object(asb, "request_async") as request:
            subprocess.run(["xdotool", "mousemove", "--window", str(window.get_surface().get_xid()),
                            str(round(point.x)), str(round(point.y)), "mousedown", "1"], check=True)
            self.drain(.12)
            subprocess.run(["xdotool", "mouseup", "1"], check=True)
            self.drain(.3)
            self.assertFalse(window.filter_popover.get_visible())
            request.assert_called_once()
            self.assertTrue(request.call_args.args[1].endswith("/open"))
        self.assertIsNot(window.get_focus(), window.filters_pill)

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_click_into_a_just_opened_filters_popover_opens_no_card(self):
        window = self.snapshot_window()
        window.set_default_size(700, 600)
        window.present(); self.drain(.4)
        xid = str(window.get_surface().get_xid())
        subprocess.run(["xdotool", "windowfocus", xid], check=True)
        window.open_filters_popover(); self.drain(.3)
        found, bounds = window.filter_popover.compute_bounds(window)
        self.assertTrue(found)
        x, y = bounds.origin.x + bounds.size.width / 2, bounds.origin.y + bounds.size.height / 2
        window.close_filters_popover(); self.drain(.3)
        picked = window.pick(x, y, asb.Gtk.PickFlags.DEFAULT)
        self.assertIsNotNone(picked.get_ancestor(asb.Gtk.ListBoxRow) if picked else None)
        found, pill = window.filters_pill.compute_point(window, asb.Graphene.Point().init(
            window.filters_pill.get_width() / 2, window.filters_pill.get_height() / 2))
        self.assertTrue(found)
        with patch.object(asb, "request_async") as request:
            # One xdotool call: the press into the popover's place reaches the X server before the popover maps.
            subprocess.run(["xdotool", "mousemove", "--window", xid, str(round(pill.x)), str(round(pill.y)), "click", "1",
                            "mousemove", "--window", xid, str(round(x)), str(round(y)), "mousedown", "1"], check=True)
            self.drain(.1)
            subprocess.run(["xdotool", "mouseup", "1"], check=True)
            self.drain(.3)
            self.assertTrue(window.filter_popover.get_visible())
            self.assertFalse([call for call in request.call_args_list if call.args[1].endswith("/open")])

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys need xdotool and DISPLAY=:9 or :10")
    def test_filters_escape_tab_inactive_and_unmap_close(self):
        window = self.snapshot_window()
        window.present(); self.drain(.3)
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        window.open_filters_popover(); self.drain(.2)
        self.assertIs(window.get_focus().get_ancestor(asb.Gtk.Popover), window.filter_popover)
        subprocess.run(["xdotool", "key", "Escape"], check=True); self.drain(.2)
        self.assertFalse(window.filter_popover.get_visible())
        self.assertIs(window.get_focus(), window.filters_pill)
        window.open_filters_popover(); self.drain(.2)
        window.filter_popover_rows["state:working"].set_active(True)
        self.assertTrue(window.filter_popover_rows["clear"].grab_focus())
        subprocess.run(["xdotool", "key", "Tab"], check=True); self.drain(.2)
        self.assertFalse(window.filter_popover.get_visible())
        self.assertIsNot(window.get_focus(), window.filters_pill)
        window.open_filters_popover(); self.drain(.2)
        with patch.object(window, "is_active", return_value=False):
            window.notify("is-active")
        self.drain(.2)
        self.assertFalse(window.filter_popover.get_visible())
        window.open_filters_popover(); self.drain(.2)
        found, point = window.filters_pill.compute_point(window, asb.Graphene.Point().init(
            window.filters_pill.get_width() / 2, window.filters_pill.get_height() / 2))
        self.assertTrue(found)
        subprocess.run(["xdotool", "mousemove", "--window", str(window.get_surface().get_xid()),
                        str(round(point.x)), str(round(point.y)), "mousedown", "1"], check=True)
        self.drain(.12)
        subprocess.run(["xdotool", "mouseup", "1"], check=True); self.drain(.2)
        self.assertFalse(window.filter_popover.get_visible())
        self.assertIs(window.get_focus(), window.filters_pill)
        window.open_filters_popover(); self.drain(.2)
        window.set_visible(False); self.drain(.2)
        self.assertFalse(window.filter_popover.get_visible())

    def test_cards_that_leave_the_board_are_freed(self):
        window = self.snapshot_window()
        window.set_default_size(700, 600)
        window.present(); self.drain(.4)
        # The Comfortable cards have the copy button.
        window.view_filter.set_selected(1); self.drain(.4)
        gone = ["sample-1", "sample-2", "sample-3"]
        hidden = ["sample-40", "sample-41"]
        # A card of a column far outside the view gets its Comfortable content when its column fills.
        cards = [window.card_for(identity) for identity in gone + hidden]
        for card in cards:
            window.ensure_card_controls(card)
        del card
        self.assertTrue(all(getattr(card, "asb_copy_button", None) is not None for card in cards))
        references = [weakref.ref(card) for card in cards]
        del cards
        # Rows that leave the session list.
        dashboard = mock_dashboard()
        dashboard["threads"] = [row for row in dashboard["threads"] if row["id"] not in gone]
        window.apply_dashboard(dashboard, None)
        self.drain(.3)
        self.assertFalse(set(gone) & set(window.row_cache))
        # A cache trim after a search releases the hidden cards.
        window.card_limit = 2
        window.search.set_text("Build pipeline"); self.drain(.6)
        window.trim_row_cache()
        self.assertFalse(set(hidden) & set(window.row_cache))
        window.search.set_text(""); self.drain(.3)
        gc.collect()
        self.drain(.2)
        gc.collect()
        self.assertEqual([reference() for reference in references], [None] * len(references))

    def test_antigravity_source_editor_keeps_fixed_fields_and_saves_enabled(self):
        requests = []
        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            requests.append((route, callback, method, body))
        with patch.object(asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None), \
             patch.object(asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)), \
             patch.object(asb, "request_async", request):
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                          theme_path=False, layout_path=False)
            self.addCleanup(window.close)
            window.present(); self.drain(.2)
            window.open_preferences(); self.drain(.2)
            preferences = window.preferences_window
            preferences.stack.set_visible_child_name("profiles"); self.drain(.1)
            editor = preferences.profiles_editor
            source = {"id": "antigravity", "provider": "antigravity", "label": "Antigravity CLI", "enabled": True,
                      "builtin": True, "dataDir": "/example/state/asb/agy", "launcher": "", "color": "#8296b4",
                      "showMarker": True, "sessionCount": 1, "status": "ready"}
            next(item for item in reversed(requests) if item[0] == "/api/sources")[1](
                {"sources": [source], "maxSources": 8, "revision": "a" * 64}, None)
            self.drain(.15)
            editor.table.emit("row-activated", board_listed(editor.table)[0]); self.drain(.3)
            self.assertEqual(editor.provider_fixed_name.get_label(), "Antigravity CLI")
            self.assertEqual(editor.launcher_fixed.get_subtitle(), "Not used: ASB does not open CLI sessions.")
            self.assertFalse(editor.provider.get_visible())
            self.assertFalse(editor.data_dir.get_editable())
            self.assertFalse(editor.launcher.get_visible())
            editor.enabled.set_active(False)
            editor.save_source()
            saved = next(item for item in reversed(requests) if item[0] == "/api/sources" and item[2] == "POST")[3]["source"]
            self.assertEqual((saved["id"], saved["provider"], saved["enabled"], saved["launcher"]),
                             ("antigravity", "antigravity", False, ""))

    def test_profiles_show_remote_claude_sessions_only_for_claude_and_save_the_choice(self):
        requests = []
        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            if route != "/api/palette":
                requests.append((route, callback, method, body, headers))
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", request)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        def reply(route, value=None, error=None):
            item = next(item for item in reversed(requests) if item[0] == route)
            item[1](copy.deepcopy(value), error)
            self.drain(.15)
            return item
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.2)
        window.open_preferences(); self.drain(.2)
        preferences = window.preferences_window
        preferences.stack.set_visible_child_name("profiles"); self.drain(.1)
        editor = preferences.profiles_editor
        self.assertEqual(editor.message.get_label(), "Loading profiles…")
        self.assertFalse(editor.bridge_header.get_visible())
        self.assertIsNone(editor.dialog)
        sources = [{"id": "codex", "provider": "codex", "label": "Personal", "enabled": True, "builtin": True,
                    "dataDir": "/example/profiles/codex", "launcher": "", "color": "#8296b4", "showMarker": True,
                    "sessionCount": 5, "status": "ok"},
                   {"id": "studio", "provider": "claude-desktop-code", "label": "Studio", "enabled": True,
                    "dataDir": "/example/profiles/studio", "launcher": "/example/apps/studio.desktop",
                    "projectsDir": "/example/transcripts", "color": "#b28f80", "showMarker": True,
                    "sessionCount": 1, "status": "ready", "remoteClaude": "native"},
                   {"id": "opencode", "provider": "opencode", "label": "OpenCode", "enabled": True, "builtin": True,
                    "dataDir": "/example/profiles/opencode", "launcher": "", "color": "#899e91", "showMarker": True,
                    "sessionCount": 2, "status": "ok"},
                   {"id": "off", "provider": "codex", "label": "Test", "enabled": False,
                    "dataDir": "/example/profiles/off", "launcher": "", "color": "#a28caa", "showMarker": False,
                    "sessionCount": 0, "status": "disabled"}]
        source_reply = {"sources": sources, "maxSources": 8, "revision": "a" * 64}
        reply("/api/sources", source_reply)
        self.assertFalse(editor.message.get_visible())
        self.assertFalse(editor.bridge_header.get_visible())
        self.assertEqual(requests[-1][0], "/api/bridge")
        apps = [{"sourceId": identity, "label": title, "provider": provider, "state": state,
                 "version": version, "live": live, "canInstall": install}
                for identity, title, provider, state, version, live, install in
                (("codex", "Codex", "codex", "ready", "0.8.0", 2, False),
                 ("studio", "Studio", "claude-desktop-code", "missing", None, 0, True),
                 ("opencode", "OpenCode", "opencode", "update", "0.7.0", 1, False))]
        bridge = {"api": 1, "machines": [{"machineId": "self123456", "name": "atlas", "isSelf": True, "state": "ok", "apps": apps}]}
        reply("/api/bridge", bridge)
        self.assertTrue(editor.bridge_header.get_visible())
        self.assertEqual(editor.bridge_header.get_label(), "ASB Bridge")
        self.assertTrue(all(editor.bridge_header.has_css_class(css) for css in ("caption", "dim-label")))
        self.assertEqual(editor.table.get_selection_mode(), asb.Gtk.SelectionMode.NONE)
        self.assertTrue(editor.table.has_css_class("boxed-list"))
        rows = board_listed(editor.table)
        self.assertEqual([row.get_title() for row in rows], ["Personal", "Studio", "OpenCode", "Test"])
        self.assertEqual([row.get_subtitle() for row in rows],
                         ["Codex · 5 chats", "Claude Desktop Code · 1 chat", "OpenCode · 2 chats", "Codex · Off"])
        self.assertEqual([row.asb_state_label.get_label() for row in rows], ["Ready", "Not installed", "Old version", "Off"])
        for row, source, state in zip(rows, sources, ("ready", "missing", "update", None)):
            self.assertTrue(row.get_activatable())
            self.assertFalse(row.get_use_markup())
            self.assertEqual((row.get_title_lines(), row.get_subtitle_lines()), (0, 0))
            self.assertEqual(row.asb_marker.get_valign(), asb.Gtk.Align.CENTER)
            self.assertEqual(row.asb_state_label.get_wrap_mode(), asb.Pango.WrapMode.WORD)
            self.assertEqual(row.asb_state_label.get_natural_wrap_mode(), asb.Gtk.NaturalWrapMode.NONE)
            self.assertTrue(row.asb_state_label.has_css_class("dim-label"))
            if state:
                self.assertEqual(row.asb_state_icon.get_icon_name(), asb.BRIDGE_STATES[state][1])
                self.assertTrue(row.asb_state_icon.has_css_class(asb.BRIDGE_STATES[state][2]))
            else:
                self.assertIsNone(row.asb_state_icon)
            self.assertIn("go-next-symbolic", [node.get_icon_name() for node in descendants(row) if isinstance(node, asb.Gtk.Image)])
            self.assert_accessible_label(row, f"ASB Bridge: {row.asb_state_label.get_label()}. Profile color: {source['color']}",
                                         asb.Gtk.AccessibleProperty.DESCRIPTION)
        header_bounds = editor.bridge_header.compute_bounds(editor)[1]
        state_bounds = rows[0].asb_state_label.compute_bounds(editor)[1]
        header_right = header_bounds.get_x() + header_bounds.get_width()
        state_right = state_bounds.get_x() + state_bounds.get_width()
        self.assertLessEqual(abs(header_right - state_right), 4)
        self.assertEqual(editor.add_button.get_child().get_label(), "Add a profile")
        self.assertEqual(editor.reload_button.get_icon_name(), "view-refresh-symbolic")
        self.assertTrue(editor.reload_button.has_css_class("flat"))
        self.assert_accessible_label(editor.reload_button, "Refresh")
        self.assertEqual(editor.count.get_label(), "4 of 8 profiles")
        editor.table.emit("row-activated", rows[1]); self.drain(.3)
        self.assertIsInstance(editor.dialog, asb.Adw.Dialog)
        self.assertIs(editor.dialog.get_root(), preferences)
        self.assertEqual(editor.dialog.get_content_width(), 560)
        dialog = editor.dialog
        self.assertEqual((editor.dialog_title.get_title(), editor.dialog_title.get_subtitle()),
                         ("Studio", "Claude Desktop Code · 1 chat"))
        # Each folder button opens a file dialog with its own title.
        def buttons(widget):
            child = widget.get_first_child()
            while child:
                if isinstance(child, asb.Gtk.Button):
                    yield child
                yield from buttons(child)
                child = child.get_next_sibling()
        titles = []
        def start(chooser, _parent, _cancellable, callback):
            titles.append(chooser.get_title())
            callback(chooser, None)
        def dismissed(_chooser, _result):
            raise asb.GLib.Error.new_literal(asb.Gtk.dialog_error_quark(), "Dismissed by user", int(asb.Gtk.DialogError.DISMISSED))
        with patch.object(asb.Gtk.FileDialog, "select_folder", start), patch.object(asb.Gtk.FileDialog, "select_folder_finish", dismissed):
            for entry in (editor.projects_dir, editor.data_dir):
                next(button for button in buttons(entry) if button.get_tooltip_text() and button.get_tooltip_text().startswith("Choose ")).emit("clicked")
        self.assertEqual(titles, ["Choose transcript folder", "Choose session folder"])
        self.assertFalse(editor.choosing)
        self.assertEqual(editor.name.get_delegate().get_max_length(), 80)
        self.assertTrue(all(isinstance(widget, asb.Adw.EntryRow) for widget in
                            (editor.name, editor.data_dir, editor.launcher, editor.projects_dir)))
        self.assertEqual(editor.enabled.get_subtitle(), "Show the chats of this profile on the board.")
        self.assertEqual(editor.bridge_row.get_title(), "Not installed")
        self.assertEqual(editor.bridge_row.get_subtitle(), asb.BRIDGE_NONE_BODY)
        self.assertEqual(editor.install_button.get_label(), "Install")
        self.assertEqual(editor.files_group.get_description(), "Choose the app profile folder with claude-code-sessions or Cache. Added profiles need an installed app launcher. An empty Transcript folder uses ~/.claude/projects.")
        self.assertTrue(all(widget.get_visible() for widget in editor.transcript_widgets))
        self.assertTrue(editor.remote_claude.get_use_subtitle())
        self.assertEqual(editor.remote_claude.get_selected(), 2)
        self.assertEqual(editor.remote_claude_note.get_label(), asb.REMOTE_CLAUDE[2][2])
        self.assertGreaterEqual(editor.remote_claude_note.compute_bounds(editor.form)[1].get_y(),
                                editor.remote_claude.compute_bounds(editor.form)[1].get_y() + editor.remote_claude.get_height())
        self.assertTrue(editor.remove_button.get_visible())
        self.assertEqual(editor.color_row.get_subtitle(), "#b28f80")
        for marker, (name, color) in zip(editor.preset_markers, asb.SOURCE_COLOR_PRESETS):
            button = marker.get_parent()
            self.assertTrue(marker.has_css_class("asb-preset-swatch"))
            self.assertTrue(button.has_css_class("flat") and button.has_css_class("circular"))
            self.assertEqual(button.get_tooltip_text(), f"{name}: {color}")
            self.assert_accessible_label(button, f"Use {name} profile color")
            self.assertGreaterEqual(marker.get_width(), 14)
        self.assertFalse(preferences.window_key(None, asb.Gdk.KEY_Escape, 0, 0))
        editor.remote_claude.set_selected(1); self.drain(.05)
        self.assertEqual(editor.remote_claude_note.get_label(), asb.REMOTE_CLAUDE[1][2])
        self.assert_accessible_label(editor.remote_claude, asb.REMOTE_CLAUDE[1][2], asb.Gtk.AccessibleProperty.DESCRIPTION)
        editor.name.set_text("Draft Studio")
        editor.save_button.emit("clicked")
        self.assertEqual(requests[-1][3], {"source": {"id": "studio", "provider": "claude-desktop-code", "label": "Draft Studio",
            "dataDir": "/example/profiles/studio", "launcher": "/example/apps/studio.desktop", "projectsDir": "/example/transcripts",
            "enabled": True, "color": "#b28f80", "showMarker": True, "remoteClaude": "bridge"}})
        self.assertEqual(requests[-1][4], {"If-Match": '"' + "a" * 64 + '"'})
        reply("/api/sources", error="The store is in use.")
        self.assertTrue(editor.editing)
        self.assertEqual(editor.dialog_message.get_label(), "The store is in use.")
        self.assertEqual(editor.name.get_text(), "Draft Studio")
        editor.install_button.emit("clicked")
        self.assertEqual((requests[-1][0], requests[-1][2], requests[-1][3]),
                         ("/api/bridge/install", "POST", {"sourceId": "studio"}))
        self.assertEqual(editor.install_button.get_label(), "Installing…")
        self.assertFalse(editor.install_button.get_sensitive())
        reply("/api/bridge/install", {"ok": True, "output": "ok"})
        self.assertEqual(editor.install_result.get_label(), "Installed.")
        self.drain(.1)
        self.assertTrue(editor.install_result.get_mapped() and editor.remote_claude_note.get_mapped())
        note_y = editor.remote_claude_note.compute_bounds(editor.form)[1].get_y()
        result_y = editor.install_result.compute_bounds(editor.form)[1].get_y()
        self.assertGreater(result_y, note_y)
        self.assertEqual(requests[-1][0], "/api/bridge")
        reply("/api/bridge", bridge)
        preferences.close(); self.drain(.15)
        self.assertTrue(editor.editing)
        window.open_preferences(); self.drain(.15)
        reply("/api/sources", source_reply)
        reply("/api/bridge", bridge)
        self.assertIs(editor.dialog, dialog)
        self.assertTrue(editor.editing)
        self.assertEqual(editor.name.get_text(), "Draft Studio")
        editor.save_button.emit("clicked")
        reply("/api/sources", {**source_reply, "sources": [sources[0], {**sources[1], "label": "Draft Studio", "remoteClaude": "bridge"}, *sources[2:]]})
        self.drain(.3)
        self.assertFalse(editor.editing)
        self.assertEqual(editor.message.get_label(), "Saved.")
        self.assertEqual((editor.editing_id, editor.form_baseline, editor.baseline_source, editor.edit_revision), ("", None, None, None))
        editor.open_source(editor.sources[2]); self.drain(.3)
        self.assertIs(editor.dialog, dialog)
        self.assertFalse(editor.provider.get_visible())
        self.assertTrue(editor.provider_fixed.get_visible())
        self.assertTrue(editor.launcher_fixed.get_visible())
        self.assertEqual(editor.launcher_fixed.get_subtitle(), "Not used: an OpenCode session opens in the OpenCode app when it is installed.")
        self.assertFalse(editor.launcher.get_visible())
        self.assertFalse(editor.data_dir.get_editable())
        self.assertTrue(all(not button.get_sensitive() for button in editor.choose_buttons))
        self.assertFalse(any(widget.get_visible() for widget in editor.transcript_widgets))
        self.assertFalse(editor.remove_button.get_visible())
        self.assertEqual(editor.bridge_row.get_title(), "Old version · 0.7.0 · 1 live")
        self.assertEqual(editor.bridge_row.get_subtitle(), "Update, then restart OpenCode.")
        self.assertIn(editor.files_group.get_description(), (None, ""))
        self.assertTrue(editor.dialog_key(None, asb.Gdk.KEY_Escape, 0, 0)); self.drain(.3)
        preferences.set_default_size(420, 700); self.drain(.3)
        self.assertEqual(preferences.get_width(), 420)
        preferences.show_section("profiles"); self.drain(.3)
        # The editor reloads when its section shows again; the engine answers before a form opens.
        reply("/api/sources", {**source_reply, "sources": editor.sources})
        self.assertFalse(editor.loading)
        GTK_WARNINGS.clear()
        # Check the list and every form at phone width, including long state and error text.
        for source in (None, *editor.sources):
            if source is not None:
                editor.open_source(source)
                self.drain(.3)
            for scroll in (node for node in descendants(preferences) if isinstance(node, asb.Gtk.ScrolledWindow)
                           and node.get_mapped()):
                adjustment = scroll.get_hadjustment()
                self.assertLessEqual(adjustment.get_upper(), adjustment.get_page_size() + 1)
                for row in (node for node in descendants(scroll) if isinstance(node, asb.Gtk.ListBoxRow) and node.get_mapped()):
                    found, bounds = row.compute_bounds(scroll)
                    self.assertTrue(found)
                    self.assertGreaterEqual(bounds.get_x(), -1)
                    self.assertLessEqual(bounds.get_x() + bounds.get_width(), scroll.get_width() + 1)
            if source is not None:
                editor.cancel_form(); self.drain(.3)
        self.assertEqual(GTK_WARNINGS, [])

    def snapshot_window(self):
        """A window that has its first dashboard at once, as when the early request of the launcher start ends first. It is not mapped."""
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", mock_dashboard(), theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        return window

    def test_the_loading_line_shows_from_the_first_frame_and_hides_with_a_list(self):
        for target, name, value in ((asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present()
        self.drain(.2)
        # No list yet: the content area shows one centered dim line; the list is empty and hidden.
        self.assertIsNone(window.dashboard)
        self.assertTrue(window.loading_line.get_visible())
        self.assertEqual(window.loading_line.get_label(), "Reading sessions…")
        self.assertTrue(window.loading_line.has_css_class("dim-label"))
        self.assertEqual(window.loading_line.get_xalign(), .5)
        self.assertFalse(window.scroll.get_visible())
        # The first list hides the line and shows the list; a saved list shows it again above the rows.
        window.apply_dashboard(copy.deepcopy(FIXTURE), None)
        self.drain(.2)
        self.assertFalse(window.loading_line.get_visible())
        self.assertTrue(window.scroll.get_visible())
        self.assertIn("second", window.row_order)
        saved = copy.deepcopy(FIXTURE)
        saved.update(stale=True, savedAtMs=time.time() * 1000 - 1_000)
        window.apply_dashboard(saved, None)
        self.drain(.2)
        self.assertTrue(window.loading_line.get_visible())
        self.assertEqual(window.loading_line.get_label(), "Reading sessions…")
        self.assertIn("second", window.row_order)
        # A fresh list after the saved one hides the line again.
        window.apply_dashboard(copy.deepcopy(FIXTURE), None)
        self.drain(.2)
        self.assertFalse(window.loading_line.get_visible())

    def test_the_snapshot_waits_for_a_drawn_frame_and_saves_one_image(self):
        with tempfile.TemporaryDirectory(prefix="asb-snapshot-") as temporary:
            image = Path(temporary) / "board.png"
            with patch.dict(os.environ, {"ASB_SNAPSHOT": str(image)}), patch.object(asb, "save_snapshot", wraps=asb.save_snapshot) as saved, \
                    contextlib.redirect_stdout(io.StringIO()) as out, contextlib.redirect_stderr(io.StringIO()) as errors:
                window = self.snapshot_window()
                # A window that is not mapped draws no frame, so no save is tried. A fixed timer tried it here and failed.
                self.drain(.6)
                saved.assert_not_called()
                self.assertFalse(image.exists())
                window.present()
                for _attempt in range(100):
                    if image.exists():
                        break
                    self.drain(.1)
                # Later frames must not save it again.
                self.drain(.6)
            self.assertGreater(image.stat().st_size, 0)
            saved.assert_called_once()
            self.assertEqual(out.getvalue(), "Saved the native ASB window image.\n")
            self.assertNotIn("Cannot save the native GTK image", errors.getvalue())

    def test_the_snapshot_starts_one_frame_watch_only_when_asb_snapshot_is_set(self):
        def snapshot_ticks(watch):
            return [item.args[0] for item in watch.call_args_list
                    if getattr(item.args[0], "__self__", None) is not None
                    and isinstance(item.args[0].__self__, asb.SnapshotWatch)]

        with patch.object(asb.SwitchboardWindow, "add_tick_callback") as watch:
            with patch.dict(os.environ):
                os.environ.pop("ASB_SNAPSHOT", None)
                self.snapshot_window()
            self.assertEqual(snapshot_ticks(watch), [])
            with patch.dict(os.environ, {"ASB_SNAPSHOT": "board.png"}):
                window = self.snapshot_window()
                window.apply_dashboard(copy.deepcopy(FIXTURE), None)
            self.assertEqual(len(snapshot_ticks(watch)), 1)

    def test_preferences_sections_reuse_lazy_profiles_theme_and_narrow_layout(self):
        requests = []
        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            if route == "/api/bridge":
                callback({"api": 1, "machines": []}, None)
            elif route != "/api/palette":  # The window shares its palette at start; this test checks the other requests.
                requests.append((route, callback, method, body))
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", request)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.2)
        # The window start makes no Preferences window: the first click on the button makes it.
        self.assertIsNone(window.preferences_window)
        self.assertEqual(sum(isinstance(item, asb.PreferencesWindow) for item in self.application.get_windows()), 0)
        self.assertEqual(requests, [])
        window.activate_action("win.preferences", None); self.drain(.2)
        preferences = window.preferences_window
        self.assertTrue(preferences.get_visible())
        self.assertIsNone(preferences.profiles_editor)
        self.assertEqual(requests, [])
        self.assertEqual((preferences.get_width(), preferences.get_height()), (780, 560))
        self.assertIs(preferences.get_transient_for(), window)
        self.assertTrue(preferences.get_destroy_with_parent())
        self.assertFalse(preferences.get_modal())
        self.assertTrue(preferences.sidebar.get_visible())
        self.assertEqual(preferences.pages.get_visible_child_name(), "section")
        self.assertFalse(preferences.back.get_visible())
        self.assert_accessible_label(window.menu_button, "Main menu")
        window.open_preferences()
        self.assertEqual(sum(isinstance(item, asb.PreferencesWindow) for item in self.application.get_windows()), 1)
        window.states = {"working"}
        window.sync_unread_setting(True)
        self.assertTrue(window.persistent_unread.get_active())
        self.assertEqual(requests, [])
        output = os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS")
        def capture(name):
            self.drain(.15)
            if output:
                self.capture(preferences, Path(output) / ("native-preferences-" + name + ".png"))
        capture("sessions-wide")
        preferences.stack.set_visible_child_name("appearance")
        self.assertEqual(requests, [])
        capture("appearance-wide")
        preferences.stack.set_visible_child_name("profiles"); self.drain(.1)
        self.assertEqual([item[0] for item in requests], ["/api/sources"])
        editor = preferences.profiles_editor
        sources = [{"id": "codex", "provider": "codex", "label": "Personal", "enabled": True, "builtin": True,
                    "dataDir": "/example/profiles/codex", "launcher": "", "color": "#8296b4", "showMarker": True,
                    "sessionCount": 5, "status": "ok"},
                   {"id": "studio", "provider": "claude-desktop-code", "label": "Studio", "enabled": False,
                    "dataDir": "/example/profiles/studio", "launcher": "/example/apps/studio.desktop",
                    "projectsDir": "/example/transcripts", "color": "#b28f80", "showMarker": False,
                    "sessionCount": 3, "status": "disabled"},
                   {"id": "opencode", "provider": "opencode", "label": "OpenCode", "enabled": True, "builtin": True,
                    "dataDir": "/example/profiles/opencode", "launcher": "", "color": "#899e91", "showMarker": True,
                    "sessionCount": 2, "status": "ok"}]
        requests[-1][1]({"sources": sources, "maxSources": 8}, None)
        editor.open_source(sources[0])
        self.assertFalse(editor.provider.get_sensitive())
        self.assertFalse(editor.remove_button.get_sensitive())
        editor.open_source(sources[2])
        self.assertEqual((editor.provider.get_visible(), editor.provider_fixed.get_visible(), editor.provider_fixed.get_title()),
                         (False, True, "App"))
        self.assertEqual((editor.data_dir.get_editable(), editor.launcher.get_editable()), (False, False))
        self.assertTrue(all(not button.get_sensitive() for button in editor.choose_buttons))
        self.assertFalse(any(widget.get_visible() for widget in editor.transcript_widgets))
        editor.open_source(sources[0])
        self.assertEqual((editor.provider.get_visible(), editor.provider_fixed.get_visible(), editor.data_dir.get_editable()),
                         (True, False, True))
        self.assertTrue(all(button.get_sensitive() for button in editor.choose_buttons))
        editor.cancel_form(); self.drain(.3)
        capture("profiles-wide")
        editor.add_source(); self.drain(.3)
        editor.name.set_text("Draft profile")
        self.assertIs(editor.dialog.get_root(), preferences)
        self.assertEqual(window.search.get_text(), "")
        preferences.stack.set_visible_child_name("sessions")
        preferences.stack.set_visible_child_name("profiles")
        self.assertIs(preferences.profiles_editor, editor)
        self.assertEqual(editor.name.get_text(), "Draft profile")
        self.assertEqual(len(requests), 2)
        requests[-1][1]({"sources": sources, "maxSources": 8}, None)
        self.assertEqual(editor.name.get_text(), "Draft profile")
        preferences.close(); self.drain(.1)
        self.assertTrue(window.get_visible())
        self.assertFalse(window.closed)
        self.assertFalse(preferences.get_visible())
        self.assertTrue(editor.cancellable.is_cancelled())
        window.open_preferences(); self.drain(.1)
        self.assertIs(window.preferences_window, preferences)
        self.assertEqual(editor.name.get_text(), "Draft profile")
        self.assertEqual(len(requests), 3)
        requests[-1][1]({"sources": sources, "maxSources": 8}, None)
        self.assertEqual(editor.name.get_text(), "Draft profile")
        preferences.set_default_size(420, 560); self.drain(.3)
        self.assertEqual(preferences.get_width(), 420)
        self.assertFalse(preferences.sidebar.get_visible())
        self.assertEqual(preferences.pages.get_visible_child_name(), "list")
        capture("list-narrow")
        preferences.show_section("profiles"); self.drain(.2)
        capture("profiles-narrow")
        preferences.go_back(); preferences.show_section("sessions"); self.drain(.2)
        self.assertEqual(preferences.get_width(), 420)
        capture("sessions-narrow")
        preferences.go_back(); preferences.show_section("appearance"); self.drain(.2)
        self.assertEqual(preferences.get_width(), 420)
        window.set_theme_pickers(CUSTOM)
        window.theme_mode.set_selected(1)
        window.apply_theme()
        self.assertTrue(window.has_css_class("asb-custom"))
        self.assertTrue(preferences.has_css_class("asb-custom"))
        capture("custom-narrow")
        window.reset_theme()
        self.assertFalse(window.has_css_class("asb-custom"))
        self.assertFalse(preferences.has_css_class("asb-custom"))
        preferences.stack.set_visible_child_name("sessions")
        window.persistent_unread.set_active(False)
        self.assertEqual(requests[-1][0], "/api/settings/unread")
        unread_callback = requests[-1][1]
        preferences.close()
        unread_callback({"persistentUnread": False, "dashboard": copy.deepcopy(FIXTURE)}, None)
        self.assertTrue(window.persistent_unread.get_sensitive())
        self.assertFalse(window.persistent_unread.get_active())
        window.open_preferences()
        # The narrow Profiles page showed again after the section list, so it loaded once more.
        self.assertEqual(sum(route == "/api/sources" for route, *_args in requests), 4)
        editor.reload_sources()
        callback = requests[-1][1]
        window.close(); self.drain(.1)
        self.assertTrue(preferences.closed)
        self.assertTrue(editor.closed)
        self.assertTrue(editor.cancellable.is_cancelled())
        self.assertFalse(callback({"sources": []}, None))
        self.assertEqual(editor.sources, sources)

    def test_preferences_machines_page_flows_dialogs_timer_and_narrow_section(self):
        requests = []
        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            if route == "/api/bridge":
                callback({"api": 1, "machines": []}, None)
            elif route != "/api/palette":
                requests.append((route, callback, method, body))
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", request)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        fingerprint = "3f9a2c71e0b4d58a6c13f7e29b0d4a8851c6e3f70a9b2d4e8c1f5a7b3e6d9c20"
        link = ("asb://join?v=1&g=7d2e91c4b06fa358&a=lan:192.168.1.10,zerotier:10.147.20.12&p=4630"
                f"&f={fingerprint}&c=Q3vX9kR2mT7wLp4sN8bYc1HfDj6Ga0Ze5Uo&n=atlas")
        own = {"machineId": "3f9a2c71e0b4d58a", "name": "atlas"}
        laptop = {"machineId": "8c41e9d27b3a05f6", "name": "laptop", "online": True, "lastOkAtMs": NOW, "isSelf": False,
                  "addresses": [{"kind": "lan", "address": "192.168.1.24"}, {"kind": "zerotier", "address": "10.147.20.31"}]}
        studio = {"machineId": "51b7f0aa3c8e2d9b", "name": "studio", "online": False, "lastOkAtMs": 0, "isSelf": False,
                  "addresses": [{"kind": "zerotier", "address": "10.147.20.77"}]}
        alone = {"groupId": "", "self": own, "networkEnabled": True, "members": [], "phones": []}
        grouped = {"groupId": "7d2e91c4b06fa358", "self": own, "networkEnabled": True, "phones": [{"name": "Pixel 8"}],
                   "members": [{**own, "isSelf": True, "online": True, "lastOkAtMs": NOW, "addresses": []}, laptop, studio]}
        def reply(value, route="/api/group", method="GET", body=None):
            self.assertEqual(requests[-1][0::2] + (requests[-1][3],), (route, method, body))
            requests[-1][1](copy.deepcopy(value), None)
            self.drain(.05)
        def routes():
            return [item[0] for item in requests]
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.2)
        window.open_preferences(); self.drain(.2)
        preferences = window.preferences_window
        preferences.stack.set_visible_child_name("phone"); self.drain(.1)
        self.assertIsNone(preferences.machines_editor)
        self.assertNotIn("/api/group", routes())
        preferences.stack.set_visible_child_name("machines"); self.drain(.1)
        editor = preferences.machines_editor
        self.assertIsNotNone(editor)
        self.assertEqual(routes()[-1], "/api/group")
        self.assertFalse(editor.body.get_visible())
        self.assertEqual(editor.message.get_label(), "Loading the machine group…")
        requests[-1][1](None, "Cannot load or change the machine group. Check that ASB is running, then try again.")
        self.assertTrue(editor.retry.get_visible())
        editor.retry.emit("clicked")
        reply(alone)
        self.assertTrue(editor.body.get_visible())
        self.assertFalse(editor.retry.get_visible())
        self.assertFalse(editor.message.get_visible())
        self.assertEqual((editor.self_row.get_title(), editor.self_row.get_subtitle()), ("atlas", "ID 3f9a2c71\nASB: not known yet"))
        self.assertEqual([widget.get_visible() for widget in (editor.off, editor.alone, editor.others_heading, editor.others,
                                                              editor.phones, editor.join_open, editor.leave_button)],
                         [False, True, False, False, False, True, False])
        self.assertTrue(editor.add_button.get_sensitive() and editor.join_open.get_sensitive())
        self.assertEqual(self.poll_calls.call_args.args[:2], (5, editor.poll))
        count = len(requests)
        with patch.object(asb.GLib, "source_remove") as remove:
            editor.poll_timer = 77
            preferences.stack.set_visible_child_name("sessions"); self.drain(.1)
        remove.assert_called_once_with(77)
        self.assertIsNone(editor.poll_timer)
        self.assertEqual(len(requests), count)
        preferences.stack.set_visible_child_name("machines"); self.drain(.1)
        self.assertEqual(self.poll_calls.call_args.args[:2], (5, editor.poll))
        reply(grouped)
        self.assertEqual([widget.get_visible() for widget in (editor.off, editor.alone, editor.others_heading, editor.others,
                                                              editor.empty, editor.phones, editor.join_open, editor.leave_button)],
                         [False, False, True, True, False, True, False, True])
        rows = [editor.others.get_row_at_index(index) for index in range(2)]
        self.assertIsNone(editor.others.get_row_at_index(2))
        self.assertEqual([(row.get_title(), row.get_subtitle(), row.has_css_class("dim-label")) for row in rows],
                         [("laptop", "Online · ID 8c41e9d2\n192.168.1.24 (Home network) · 10.147.20.31 (ZeroTier)\nASB: not known yet", False),
                          ("studio", "Offline · ID 51b7f0aa\n10.147.20.77 (ZeroTier)\nASB: not known while offline", True)])
        self.assertEqual(editor.phones.get_label(),
                         "Phones in the group: Pixel 8. A phone paired on one machine works with all of them.")
        self.assert_accessible_label(editor.remove_buttons[1], "Remove studio")
        # An older engine sends no update fields: no Update button and no automatic update switch.
        self.assertEqual((editor.update_buttons, editor.self_update.get_visible(), editor.auto_update.get_visible()), ([], False, False))
        self.assertTrue(editor.leave_button.has_css_class("destructive-action"))
        # A poll with the same rows keeps them, so a focused Remove button keeps the focus.
        focused = editor.remove_buttons[1]
        self.assertTrue(focused.grab_focus())
        editor.poll()
        reply(grouped)
        self.assertIs(editor.remove_buttons[1], focused)
        self.assertIs(preferences.get_focus(), focused)
        editor.poll()
        reply({**grouped, "members": [grouped["members"][0], {**laptop, "online": False, "lastOkAtMs": int(time.time() * 1000)}, studio]})
        row = editor.others.get_row_at_index(0)
        self.assertEqual(row.get_subtitle(), "Offline · last seen Just now · ID 8c41e9d2\n"
                                             "192.168.1.24 (Home network) · 10.147.20.31 (ZeroTier)\nASB: not known while offline")
        self.assertTrue(row.has_css_class("dim-label"))
        editor.poll()
        self.assertEqual(routes()[-1], "/api/group")
        reply({**grouped, "members": grouped["members"][:2]})
        self.assertTrue(editor.empty.get_visible() is False and editor.others.get_row_at_index(1) is None)
        editor.request_group()
        reply({**grouped, "members": grouped["members"][:1]})
        self.assertEqual((editor.empty.get_visible(), editor.others.get_visible()), (True, False))
        # Sync pins and marks: on when the engine sends no field, shown only in a group; a change posts the setting and reads the group.
        self.assertTrue(editor.board_sync_box.get_visible() and editor.board_sync.get_active())
        self.assertEqual((editor.board_sync.get_title(), editor.board_sync.get_subtitle()), (
            "Sync pins and marks", "Pins, read marks, mutes, and the drawer are the same on all machines of the group."))
        editor.board_sync.set_active(False)
        reply({**grouped, "boardSync": False}, "/api/group/settings", "POST", {"boardSync": False})
        reply({**grouped, "boardSync": False})
        self.assertFalse(editor.board_sync.get_active())
        self.assertEqual(editor.message.get_label(), "Pins and marks stay on this machine.")
        count = len(requests)
        editor.poll()
        reply({**grouped, "boardSync": True})
        self.assertTrue(editor.board_sync.get_active())
        self.assertEqual(len(requests), count + 1)

        # Network off: the actions are off and the button opens Phone.
        preferences.stack.set_visible_child_name("sessions"); self.drain(.05)
        preferences.stack.set_visible_child_name("machines"); self.drain(.05)
        reply({**alone, "networkEnabled": False})
        self.assertTrue(editor.off.get_visible())
        self.assertFalse(editor.board_sync_box.get_visible())
        self.assertEqual((editor.add_button.get_sensitive(), editor.join_open.get_sensitive()), (False, False))
        count = len(requests)
        editor.add_button.emit("clicked")
        self.assertEqual(len(requests), count)
        editor.off.get_last_child().emit("clicked"); self.drain(.1)
        self.assertEqual(preferences.stack.get_visible_child_name(), "phone")
        self.assertFalse(editor.active)

        # Invite: the panel replaces the actions until a new machine joins or the link expires.
        preferences.stack.set_visible_child_name("machines"); self.drain(.05)
        reply(alone)
        expires = int(time.time() * 1000) + 600_000
        editor.add_button.emit("clicked")
        reply({"link": link, "fingerprint": fingerprint, "expiresAtMs": expires}, "/api/group/invite", "POST", {})
        self.assertEqual((editor.invite_box.get_visible(), editor.actions.get_visible()), (True, False))
        self.assertEqual(editor.link.get_label(), link)
        self.assertEqual(editor.own_fingerprint.get_label(), asb.group_fingerprint(fingerprint))
        self.assertEqual(editor.invite_help.get_label(), asb.machine_invite_text(expires))
        self.assertEqual((editor.qr.get_visible(), editor.qr_help.get_visible()),
                         (asb.qr_matrix(link) is not None, asb.qr_matrix(link) is None))
        self.assert_accessible_label(editor.qr, "Machine join QR code")
        self.assertEqual(editor.qr_help.get_label(),
                         "Install the Python qrcode module and PyGObject cairo support. Run asb doctor for the command.")
        self.assert_accessible_label(editor.own_fingerprint, "Certificate fingerprint")
        editor.poll()
        reply({**grouped, "members": grouped["members"][:1]})
        self.assertTrue(editor.invite_box.get_visible())
        editor.poll()
        reply({**grouped, "members": grouped["members"][:2]})
        self.assertEqual((editor.invite_box.get_visible(), editor.actions.get_visible()), (False, True))
        self.assertEqual(editor.message.get_label(), "Joined: laptop")
        editor.request_group()
        reply(alone)
        editor.add_button.emit("clicked")
        reply({"link": link, "fingerprint": fingerprint, "expiresAtMs": expires}, "/api/group/invite", "POST", {})
        count = len(requests)
        with patch.object(asb.time, "time", return_value=expires / 1000):
            editor.poll()
        self.assertEqual(len(requests), count)
        self.assertFalse(editor.invite_box.get_visible())
        self.assertEqual(editor.message.get_label(), "This join link has expired. Select Add a machine to make a new one.")

        # Join: no request until Join, and an error keeps the panel and its text.
        editor.join_open.emit("clicked")
        self.assertEqual((editor.join_box.get_visible(), editor.actions.get_visible()), (True, False))
        self.assertEqual(len(requests), count)
        self.assertEqual(editor.join_name.get_text(), "atlas")
        editor.join_link.set_text("https://example.com/not-a-link")
        self.assertEqual((editor.not_link.get_visible(), editor.compare.get_visible()), (True, False))
        self.assertFalse(editor.join_button.get_sensitive())
        editor.join_link.set_text(link + "\n")
        self.assertEqual((editor.not_link.get_visible(), editor.compare.get_visible()), (False, True))
        self.assertEqual(editor.compare_heading.get_label(), "Does atlas show this fingerprint?")
        self.assertEqual(editor.inviter_fingerprint.get_label(), asb.group_fingerprint(fingerprint))
        self.assertFalse(editor.same.get_active())
        self.assertFalse(editor.join_button.get_sensitive())
        editor.same.set_active(True)
        self.assertTrue(editor.join_button.get_sensitive())
        editor.join_name.set_text("bad name")
        self.assertFalse(editor.join_button.get_sensitive())
        editor.join_name.set_text(" laptop ")
        self.assertTrue(editor.join_button.get_sensitive())
        self.assertEqual(len(requests), count)
        editor.join_button.emit("clicked")
        self.assertEqual(requests[-1][2:], ("POST", {"link": link, "name": "laptop"}))
        self.assertFalse(editor.join_button.get_sensitive())
        requests[-1][1](None, "This name is taken. Try the name laptop-2.")
        self.assertTrue(editor.join_box.get_visible())
        self.assertEqual((editor.join_link.get_text(), editor.join_name.get_text()), (link + "\n", " laptop "))
        self.assertEqual(editor.message.get_label(), "This name is taken. Try the name laptop-2.")
        self.assertTrue(editor.join_button.get_sensitive())
        editor.join_link.set_text(link)
        self.assertFalse(editor.same.get_active())
        editor.same.set_active(True)
        editor.join_button.emit("clicked")
        reply({"joined": True}, "/api/group/join", "POST", {"link": link, "name": "laptop"})
        self.assertFalse(editor.join_box.get_visible())
        reply(grouped)
        self.assertEqual(editor.message.get_label(), "Joined the group of atlas.")

        # Remove and Leave ask first; Cancel sends nothing.
        for button, heading, response, route, body in (
                (editor.remove_buttons[1], "Remove studio?", "remove", "/api/group/remove", {"machineId": studio["machineId"]}),
                (editor.leave_button, "Leave the group?", "leave", "/api/group/leave", {})):
            count = len(requests)
            button.emit("clicked"); self.drain(.1)
            dialog = editor.dialog
            self.assertEqual(dialog.get_heading(), heading)
            self.assertEqual(dialog.get_default_response(), "cancel")
            self.assertEqual(dialog.get_response_appearance(response), asb.Adw.ResponseAppearance.DESTRUCTIVE)
            dialog.emit("response", "cancel")
            dialog.force_close(); self.drain(.1)
            self.assertIsNone(editor.dialog)
            self.assertEqual(len(requests), count)
            button.emit("clicked"); self.drain(.1)
            editor.dialog.emit("response", response)
            editor.dialog.force_close(); self.drain(.1)
            self.assertEqual(requests[-1][0::2] + (requests[-1][3],), (route, "POST", body))
            reply({}, route, "POST", body)
            reply(grouped)
        self.assertEqual(editor.message.get_label(), "This machine left the group.")
        self.assertEqual(editor.dialog, None)
        editor.remove_buttons[0].emit("clicked"); self.drain(.1)
        self.assertEqual(editor.dialog.get_body(), asb.machine_confirm_body(["studio"], "laptop"))
        preferences.stack.set_visible_child_name("sessions"); self.drain(.1)
        self.assertIsNone(editor.dialog)
        preferences.stack.set_visible_child_name("machines"); self.drain(.1)
        reply(grouped)

        # Narrow: the section list covers the Machines page, so its timer stops until the page shows again.
        preferences.set_default_size(420, 560); self.drain(.3)
        self.assertEqual(preferences.pages.get_visible_child_name(), "list")
        self.assertFalse(editor.active)
        preferences.show_section("machines"); self.drain(.1)
        reply(grouped)
        self.assertTrue(editor.active)
        self.assertEqual(preferences.title.get_title(), "Machines")

        # The custom theme keeps destructive text red.
        normal = editor.add_button.get_color()
        window.set_theme_pickers(CUSTOM)
        window.theme_mode.set_selected(1)
        window.apply_theme(); self.drain(.1)
        self.assertNotEqual(editor.leave_button.get_color().to_string(), editor.add_button.get_color().to_string())
        self.assertNotEqual(editor.add_button.get_color().to_string(), normal.to_string())
        window.reset_theme()
        with patch.object(asb.GLib, "source_remove") as remove:
            editor.poll_timer = 78
            preferences.close(); self.drain(.1)
        remove.assert_called_once_with(78)
        self.assertFalse(editor.active)
        self.assertIsNone(editor.poll_timer)
        window.close(); self.drain(.1)
        self.assertTrue(editor.closed)

    def test_preferences_machines_page_updates_machines_and_sets_automatic_updates(self):
        requests, bridge = [], []
        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            if route == "/api/bridge":
                bridge.append(callback)
            elif route != "/api/palette":
                requests.append((route, callback, method, body))
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", request)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        idle, running = {"state": "idle", "error": ""}, {"state": "running", "error": ""}
        own = {"machineId": "3f9a2c71e0b4d58a", "name": "atlas", "canUpdate": True, "update": idle,
               "asbVersion": "1.26.0", "asbBuild": "a" * 40, "asbBuildAtMs": 2000}
        atlas = {**own, "isSelf": True, "online": True, "lastOkAtMs": NOW, "addresses": []}
        laptop = {**atlas, "machineId": "8c41e9d27b3a05f6", "name": "laptop", "isSelf": False, "asbBuild": "b" * 40, "asbBuildAtMs": 1000}
        studio = {**laptop, "machineId": "51b7f0aa3c8e2d9b", "name": "studio", "online": False, "canUpdate": False, "lastOkAtMs": 0}
        def group(own_change=None, laptop_change=None, **change):
            return {"groupId": "7d2e91c4b06fa358", "self": own, "networkEnabled": True, "phones": [], "boardSync": True, "autoUpdate": False,
                    "members": [{**atlas, **(own_change or {})}, {**laptop, **(laptop_change or {})}, studio], **change}
        lost = asb.MACHINE_GROUP_LOST
        def answer(value, error=None, route="/api/group", method="GET", body=None):
            self.assertEqual(requests[-1][0::2] + (requests[-1][3],), (route, method, body))
            requests[-1][1](copy.deepcopy(value), error)
            self.drain(.05)
        def message():
            return editor.message.get_label() if editor.message.get_visible() else ""
        def suffixes(row):
            widgets, found = [row], []
            while widgets:
                widget = widgets.pop(0)
                if isinstance(widget, asb.Gtk.Button) or widget.has_css_class("caption-heading"):
                    found.append(widget.get_label())
                    continue
                child = widget.get_first_child()
                while child:
                    if child.get_visible():
                        widgets.append(child)
                    child = child.get_next_sibling()
            return found
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.2)
        window.open_preferences(); self.drain(.2)
        preferences = window.preferences_window
        preferences.stack.set_visible_child_name("machines"); self.drain(.1)
        editor = preferences.machines_editor
        answer(group())
        rows = [editor.others.get_row_at_index(index) for index in range(2)]
        # Update comes before Remove, only on the machine that is online, older, and can update.
        self.assertEqual([suffixes(row) for row in (editor.self_row, *rows)], [[], ["Outdated", "Update", "Remove"], ["Outdated", "Remove"]])
        self.assertEqual(rows[1].get_subtitle().split("\n")[1], "ASB 1.26.0 · bbbbbbb · older build than this machine · when last online")
        update = editor.update_buttons[0]
        self.assert_accessible_label(update, "Update laptop")
        # A poll with the same rows keeps the button and its keyboard focus.
        self.assertTrue(update.grab_focus())
        editor.poll()
        answer(group())
        self.assertIs(editor.update_buttons[0], update)
        self.assertIs(preferences.get_focus(), update)

        # Update another machine: one request, no dialog, and the page message goes when the update ends.
        count = len(requests)
        update.emit("clicked")
        self.assertIsNone(editor.dialog)
        self.assertFalse(update.get_sensitive())
        update.emit("clicked")
        self.assertEqual(len(requests), count + 1)
        update_request = {"route": "/api/group/update", "method": "POST", "body": {"machineId": laptop["machineId"]}}
        answer(group(laptop_change={"update": running}), **update_request)
        answer(group(laptop_change={"update": running}))
        self.assertEqual(message(), "Updating laptop…")
        self.assertEqual(suffixes(editor.others.get_row_at_index(0)), ["Outdated", "Remove"])
        self.assertTrue(editor.others.get_row_at_index(0).get_subtitle().endswith(" · updating…"))
        editor.poll()
        answer(group(laptop_change={"update": running, "online": False}))
        self.assertEqual(message(), "Updating laptop…")
        editor.poll()
        answer(group(laptop_change={"asbBuild": own["asbBuild"], "asbBuildAtMs": 2000}))
        self.assertEqual(message(), "")
        self.assertEqual(suffixes(editor.others.get_row_at_index(0)), ["Remove"])
        # The update of another machine does not hide a lost connection, and an engine error is the page message.
        editor.poll()
        answer(None, lost)
        self.assertEqual(message(), lost)
        editor.request_group()
        answer(group())
        editor.update_buttons[0].emit("clicked")
        answer(None, "laptop is offline.", **update_request)
        self.assertEqual(message(), "laptop is offline.")
        self.assertTrue(editor.update_buttons[0].get_sensitive())
        editor.poll()
        answer(group(laptop_change={"update": {"state": "failed", "error": "The update did not finish."}}))
        self.assertTrue(editor.others.get_row_at_index(0).get_subtitle().endswith("\nUpdate failed: The update did not finish."))
        self.assertEqual(suffixes(editor.others.get_row_at_index(0)), ["Outdated", "Update", "Remove"])

        # Update this machine from a newer one: the engine restarts, so a lost connection is not an error.
        newer = {"asbVersion": "1.27.0"}
        editor.request_group()
        answer(group(laptop_change=newer))
        self.assertEqual([suffixes(row) for row in (editor.self_row, editor.others.get_row_at_index(0))], [["Outdated", "Update"], ["Remove"]])
        self.assert_accessible_label(editor.self_update, "Update atlas")
        own_request = {"route": "/api/group/update", "method": "POST", "body": {"machineId": own["machineId"]}}
        editor.self_update.emit("clicked")
        # A Bridge reply draws the old group again while the request runs.
        editor.request_bridge()
        bridge[-1]({"api": 1, "machines": []}, None)
        answer(None, lost, **own_request)
        self.assertEqual(message(), "Updating atlas…")
        editor.poll()
        answer(group(own_change={"update": running}, laptop_change=newer))
        self.assertEqual(suffixes(editor.self_row), ["Outdated"])
        self.assertTrue(editor.self_row.get_subtitle().endswith("ASB 1.26.0 · aaaaaaa · updating…"))
        for error in (lost, "Open ASB again."):
            editor.poll()
            answer(None, error)
            self.assertEqual(message(), "Updating atlas…")
        self.assertFalse(editor.retry.get_visible())
        editor.auto_update.set_active(True)
        answer(None, lost, "/api/group/settings", "POST", {"autoUpdate": True})
        self.assertEqual(message(), "Updating atlas…")
        # An engine that does not come back is an error after 10 minutes.
        editor.poll()
        # drain() waits on the same clock, so the callback runs without it.
        with patch.object(asb.time, "monotonic", return_value=time.monotonic() + 601):
            requests[-1][1](None, lost)
        self.assertEqual(message(), lost)
        editor.poll()
        answer(None, lost)
        self.assertEqual(message(), "Updating atlas…")
        editor.poll()
        answer(group(own_change=newer, laptop_change=newer))
        self.assertEqual(message(), "")
        self.assertEqual(suffixes(editor.self_row), [])
        editor.poll()
        answer(None, lost)
        self.assertEqual(message(), lost)

        # The switch follows the engine, and a change posts only its own key.
        self.assertTrue(editor.auto_update.get_visible())
        self.assertFalse(editor.auto_update.get_active())
        self.assertEqual((editor.auto_update.get_title(), editor.auto_update.get_subtitle()), (
            "Update ASB automatically", "This machine installs a newer ASB from another machine in the group."))
        for enabled, text in ((True, "This machine updates ASB automatically."), (False, "Automatic updates are off on this machine.")):
            editor.auto_update.set_active(enabled)
            answer(group(autoUpdate=enabled), None, "/api/group/settings", "POST", {"autoUpdate": enabled})
            answer(group(autoUpdate=enabled))
            self.assertEqual((editor.auto_update.get_active(), message()), (enabled, text))
        count = len(requests)
        editor.poll()
        answer(group(autoUpdate=True))
        self.assertTrue(editor.auto_update.get_active() and editor.board_sync.get_active())
        self.assertEqual(len(requests), count + 1)
        # The buttons fit the narrow window.
        editor.request_group()
        answer(group())
        preferences.set_default_size(420, 560); self.drain(.3)
        preferences.show_section("machines"); self.drain(.1)
        answer(group())
        self.assertLessEqual(preferences.get_width(), 420)

    def test_preferences_usage_page_loads_applies_backs_up_and_runs_file_jobs(self):
        requests = []
        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            if route == "/api/bridge":
                callback({"api": 1, "machines": []}, None)
            elif route.startswith("/api/usage/"):
                requests.append((route, callback, method, body))
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", request)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        default = str(Path.home() / ".config" / "asb-test" / "usage" / "backups")
        old = int(asb.datetime(2025, 3, 4, 3, 0).timestamp() * 1000)
        files = [{"name": "asb-usage-atlas-5eed0c0d-2025-03-04.json", "date": "2025-03-04", "bytes": 1234567, "modifiedAtMs": old},
                 {"name": "asb-usage-atlas-5eed0c0d-2025-03-03.json", "date": "2025-03-03", "bytes": 512, "modifiedAtMs": old - 86_400_000}]
        def status(**changes):
            return {"enabled": True, "time": "03:00", "keep": 5, "folder": "", "path": default, "defaultPath": default,
                    "nextAtMs": int(time.time() * 1000) + 10 * 86_400_000, "running": False, "files": files,
                    "lastError": {"atMs": old, "message": "Disk full."}, **changes}
        def reply(value, route="/api/usage/backup", method="GET", body=None, error=None):
            self.assertEqual(requests[-1][0::2] + (requests[-1][3],), (route, method, body))
            requests[-1][1](copy.deepcopy(value), error)
            self.drain(.05)
        def wait(done):
            end = time.monotonic() + 6
            while not done() and time.monotonic() < end:
                self.drain(.02)
            self.assertTrue(done())
        def rows(listbox):
            return [(row.get_title(), row.get_subtitle()) for row in board_listed(listbox)]
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.2)
        window.open_preferences(); self.drain(.2)
        preferences = window.preferences_window
        # 1. Eight sections, in the same order in the narrow list and in the stack.
        titles = ["Sessions", "Appearance", "Profiles", "Phone", "AI accounts", "Machines", "Usage", "Features"]
        pages = preferences.stack.get_pages()
        self.assertEqual([row.get_title() for row in board_listed(preferences.section_list)], titles)
        self.assertEqual([pages.get_item(n).get_title() for n in range(pages.get_n_items())], titles)
        self.assertIsNone(preferences.usage_editor)
        self.assertEqual(requests, [])

        # 2. The first open loads the status once and fills the page.
        preferences.stack.set_visible_child_name("usage"); self.drain(.1)
        editor = preferences.usage_editor
        self.assertEqual([item[0::2] for item in requests], [("/api/usage/backup", "GET")])
        self.assertEqual(editor.message.get_label(), "Loading usage backups…")
        self.assertFalse(editor.settings.get_sensitive() or editor.apply.get_sensitive() or editor.backup_now.get_sensitive())
        reply(status())
        self.assertEqual(len(requests), 1)
        self.assertTrue(editor.enabled.get_active())
        self.assertEqual((editor.hour.get_text(), editor.minute.get_text(), int(editor.keep.get_value())), ("03", "00", 5))
        self.assertEqual(editor.folder_row.get_subtitle(), "~/.config/asb-test/usage/backups")
        self.assertEqual(editor.folder_row.get_tooltip_text(), default)
        self.assertFalse(editor.default_row.get_visible())
        self.assertEqual(rows(editor.files), [(files[0]["name"], f"{asb.backup_when(old, time.time() * 1000)} · 1.2 MB"),
                                              (files[1]["name"], f"{asb.backup_when(old - 86_400_000, time.time() * 1000)} · 512 bytes")])
        self.assertTrue(editor.files.get_visible())
        self.assertFalse(editor.files_empty.get_visible())
        self.assertEqual(editor.next_label.get_label(), asb.backup_next_text(status(), time.time() * 1000))
        self.assertTrue(editor.next_label.get_label().startswith("Next backup: 20"))
        self.assertEqual((editor.error_label.get_label(), editor.error_label.get_visible()), ("Last backup failed: Disk full.", True))
        self.assertEqual(editor.message.get_label(), "")
        self.assertTrue(editor.settings.get_sensitive() and editor.apply.get_sensitive() and editor.backup_now.get_sensitive())
        # The widget order, titles, and accessible labels.
        order = []
        child = editor.get_first_child()
        while child:
            order.append(child)
            child = child.get_next_sibling()
        self.assertEqual(order[0], editor.settings)
        self.assertEqual([order[1].get_first_child(), order[1].get_last_child()], [editor.apply, editor.retry])
        self.assertEqual(order[2:4], [editor.message, order[3]])
        self.assertEqual(order[3].get_label(), "Backups")
        self.assertEqual(order[4:8], [editor.next_label, editor.error_label, editor.files, editor.files_empty])
        self.assertEqual(board_children(order[8]), [editor.backup_now, editor.export_button, editor.import_button])
        self.assertEqual([button.get_label() for button in board_children(order[8])], ["Back up now", "Export…", "Import…"])
        self.assertTrue(order[9].get_label().startswith("Each file holds the usage of every machine in the group."))
        self.assertEqual(len(order), 10)
        self.assertEqual(board_listed(editor.settings), [editor.enabled, editor.time_row, editor.keep, editor.folder_row, editor.default_row])
        self.assertEqual([row.get_title() for row in board_listed(editor.settings)], ["Daily backup", "Time", "Files to keep", "Folder", "Default folder"])
        self.assert_accessible_label(editor.hour, "Backup hour")
        self.assert_accessible_label(editor.minute, "Backup minute")
        self.assert_accessible_label(editor.open_folder, "Open the backup folder")
        self.assert_accessible_label(editor.use_default, "Use the default folder")
        self.assertEqual(editor.change_folder.get_label(), "Change…")

        # 3. Apply sends the edited form; the reply fills it again.
        editor.enabled.set_active(False)
        editor.hour.set_value(4)
        editor.minute.set_value(30)
        editor.keep.set_value(3)
        editor.apply.emit("clicked")
        self.assertEqual(editor.message.get_label(), "Saving…")
        self.assertFalse(editor.apply.get_sensitive() or editor.settings.get_sensitive() or editor.import_button.get_sensitive())
        reply(status(enabled=False, time="04:30", keep=3, nextAtMs=None), "/api/usage/backup/settings", "POST",
              {"enabled": False, "time": "04:30", "keep": 3, "folder": ""})
        self.assertEqual(editor.message.get_label(), "Saved.")
        self.assertEqual(editor.next_label.get_label(), "Daily backup is off.")
        self.assertEqual((editor.hour.get_text(), editor.minute.get_text()), ("04", "30"))

        # 4. A custom folder shows the default folder row; Use goes back to the default folder.
        preferences.stack.set_visible_child_name("sessions"); self.drain(.05)
        preferences.stack.set_visible_child_name("usage"); self.drain(.05)
        reply(status(folder="/srv/asb-test/backups", path="/srv/asb-test/backups", lastError=None, files=[]))
        self.assertEqual(editor.folder_row.get_subtitle(), "/srv/asb-test/backups")
        self.assertTrue(editor.default_row.get_visible())
        self.assertEqual(editor.default_row.get_subtitle(), "~/.config/asb-test/usage/backups")
        self.assertFalse(editor.error_label.get_visible())
        self.assertEqual((editor.files.get_visible(), editor.files_empty.get_visible()), (False, True))
        self.assertEqual(editor.files_empty.get_label(), "No backups yet.")
        editor.use_default.emit("clicked")
        self.assertFalse(editor.default_row.get_visible())
        self.assertEqual(editor.folder_row.get_subtitle(), "~/.config/asb-test/usage/backups")
        editor.apply.emit("clicked")
        reply(status(), "/api/usage/backup/settings", "POST", {"enabled": True, "time": "03:00", "keep": 5, "folder": ""})

        # 5. Back up now keeps an unsaved edit and shows the new file.
        editor.keep.set_value(7)
        editor.backup_now.emit("clicked")
        self.assertEqual(editor.message.get_label(), "Backing up…")
        made = {"name": "asb-usage-atlas-5eed0c0d-2026-10-27.json", "path": default + "/x.json", "machines": 3, "hours": 3071}
        reply({**status(files=files[:1], lastError=None), "made": made}, "/api/usage/backup/now", "POST", {})
        self.assertEqual(editor.message.get_label(), "Saved the usage of 3 machines (3,071 hours) to asb-usage-atlas-5eed0c0d-2026-10-27.json.")
        self.assertEqual(int(editor.keep.get_value()), 7)
        self.assertEqual(len(board_listed(editor.files)), 1)
        self.assertFalse(editor.error_label.get_visible())

        # 6. Errors, a failed first load with Retry, and a late reply after the page hides.
        editor.apply.emit("clicked")
        reply(None, "/api/usage/backup/settings", "POST", {"enabled": True, "time": "03:00", "keep": 7, "folder": ""},
              error="This folder does not exist.")
        self.assertEqual(editor.message.get_label(), "This folder does not exist.")
        self.assertEqual(int(editor.keep.get_value()), 7)
        self.assertFalse(editor.retry.get_visible())
        editor.backup_now.emit("clicked")
        reply(status(), "/api/usage/backup/now", "POST", {})
        self.assertEqual(editor.message.get_label(), "The usage backup response is not valid. Try again.")
        preferences.stack.set_visible_child_name("sessions"); self.drain(.05)
        preferences.stack.set_visible_child_name("usage"); self.drain(.05)
        reply(None, error="Cannot load or change usage backups. Check that ASB is running, then try again.")
        self.assertTrue(editor.retry.get_visible() and editor.retry.get_sensitive())
        self.assertFalse(editor.settings.get_sensitive())
        editor.retry.emit("clicked")
        self.assertFalse(editor.retry.get_visible())
        late = requests[-1][1]
        preferences.stack.set_visible_child_name("sessions"); self.drain(.05)
        self.assertFalse(editor.active)
        late(status(keep=9), None)
        self.assertNotEqual(int(editor.keep.get_value()), 9)
        self.assertEqual(editor.message.get_label(), "Loading usage backups…")
        count = len(requests)
        editor.backup_now.emit("clicked")
        self.assertEqual(len(requests), count)

        # 8. Folder, Open, Export, and Import with patched dialogs and file jobs.
        preferences.stack.set_visible_child_name("usage"); self.drain(.05)
        reply(status())
        with tempfile.TemporaryDirectory(prefix="asb-usage-board-") as temporary:
            chosen, launched, jobs = [], [], []
            def finish_with(value):
                def finish(_dialog, _result):
                    if isinstance(value, Exception):
                        raise value
                    return value
                return finish
            def start(dialog, parent, cancellable, callback):
                chosen.append((dialog.get_title(), parent, cancellable))
                callback(dialog, None)
            dismissed = asb.GLib.Error.new_literal(asb.Gtk.dialog_error_quark(), "Dismissed by user", int(asb.Gtk.DialogError.DISMISSED))
            folder = asb.Gio.File.new_for_path(temporary)
            with patch.object(asb.Gtk.FileDialog, "select_folder", start), \
                    patch.object(asb.Gtk.FileDialog, "select_folder_finish", finish_with(folder)):
                editor.change_folder.emit("clicked")
            self.assertEqual(chosen[-1][:2], ("Choose the backup folder", preferences))
            self.assertTrue(editor.default_row.get_visible())
            self.assertEqual(editor.folder_row.get_subtitle(), asb.short_home_path(temporary, Path.home()))
            with patch.object(asb.Gtk.FileDialog, "select_folder", start), \
                    patch.object(asb.Gtk.FileDialog, "select_folder_finish", finish_with(asb.Gio.File.new_for_uri("https://example.invalid/b"))):
                editor.change_folder.emit("clicked")
            self.assertEqual(editor.message.get_label(), "Choose a local folder.")
            editor.message.set_label("")
            with patch.object(asb.Gtk.FileDialog, "select_folder", start), \
                    patch.object(asb.Gtk.FileDialog, "select_folder_finish", finish_with(dismissed)):
                editor.change_folder.emit("clicked")
            self.assertEqual(editor.message.get_label(), "")
            self.assertFalse(editor.loading)
            def launch(launcher, parent, cancellable, callback):
                launched.append((launcher.get_file().get_path(), parent))
                callback(launcher, None)
            failure = asb.GLib.Error.new_literal(asb.Gio.io_error_quark(), "No handler", int(asb.Gio.IOErrorEnum.NOT_SUPPORTED))
            with patch.object(asb.Gtk.FileLauncher, "launch", launch), \
                    patch.object(asb.Gtk.FileLauncher, "launch_finish", finish_with(failure)):
                editor.open_folder.emit("clicked")
            self.assertEqual(launched, [(temporary, preferences)])
            self.assertEqual(editor.message.get_label(), "Cannot open the folder.")
            editor.use_default.emit("clicked")
            with patch.object(asb.Gtk.FileLauncher, "launch", launch), \
                    patch.object(asb.Gtk.FileLauncher, "launch_finish", finish_with(True)):
                editor.open_folder.emit("clicked")
            self.assertEqual(launched[-1], (default, preferences))
            target = str(Path(temporary) / "asb-usage-2026-10-27.json")
            names = []
            def save(dialog, parent, cancellable, callback):
                names.append(dialog.get_initial_name())
                start(dialog, parent, cancellable, callback)
            def export(base, path):
                jobs.append(("export", base, path, threading.current_thread() is threading.main_thread()))
                return "Saved the usage of 2 machines (4 hours) to asb-usage-2026-10-27.json."
            with patch.object(asb.Gtk.FileDialog, "save", save), \
                    patch.object(asb.Gtk.FileDialog, "save_finish", finish_with(asb.Gio.File.new_for_path(target))), \
                    patch.object(asb, "export_usage_file", export):
                editor.export_button.emit("clicked")
                # The result comes back with GLib.idle_add, so the message shows until the main loop runs.
                self.assertEqual((editor.message.get_label(), editor.loading), ("Exporting…", True))
                wait(lambda: not editor.loading)
            self.assertEqual(chosen[-1][0], "Export usage")
            self.assertEqual(names, [asb.usage_export_name(time.time() * 1000)])
            self.assertEqual(jobs, [("export", "http://127.0.0.1:1", target, False)])
            self.assertEqual(editor.message.get_label(), "Saved the usage of 2 machines (4 hours) to asb-usage-2026-10-27.json.")
            filters = []
            def open_file(dialog, parent, cancellable, callback):
                listed = dialog.get_filters()
                filters.append(([listed.get_item(n).get_name() for n in range(listed.get_n_items())], dialog.get_default_filter().get_name()))
                start(dialog, parent, cancellable, callback)
            def import_file(base, path):
                jobs.append(("import", base, path))
                if len(jobs) > 2:
                    raise RuntimeError("This file is not an ASB usage export.")
                return "Imported the usage of 1 machine: homeLP (1,497 hours)."
            with patch.object(asb.Gtk.FileDialog, "open", open_file), \
                    patch.object(asb.Gtk.FileDialog, "open_finish", finish_with(asb.Gio.File.new_for_path(target))), \
                    patch.object(asb, "import_usage_file", import_file):
                editor.import_button.emit("clicked")
                wait(lambda: not editor.loading)
                self.assertEqual(editor.message.get_label(), "Imported the usage of 1 machine: homeLP (1,497 hours).")
                editor.import_button.emit("clicked")
                wait(lambda: not editor.loading)
                self.assertEqual(editor.message.get_label(), "This file is not an ASB usage export.")
            self.assertEqual(chosen[-1][0], "Import usage")
            self.assertEqual(filters[0], (["ASB usage files", "All files"], "ASB usage files"))
            self.assertEqual(jobs[1:], [("import", "http://127.0.0.1:1", target), ("import", "http://127.0.0.1:1", target)])
            # A file job of a hidden page is dropped, and the dialog of a hidden page is cancelled.
            release = threading.Event()
            def slow(_base, _path):
                release.wait(5)
                return "late"
            with patch.object(asb.Gtk.FileDialog, "open", open_file), \
                    patch.object(asb.Gtk.FileDialog, "open_finish", finish_with(asb.Gio.File.new_for_path(target))), \
                    patch.object(asb, "import_usage_file", slow):
                editor.import_button.emit("clicked")
                self.assertEqual(editor.message.get_label(), "Importing…")
                self.assertTrue(editor.loading and not editor.export_button.get_sensitive())
                preferences.stack.set_visible_child_name("sessions"); self.drain(.05)
                release.set()
                self.drain(.2)
            self.assertEqual(editor.message.get_label(), "Importing…")
            preferences.stack.set_visible_child_name("usage"); self.drain(.05)
            reply(status())
            pending = []
            with patch.object(asb.Gtk.FileDialog, "save", lambda dialog, parent, cancellable, callback: pending.append(cancellable)):
                editor.export_button.emit("clicked")
            self.assertTrue(editor.loading)
            preferences.stack.set_visible_child_name("sessions"); self.drain(.05)
            self.assertTrue(pending[0].is_cancelled())
            self.assertFalse(editor.loading)

        # 7. The narrow page opens from the section list without GTK warnings.
        GTK_WARNINGS.clear()
        preferences.set_default_size(420, 560); self.drain(.3)
        self.assertEqual(preferences.pages.get_visible_child_name(), "list")
        row = board_listed(preferences.section_list)[6]
        preferences.section_list.emit("row-activated", row); self.drain(.2)
        self.assertEqual((preferences.stack.get_visible_child_name(), preferences.title.get_title()), ("usage", "Usage"))
        reply(status())
        self.drain(.2)
        self.assertTrue(editor.active and editor.get_mapped())
        self.assertEqual(preferences.get_width(), 420)
        # The page margins are 20 px on each side.
        self.assertLessEqual(editor.measure(asb.Gtk.Orientation.HORIZONTAL, -1)[0], 420 - 40)
        self.assertEqual(GTK_WARNINGS, [])
        output = os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS")
        if output:
            self.capture(preferences, Path(output) / "native-preferences-usage-narrow.png")
        preferences.close(); self.drain(.1)
        self.assertFalse(editor.active)
        window.close(); self.drain(.1)
        self.assertTrue(editor.closed)

    def test_preferences_features_section_lists_the_features_and_runs_add_and_remove(self):
        GTK_WARNINGS.clear()
        sent = []
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                   (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                   (asb, "request_async", lambda *_args, **_kwargs: None),
                                   (asb.ConnectorAccounts, "run_in_thread", lambda _self, _args, _callback: None),
                                   (asb.FeaturesEditor, "run_in_thread", lambda _self, args, callback: sent.append((args, callback)))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        def commands():
            return [args for args, _callback in sent]
        def reply(value, error=None):
            sent[-1][1](copy.deepcopy(value), error)
            self.drain(.05)
        def rows():
            return [(row.get_title(), row.get_subtitle()) for row in board_listed(editor.feature_list)]
        def show(name):
            preferences.stack.set_visible_child_name(name); self.drain(.05)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.2)
        window.open_preferences(); self.drain(.2)
        preferences = window.preferences_window
        # 1. The first load: one row shows the progress.
        self.assertIsNone(preferences.features_editor)
        self.assertEqual(sent, [])
        show("features")
        editor = preferences.features_editor
        self.assertIs(editor.get_parent(), preferences.features)
        self.assertEqual(commands(), [["list"]])
        self.assertEqual(rows(), [("Checking features…", "")])
        self.assertEqual(editor.status_label.get_label(), "")
        reply(features_reply())

        # 2. A row for each feature in the order of the list, with its state word and a switch or an Open button.
        listed = features_reply()["features"]
        self.assertEqual(rows(), [(item["name"], item["detail"]) for item in listed])
        self.assertTrue(all(not row.get_use_markup() and row.get_subtitle_lines() == 0 for row in board_listed(editor.feature_list)))
        self.assertTrue(editor.feature_list.has_css_class("boxed-list"))
        self.assertEqual(editor.feature_list.get_selection_mode(), asb.Gtk.SelectionMode.NONE)
        self.assertEqual([editor.rows[item["id"]][1].get_label() for item in listed],
                         ["On", "Off", "Partly on", "Not available", "On", "Off", "Off", "On"])
        self.assertTrue(all(editor.rows[item["id"]][1].has_css_class(name) for item in listed for name in ("dim-label", "caption")))
        switches = {identity: editor.rows[identity][2] for identity in ("phone-answers", "agy-sessions", "pi-sessions", "panel")}
        self.assertEqual([editor.rows[identity][2] for identity in ("bridge", "phone", "group", "connector")], [None] * 4)
        self.assertEqual([(switch.get_active(), switch.get_sensitive()) for switch in switches.values()],
                         [(True, True), (False, False), (True, True), (False, True)])
        for identity, title in (("phone-answers", "Phone answers"), ("agy-sessions", "Antigravity sessions"), ("pi-sessions", "Pi sessions"),
                                ("panel", "Top-bar panel")):
            self.assert_accessible_label(switches[identity], title)
            self.assertEqual(switches[identity].get_valign(), asb.Gtk.Align.CENTER)
        opens = {identity: next(button for button in descendants(editor.rows[identity][0]) if isinstance(button, asb.Gtk.Button))
                 for identity in ("bridge", "phone", "group", "connector")}
        for identity, title in (("bridge", "ASB Bridge"), ("phone", "Phone access"), ("group", "Machine group"), ("connector", "AI accounts")):
            self.assertEqual((opens[identity].get_label(), opens[identity].has_css_class("flat"), opens[identity].get_valign()),
                             ("Open", True, asb.Gtk.Align.CENTER))
            self.assert_accessible_label(opens[identity], "Open " + title)
        self.assertEqual(len([widget for widget in descendants(editor.feature_list) if isinstance(widget, asb.Gtk.Button)]), 4)
        # The state word comes before the switch or the button.
        for identity, control in (("panel", switches["panel"]), ("phone", opens["phone"])):
            order = list(descendants(editor.rows[identity][0]))
            self.assertLess(order.index(editor.rows[identity][1]), order.index(control))
        # Setting the switches from the list ran no command.
        self.assertEqual(commands(), [["list"]])
        self.assertEqual(editor.status_label.get_label(), "")

        # 3. A switch runs add or remove: all switches stay insensitive and the row says what happens, until the list is read again.
        switches["panel"].set_active(True)
        self.assertEqual(commands()[1:], [["add", "panel"]])
        self.assertEqual((editor.rows["panel"][0].get_subtitle(), switches["panel"].get_active()), ("Turning on…", True))
        self.assertTrue(all(not switch.get_sensitive() for switch in switches.values()))
        reply({"results": [{"id": "panel", "result": "done", "detail": "The extension is on. Log out and in to load it."}]})
        self.assertEqual(commands()[2:], [["list"]])
        self.assertEqual(editor.status_label.get_label(), "The extension is on. Log out and in to load it.")
        self.assertFalse(editor.status_label.has_css_class("warning"))
        self.assertTrue(all(not switch.get_sensitive() for switch in switches.values()))
        listing = features_reply()
        listing["features"][5].update(state="on", detail="The extension is on.")
        reply(listing)
        self.assertEqual(len(commands()), 3)
        self.assertEqual((editor.rows["panel"][0].get_subtitle(), editor.rows["panel"][1].get_label()), ("The extension is on.", "On"))
        self.assertEqual([(switch.get_active(), switch.get_sensitive()) for switch in switches.values()],
                         [(True, True), (False, False), (True, True), (True, True)])
        self.assertEqual(editor.status_label.get_label(), "The extension is on. Log out and in to load it.")

        switches["phone-answers"].set_active(False)
        self.assertEqual(commands()[-1], ["remove", "phone-answers"])
        self.assertEqual(editor.rows["phone-answers"][0].get_subtitle(), "Turning off…")
        reply({"results": [{"id": "phone-answers", "result": "failed", "detail": "Cannot write hooks.json."}]})
        self.assertEqual(commands()[-1], ["list"])
        reply(listing)
        self.assertEqual(editor.status_label.get_label(), "Cannot write hooks.json.")
        self.assertTrue(editor.status_label.has_css_class("warning"))
        self.assertTrue(switches["phone-answers"].get_active())
        before = rows()
        opens["connector"].emit("clicked")
        self.assertEqual(preferences.stack.get_visible_child_name(), "ai-accounts")
        show("features")
        reply(listing)
        opens["phone"].emit("clicked")
        self.assertEqual(preferences.stack.get_visible_child_name(), "phone")
        show("features")
        reply(None, "Cannot load features.")
        self.assertEqual(rows(), before)
        self.assertTrue(editor.status_label.has_css_class("warning"))
        editor.refresh()
        window.close(); self.drain(.1)
        self.assertTrue(editor.closed)
        reply(features_reply())
        self.assertEqual(rows(), before)
        self.assertEqual(GTK_WARNINGS, [])

    def test_native_context_menu_keyboard_and_disabled_open(self):
        application = self.application
        fixture = copy.deepcopy(FIXTURE)
        fixture["threads"][1].update(pinned=True, pinIndex=0)
        fixture["threads"].append({"id": "drawer", "provider": "claude-desktop-code", "providerLabel": "Claude Desktop Code",
                                   "title": "A result kept out of the way", "cwd": "/example/Notes", "projectName": "Notes",
                                   "state": "idle", "canOpen": True, "updatedAtMs": NOW - 240_000, "drawer": True,
                                   "manualUnread": True})
        with tempfile.TemporaryDirectory(prefix="asb-native-menu-test-") as temporary:
            window = asb.SwitchboardWindow(application, "http://127.0.0.1:1", fixture,
                                          theme_path=Path(temporary) / "theme.json", layout_path=False)
            self.addCleanup(window.close)
            window.present()
            self.drain()
            self.assertFalse(window.focus_widgets["unknown"].get_activatable())
            self.assertTrue(window.focus_widgets["unknown"].get_sensitive())
            self.assertNotIn("Unread in the original app.", window.focus_widgets["first"].asb_tooltip)
            self.assertNotIn("marks this session as read", window.focus_widgets["first"].asb_tooltip)
            context_clicks = [controller for controller in window.focus_widgets["unknown"].observe_controllers()
                              if isinstance(controller, asb.Gtk.GestureClick) and controller.get_button() == 3]
            self.assertEqual(len(context_clicks), 1)
            def actions(panel):
                return {slot: (button.asb_label.get_label(), button.get_sensitive()) for slot, button in panel.asb_actions.items()
                        if button.get_visible()}
            for key, modifier in ((asb.Gdk.KEY_Menu, 0), (asb.Gdk.KEY_F10, asb.Gdk.ModifierType.SHIFT_MASK)):
                self.assertTrue(window.row_key(None, key, 0, modifier, "unknown"))
                self.drain()
                panel = window.context_menu
                self.assertIsInstance(panel, asb.Gtk.Popover)
                self.assertNotIsInstance(panel, asb.Gtk.PopoverMenu)
                self.assertFalse(panel.get_has_arrow())
                self.assertTrue(panel.has_css_class("asb-row-panel"))
                self.assertTrue(panel.get_mapped())
                self.assert_accessible_label(panel, "A session without a desktop link")
                self.assertEqual(panel.asb_title.get_label(), "A session without a desktop link")
                self.assertEqual(panel.asb_title.get_tooltip_text(), "/example/Tools")
                self.assertEqual(panel.asb_open.asb_label.get_label(), "Opens only in Codex")
                # The Open row has the provider mark of the card, and the panel has no note.
                self.assertEqual(icon_name(panel.asb_open.asb_icon), "asb-openai-symbolic")
                self.assertFalse(panel.asb_open.get_sensitive())
                self.assertEqual(actions(panel), {"read": ("Mark unread", True), "mute": ("Mute", True), "pin": ("Pin", True)})
                self.assertFalse(hasattr(panel, "asb_note"))
                self.assertTrue(panel.asb_open.asb_caption.get_visible())
                self.assertEqual(panel.asb_open.asb_caption.get_label(), "ASB cannot open this session.")
                self.assert_accessible_label(panel.asb_open, "ASB cannot open this session.",
                                             asb.Gtk.AccessibleProperty.DESCRIPTION)
                self.assertFalse(window.row_key(None, asb.Gdk.KEY_Down, 0, 0, "unknown"))
                panel.popdown()
                self.drain()
                self.assertIsNone(window.context_menu)
            # The panel is about 280px wide with the 8px padding, also for a long title and folder.
            row = window.focus_widgets["second"]
            row.asb_thread.update(title="A long title " * 12, cwd="/example/" + "folder/" * 20)
            window.show_context(row, 10, 10)
            self.drain()
            panel = window.context_menu
            self.assertTrue(panel.get_mapped())
            self.assertTrue(260 <= panel.get_child().get_width() <= 268, panel.get_child().get_width())
            self.assertEqual(panel.asb_title.get_layout().get_line_count(), 1)
            self.assertTrue(panel.asb_title.get_layout().is_ellipsized())
            panel.popdown()
            row.asb_thread.update(title=fixture["threads"][1]["title"], cwd="/example/ASB")
            window.show_context(row, 10, 10)
            self.drain()
            panel = window.context_menu
            # The centered panel points inside the window, also for a click near the window edge.
            ok, rectangle = panel.get_pointing_to()
            ok, point = row.compute_point(window, asb.Graphene.Point().init(rectangle.x, rectangle.y))
            half = 139  # the 278px panel with its ring
            self.assertTrue(half <= point.x <= window.get_width() - half, (point.x, half, window.get_width()))
            # One flat row of about 30px per control; a copy row is taller for its caption.
            for button in (panel.asb_open, *panel.asb_actions.values()):
                if button.get_visible():
                    self.assertTrue(button.has_css_class("flat") and button.has_css_class("asb-panel-action"))
                    self.assertTrue(30 <= button.get_height() <= 32, button.get_height())
            for button in panel.asb_copies.values():
                self.assertTrue(button.has_css_class("flat") and button.has_css_class("asb-panel-captioned"))
                # get_height() leaves out the padding: 5px at the top and the bottom.
                found, box = button.compute_bounds(panel)
                self.assertEqual(box.size.height, button.get_height() + 10)
                self.assertGreater(box.size.height, 32)
            # A failed action shows its error in the panel, which covers the card tooltip.
            self.assertFalse(panel.asb_error.get_visible())
            window.open_errors["second"] = "The server did not answer."
            window.sync_row_panel()
            self.assertTrue(panel.asb_error.get_visible())
            self.assertEqual(panel.asb_error.get_label(), "The server did not answer.")
            window.open_errors.pop("second")
            window.sync_row_panel()
            self.assertFalse(panel.asb_error.get_visible())
            self.assertEqual(actions(panel), {"read": ("Mark read", True), "drawer": ("Put in drawer", True), "mute": ("Mute", True),
                                              "pin": ("Unpin", True)})
            # ASB glyphs are file icons, so GTK recolors them like the theme icons.
            icons = [button.asb_icon.get_icon_name() or button.asb_icon.get_gicon().get_file().get_basename()
                     for button in panel.asb_actions.values() if button.get_visible()]
            self.assertEqual(icons, ["object-select-symbolic", "asb-muted-symbolic.svg", "asb-unpin-symbolic.svg", "asb-drawer-symbolic.svg"])
            self.assertTrue(all(button.asb_icon.get_gicon().get_file().query_exists(None) for button in panel.asb_actions.values()
                                if button.get_visible() and not button.asb_icon.get_icon_name()))
            for button in panel.asb_actions.values():
                if button.get_visible():
                    # The Mute row names the chosen time.
                    self.assert_accessible_label(button, "Mute for 30 minutes" if button is panel.asb_actions["mute"] else
                                                 "Put in drawer until you take it out" if button is panel.asb_actions["drawer"] else button.asb_label.get_label())
            self.assert_accessible_label(panel.asb_open, "Open in Codex")
            self.assert_accessible_label(panel.asb_copies["name"], "Copy name")
            self.assert_accessible_label(panel.asb_copies["absolute"], "Copy absolute reference")
            self.assertTrue(panel.asb_open.get_sensitive())
            # Earlier and Later at the ends of the pins send nothing.
            with patch.object(window, "session_action") as action:
                panel.asb_actions["pin-up"].emit("clicked")
                panel.asb_actions["pin-down"].emit("clicked")
                action.assert_not_called()
                panel.asb_actions["drawer"].emit("clicked")
                action.assert_called_once_with("second", "drawer-in", {})
                action.reset_mock()
                panel.asb_actions["read"].emit("clicked")
                action.assert_called_once_with("second", "mark-read")
            self.assertIs(window.context_menu, panel)
            # While an action runs, every control stays sensitive and keeps the focus and its label, but is busy and does nothing.
            read, signature = panel.asb_actions["read"], panel.asb_signature
            read.grab_focus()
            window.session_actions.add("second")
            row.asb_thread.update(unread=False, pending=False, pendingSource="")
            window.sync_row_panel()
            controls = (panel.asb_open, *panel.asb_copies.values(),
                        *(button for button in panel.asb_actions.values() if button.get_visible()))
            for control in controls:
                self.assertTrue(control.get_sensitive())
                self.assertTrue(control.has_css_class("asb-action-pending"))
                self.assert_accessible_busy(control, True)
                self.assert_accessible_disabled(control, True)
            self.assertEqual(actions(panel)["read"], ("Mark read", True))
            self.assertIn("drawer", actions(panel))
            self.assertIs(window.get_focus(), read)
            with patch.object(window, "session_action") as action, patch.object(window, "open_row") as open_row:
                for control in controls:
                    control.emit("clicked")
                action.assert_not_called()
                open_row.assert_not_called()
            self.assertIs(window.context_menu, panel)
            self.assertIsNone(panel.asb_copied)
            window.session_actions.discard("second")
            window.sync_row_panel()
            self.drain()
            self.assertIs(panel.asb_actions["read"], read)
            self.assertEqual((read.asb_label.get_label(), read.asb_icon.get_icon_name()), ("Mark unread", "mail-unread-symbolic"))
            self.assert_accessible_label(read, "Mark unread")
            self.assertEqual(actions(panel)["drawer"], ("Put in drawer", True))
            self.assertTrue(panel.asb_actions["drawer"].has_css_class("asb-action-pending"))
            self.assert_accessible_disabled(panel.asb_actions["drawer"], True)
            self.assertIs(window.get_focus(), read)
            self.assertNotEqual(panel.asb_signature, signature)
            self.assertFalse(any(control.has_css_class("asb-action-pending") for control in controls if control is not panel.asb_actions["drawer"]))
            self.assert_accessible_busy(read, False)
            self.assert_accessible_disabled(read, False)
            self.assert_accessible_busy(panel.asb_copies["absolute"], False)
            self.assert_accessible_disabled(panel.asb_copies["absolute"], panel.asb_copy_values["absolute"][0] is None)
            row.asb_thread.update(unread=True, pending=True, pendingSource="observed-completion")
            window.sync_row_panel()
            self.drain()  # Tab order follows the allocation of the shown drawer row.
            # Down and Up move through the controls in Tab order and wrap at the ends.
            keys = [controller for controller in panel.observe_controllers() if isinstance(controller, asb.Gtk.EventControllerKey)]
            capture = next(controller for controller in keys if controller.get_propagation_phase() == asb.Gtk.PropagationPhase.CAPTURE)
            panel.asb_open.grab_focus()
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Down, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_messages)
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Down, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_actions["read"])
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Up, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_messages)
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Up, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_open)
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Up, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_copies["name"])
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Up, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_copies["absolute"])
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Up, 0, 0))
            # The only visible pin has no move rows; the drawer follows Unpin.
            self.assertIs(window.get_focus(), panel.asb_actions["drawer"])
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Down, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_copies["absolute"])
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Down, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_copies["name"])
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Down, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_open)
            panel.asb_copies["name"].grab_focus()
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_Tab, 0, 0))
            self.assertIs(window.get_focus(), panel.asb_open)
            self.assertTrue(capture.emit("key-pressed", asb.Gdk.KEY_ISO_Left_Tab, 0, asb.Gdk.ModifierType.SHIFT_MASK))
            self.assertIs(window.get_focus(), panel.asb_copies["name"])
            # Escape (the native popover key handler) closes the panel and gives the focus back to the card.
            panel.asb_actions["pin"].grab_focus()
            self.assertTrue(window.get_focus().is_ancestor(panel))
            native = next(controller for controller in keys if controller.get_propagation_phase() == asb.Gtk.PropagationPhase.BUBBLE)
            finalized = []
            panel.weak_ref(lambda: finalized.append(True))
            self.assertTrue(native.emit("key-pressed", asb.Gdk.KEY_Escape, 9, 0))
            self.drain()
            self.assertIsNone(window.context_menu)
            self.assertIs(window.get_focus(), window.focus_widgets["second"])
            # A closed panel is freed: its handlers hold no reference to it.
            del panel, keys, capture, native, read
            gc.collect()
            self.drain()
            self.assertEqual(finalized, [True])
            window.show_context(window.focus_widgets["first"])
            self.drain()
            panel = window.context_menu
            self.assertTrue(260 <= panel.get_child().get_width() <= 268, panel.get_child().get_width())
            self.assertEqual(actions(panel), {"read": ("Mark unread", True), "mute": ("Mute", True), "pin": ("Pin", True),
                                              "discard": ("Mark read when done", True)})
            self.assertEqual(icon_name(panel.asb_actions["discard"].asb_icon), "asb-discard-symbolic")
            # A clock tick that changes no shown data changes no widget.
            shown = panel.asb_signature
            later = time.time() + 2 * 86_400
            with patch.object(asb.time, "time", return_value=later):
                window.update_clock()
            self.assertIs(panel.asb_signature, shown)
            window.show_context(window.focus_widgets["drawer"])
            self.drain()
            self.assertFalse(panel.get_visible())
            panel = window.context_menu
            self.assertEqual(panel.asb_open.asb_label.get_label(), "Open in Claude Desktop Code")
            self.assertEqual(actions(panel), {"read": ("Mark read", True), "drawer": ("Take out of drawer", True), "mute": ("Mute", True),
                                              "pin": ("Pin", True)})
            self.assertFalse(panel.asb_open.asb_caption.get_visible())
            self.assertEqual(icon_name(panel.asb_open.asb_icon), "asb-claude-symbolic")
            window.show_context(window.focus_widgets["claude:local_mock"])
            self.drain()
            panel = window.context_menu
            # An unread required action offers Read, and its Open row has the caption. A Waiting row can go in the drawer.
            self.assertEqual(actions(panel), {"read": ("Mark read", True), "mute": ("Mute", True), "pin": ("Pin", True),
                                              "drawer": ("Put in drawer", True)})
            self.assertTrue(panel.asb_open.asb_caption.get_visible())
            self.assertEqual(panel.asb_open.asb_caption.get_label(), "Waits for your permission.")
            self.assertTrue(panel.asb_open.has_css_class("asb-panel-captioned"))
            self.assert_accessible_label(panel.asb_open, "Waits for your permission.", asb.Gtk.AccessibleProperty.DESCRIPTION)
            # Open and Show messages come first, then their separator and the action rows.
            self.assertIs(panel.asb_messages.get_next_sibling().get_next_sibling(), panel.asb_actions["read"])
            self.assertIs(panel.asb_messages.get_prev_sibling(), panel.asb_open)
            # Open runs the card open path and closes the panel.
            with patch.object(window, "open_row") as open_row:
                panel.asb_open.emit("clicked")
                open_row.assert_called_once_with(None, window.focus_widgets["claude:local_mock"])
            self.drain()
            self.assertIsNone(window.context_menu)
            # A repack keeps the panel open on its row while the row stays on the board.
            window.show_context(window.focus_widgets["second"])
            self.drain()
            panel = window.context_menu
            window.search.set_text("keyboard focus")
            window.render()
            self.drain()
            self.assertEqual(window.row_order, ["second"])
            self.assertIs(window.context_menu, panel)
            self.assertTrue(panel.get_mapped())
            # A row that leaves the board closes its panel.
            window.search.set_text("no session has this title")
            window.render()
            self.drain()
            self.assertIsNone(window.context_menu)
            window.search.set_text("")
            window.render()
            with patch.object(window, "session_action") as action:
                window.activate_action("win.mark-unread", asb.GLib.Variant("s", "unknown"))
                action.assert_called_once_with("unknown", "mark-unread")
            window.close()
            self.drain(.03)

    def test_a_card_that_leaves_the_board_drops_its_row_panel_first(self):
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb, "request_async", lambda *_args, **_kwargs: None)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        for closing in (False, True):
            with self.subTest(closing=closing):
                GTK_WARNINGS.clear()
                window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                              theme_path=False, layout_path=False)
                self.addCleanup(window.close)
                window.present(); self.drain()
                window.show_context(window.focus_widgets["second"]); self.drain()
                panel = window.context_menu
                dashboard = copy.deepcopy(FIXTURE)
                dashboard["threads"] = [row for row in dashboard["threads"] if row["id"] != "second"]
                if closing:
                    panel.popdown()
                window.apply_dashboard(dashboard, None)
                self.drain()
                self.assertEqual(GTK_WARNINGS, [])
                self.assertNotIn("second", window.row_cache)
                self.assertIsNone(window.context_menu)
                self.assertIsNone(panel.get_parent())
                focus = window.get_focus()
                self.assertTrue(focus is None or focus.get_root() is window)
                window.close(); self.drain()

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_row_panel_no_grab_escape_focus_inactive_unmap_and_close(self):
        window = self.snapshot_window()
        window.set_default_size(1000, 700)
        window.present(); self.drain(.4)
        card = window.focus_widgets[window.row_order[0]]
        def opened():
            window.show_context(card)
            return window.context_menu
        self.check_popover_lifetime(window, opened, card, window.menu_button)

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_row_panel_outside_held_click_opens_another_card_once(self):
        window = self.snapshot_window()
        window.set_default_size(1000, 700)
        window.present(); self.drain(.4)
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        window.show_context(window.focus_widgets[window.row_order[0]]); self.drain(.3)
        popup = window.context_menu
        card = window.focus_widgets[window.row_order[window.capacity * 2]]
        with patch.object(asb, "request_async") as request:
            self.held_popover_click(window, card)
            self.assertFalse(popup.get_visible())
            request.assert_called_once()
            self.assertTrue(request.call_args.args[1].endswith("/open"))
        self.assertIs(window.get_focus(), card)

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real pointer movement needs xdotool and a nested test display (DISPLAY=:9 or :10).")
    def test_a_held_right_click_opens_a_row_panel_that_takes_the_next_click(self):
        # A hand holds the button for a moment. A panel that opened under the held button lost the next click to GDK.
        from gi.repository import GdkX11

        requests = []
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb, "request_async", lambda *args, **_kwargs: requests.append(args))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)

        def xdo(*args):
            return subprocess.run(["xdotool", *map(str, args)], check=True, capture_output=True, text=True).stdout

        x, y = (line.split("=")[1] for line in xdo("getmouselocation", "--shell").splitlines()[:2])
        self.addCleanup(xdo, "mousemove", x, y)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", copy.deepcopy(FIXTURE),
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        # A short window moves the panel up, so the panel opens with the pointer well inside it.
        window.set_default_size(900, 300)
        window.present(); self.drain(.3)

        def move_to(widget, root, x=None):
            found, bounds = widget.compute_bounds(root)
            self.assertTrue(found)
            left, top = root.get_surface_transform()
            xdo("mousemove", "--window", GdkX11.X11Surface.get_xid(root.get_surface()),
                int(bounds.origin.x + (bounds.size.width / 2 if x is None else x) + left),
                int(bounds.origin.y + bounds.size.height / 2 + top))
            self.drain()

        identity, card = max(((identity, widget) for identity, widget in window.focus_widgets.items()
                              if identity != asb.MORE_ID and widget.get_mapped()),
                             key=lambda item: item[1].compute_bounds(window)[1].origin.y)
        move_to(card, window)
        xdo("mousedown", 3); self.drain(.25)
        xdo("mouseup", 3); self.drain(.3)
        panel = window.context_menu
        self.assertTrue(panel is not None and panel.get_mapped())
        move_to(panel.asb_actions["mute"], panel, 40)
        xdo("click", 1); self.drain(.3)
        self.assertEqual([request[1] for request in requests if request[1].startswith("/api/threads/")],
                         ["/api/threads/" + asb.quote(identity, safe="") + "/mute"])
        self.assertIsNone(window.context_menu)

    def test_actual_menu_activation_multistate_and_pin_drag(self):
        dashboard = mock_dashboard()
        received = []
        order = []
        def apply_pins():
            dashboard["pinnedOrder"] = list(order)
            for row in dashboard["threads"]:
                row["pinned"] = row["id"] in order
                row["pinIndex"] = order.index(row["id"]) if row["id"] in order else -1
        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass
            def do_GET(self):
                self.send_response(200); self.end_headers(); self.wfile.write(json.dumps(dashboard).encode())
            def do_POST(self):
                body = json.loads(self.rfile.read(int(self.headers.get("Content-Length", 0))))
                if self.path == "/api/palette":  # The window shares its palette at start; this test checks row actions.
                    self.send_response(200); self.end_headers(); self.wfile.write(b'{"changed": true}')
                    return
                received.append((self.path, body, self.headers.get("Origin")))
                if self.path == "/api/settings/unread":
                    dashboard["persistentUnread"] = body["persistentUnread"]
                    if body["persistentUnread"]:
                        row = dashboard["threads"][15]
                        row.update(retainedUnread=True, retainedUnreadSource="native-unread", unread=False, pending=False,
                                   pendingSource="", nativeUnread=False, nativeAttention=False, readStatus="read")
                    result = {"changed": True, "persistentUnread": body["persistentUnread"], "dashboard": dashboard}
                    self.send_response(200); self.end_headers(); self.wfile.write(json.dumps(result).encode())
                    return
                identity, action = self.path.split("/")[-2:]
                row = next(row for row in dashboard["threads"] if row["id"] == identity)
                if action == "mark-unread":
                    working = row["state"] == "working"
                    row.update(manualUnread=True, unread=not working,
                               pending=not working or bool(row.get("questionAttention") or row.get("actionAttention")),
                               pendingSource="user-action" if row.get("actionAttention") else "user-question" if row.get("questionAttention")
                               else "" if working else "manual-unread")
                    result = {"marked": True, "thread": row}
                elif action == "mark-read":
                    row.update(manualUnread=False, retainedUnread=False, retainedUnreadSource="", nativeAttention=False,
                               completionAttention=False, failedAttention=False, questionAttention=False, actionAttention=False,
                               unread=False, pending=False, pendingSource="")
                    result = {"changed": True, "threadId": identity, "thread": row}
                else:
                    if action == "pin":
                        order.append(identity)
                    elif action == "unpin":
                        order.remove(identity)
                    elif body.get("direction"):
                        index = order.index(identity)
                        other = index + (-1 if body["direction"] == "up" else 1)
                        if 0 <= other < len(order): order[index], order[other] = order[other], order[index]
                    else:
                        order.remove(identity)
                        order.insert(order.index(body["targetId"]) + (body["placement"] == "after"), identity)
                    apply_pins()
                    result = {"changed": True, "pinnedOrder": list(order)}
                self.send_response(200); self.end_headers(); self.wfile.write(json.dumps(result).encode())
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f"http://127.0.0.1:{server.server_port}"
        window = asb.SwitchboardWindow(self.application, base, copy.deepcopy(dashboard), theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.3)
        # The action, its slot, and the slot label before and after the action.
        controls = {"Unread": ("read", "Mark unread", "Mark read"), "Read": ("read", "Mark read", "Mark unread"),
                    "Pin": ("pin", "Pin", "Unpin"), "Unpin": ("pin", "Unpin", "Pin"),
                    "Move pin earlier": ("pin-up", "Move pin earlier", "Move pin earlier")}
        def activate(identity, text):
            window.show_context(window.focus_widgets[identity])
            self.drain()
            popup = window.context_menu
            slot, before, after = controls[text]
            button = popup.asb_actions[slot]
            self.assertEqual(button.asb_label.get_label(), before)
            button.grab_focus()
            button.emit("clicked")
            # The real request runs: every control stays sensitive, keeps its label, and is busy.
            self.assertTrue(all(control.get_sensitive() and control.has_css_class("asb-action-pending") for control in (button, popup.asb_open, popup.asb_copies["absolute"])))
            self.assertEqual(button.asb_label.get_label(), before)
            self.drain(.35)
            # The panel stays open on its row, with the new row data, and the same slot keeps the focus.
            self.assertIs(window.context_menu, popup)
            self.assertTrue(popup.get_mapped())
            self.assertIs(popup.get_parent(), window.focus_widgets[identity])
            self.assertIs(popup.asb_actions[slot], button)
            self.assertEqual(button.asb_label.get_label(), after)
            self.assert_accessible_label(button, after)
            self.assertTrue(button.get_sensitive())
            self.assertFalse(button.has_css_class("asb-action-pending"))
            self.assertIs(window.get_focus(), button)
            popup.popdown()
            self.drain()
            self.assertIsNone(window.context_menu)
        activate("sample-30", "Unread")
        self.assertEqual(received[0], ("/api/threads/sample-30/mark-unread", {}, base))
        self.assertTrue(window.focus_widgets["sample-30"].asb_thread["manualUnread"])
        dot = window.focus_widgets["sample-30"].asb_dot
        self.assertTrue(dot.has_css_class("asb-dot"))
        self.assertEqual(dot.get_width(), 7)
        activate("sample-30", "Read")
        self.assertEqual(received[1], ("/api/threads/sample-30/mark-read", {}, base))
        self.assertFalse(window.focus_widgets["sample-30"].asb_thread["manualUnread"])
        self.assertEqual(window.focus_widgets["sample-30"].asb_thread["state"], "idle")
        self.assertFalse(window.persistent_unread.get_active())
        callbacks = []
        with patch.object(asb, "request_async", side_effect=lambda *args: callbacks.append(args)):
            current_dashboard, window.dashboard = window.dashboard, None
            window.persistent_unread.set_active(True)
            self.assertFalse(window.persistent_unread.get_sensitive())
            window.sync_unread_setting(False)
            self.assertTrue(window.persistent_unread.get_active())
            self.assertEqual(len(callbacks), 1)
            self.assertEqual(callbacks[0][1], "/api/settings/unread")
            callbacks[0][2](None, "Cannot change the unread setting.")
            self.assertTrue(window.persistent_unread.get_active())
            self.assertTrue(window.persistent_unread.get_sensitive())
            self.assertEqual(window.unread_setting_error.get_text(), "Cannot change the unread setting.")
            window.dashboard = current_dashboard
            window.sync_unread_setting(current_dashboard["persistentUnread"])
        window.persistent_unread.set_active(True); self.drain(.4)
        self.assertEqual(received[-1], ("/api/settings/unread", {"persistentUnread": True}, base))
        self.assertTrue(window.persistent_unread.get_sensitive())
        self.assertEqual(window.unread_setting_error.get_text(), "")
        requests = len(received)
        window.apply_dashboard(copy.deepcopy(dashboard), None); self.drain()
        self.assertEqual(len(received), requests)
        for view in (0, 1):
            window.view_filter.set_selected(view); self.drain()
            row = window.focus_widgets["sample-15"]
            self.assertEqual(row.asb_thread["state"], "working")
            self.assertFalse(row.asb_thread["nativeUnread"])
            self.assertTrue(row.asb_thread["retainedUnread"])
            self.assertFalse(row.asb_thread["unread"])
            self.assertFalse(row.asb_thread["pending"])
            self.assertEqual(asb.attention_indicator(row.asb_thread), "")
            self.assertNotIn(("Read", "mark-read"), asb.row_menu_actions(row.asb_thread))
            self.assertNotIn("Unread kept in ASB.", row.asb_tooltip)
            self.assert_accessible_label(row, row.asb_accessible_label)
            self.assertNotIn("Unread retained in ASB", row.asb_accessible_label)
        dashboard["threads"][15].update(state="idle", unread=True, pending=True, pendingSource="native-unread")
        window.apply_dashboard(copy.deepcopy(dashboard), None); self.drain()
        for view in (0, 1):
            window.view_filter.set_selected(view); self.drain()
            row = window.focus_widgets["sample-15"]
            self.assertTrue(row.asb_thread["retainedUnread"])
            self.assertTrue(row.asb_thread["unread"])
            self.assertTrue(row.asb_thread["pending"])
            self.assertIn("Unread kept in ASB.", row.asb_tooltip)
            self.assertIn("Unread retained in ASB", row.asb_accessible_label)
            dot = next(widget for widget in descendants(row) if widget.has_css_class("asb-dot"))
            self.assertEqual((dot.get_width(), dot.get_height()), (7, 7))
        window.view_filter.set_selected(0); self.drain()
        activate("sample-15", "Read")
        self.assertFalse(window.focus_widgets["sample-15"].asb_thread["retainedUnread"])
        self.assertEqual(window.focus_widgets["sample-15"].asb_thread["state"], "idle")
        window.persistent_unread.set_active(False); self.drain(.4)
        self.assertEqual(received[-1], ("/api/settings/unread", {"persistentUnread": False}, base))
        self.assertEqual(sum(route == "/api/settings/unread" for route, *_args in received), 2)
        window.states = {"working", "idle"}
        self.assertEqual(window.states, {"working", "idle"})
        output = os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS")
        if output:
            window.open_preferences()
            window.preferences_window.stack.set_visible_child_name("sessions")
            self.drain(.2)
            self.capture(window.preferences_window, Path(output) / "native-multi-state.png")
            window.preferences_window.close()
        window.states = set()
        for identity in ("sample-30", "sample-31", "sample-32"):
            activate(identity, "Pin")
        self.assertEqual(window.row_order[:3], ["sample-30", "sample-31", "sample-32"])
        window.search.set_text("Local sync")
        window.render()
        window.search.set_text("")
        window.render()
        self.assertIsNotNone(window.pin_drag_prepare(None, 0, 0, "sample-30"))
        self.assertFalse(window.pin_drop(None, "unrelated", 0, 0, "sample-32"))
        self.assertFalse(window.pin_drop(None, "asb-pin:unknown", 0, 0, "sample-32"))
        self.assertFalse(window.pin_drop(None, "asb-pin:sample-30", 0, 0, "sample-40"))
        self.assertTrue(window.pin_drop(None, "asb-pin:sample-30", 0, 100, "sample-32"))
        self.drain(.35)
        self.assertEqual(order, ["sample-31", "sample-32", "sample-30"])
        self.assertEqual(window.row_order[:3], order)
        activate("sample-30", "Move pin earlier")
        self.assertEqual(order, ["sample-31", "sample-30", "sample-32"])
        activate("sample-30", "Unpin")
        self.assertEqual(order, ["sample-31", "sample-32"])
        self.assertEqual(len(window.row_columns), 106)
        if output:
            window.search.grab_focus()
            self.drain(.2)
            window.scroll.get_hadjustment().set_value(0)
            self.drain(.2)
            self.capture(window, Path(output) / "native-asb-pins.png")
        window.close(); self.drain(.03)

    def test_row_panel_copy_name_and_has_the_raised_surface(self):
        patcher = patch.object(asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None)
        patcher.start()
        self.addCleanup(patcher.stop)
        dashboard = mock_dashboard()
        row = dashboard["threads"][1]
        row.update(id="claude-proxy-1:local_" + "a" * 36, externalId="local_" + "a" * 36, sourceId="claude-proxy-1",
                   sourceLabel="Claude Proxy", sourceName="claude-proxy")
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard, theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        clipboard = SimpleNamespace(texts=[])
        clipboard.set = clipboard.texts.append
        window.get_clipboard = lambda: clipboard  # No write to a real clipboard.
        window.set_default_size(680, 600)
        window.present(); self.drain(.5); window.check_geometry(); self.drain()
        window.show_context(window.focus_widgets[row["id"]]); self.drain(.3)
        panel = window.context_menu
        name = row["title"]
        button, full = panel.asb_copies["name"], panel.asb_copies["absolute"]
        self.assertIs(full.get_next_sibling(), button)
        self.assertIs(button.get_next_sibling(), panel.asb_error)
        self.assertIsInstance(full.get_prev_sibling(), asb.Gtk.Separator)
        self.assertEqual((button.asb_label.get_label(), button.asb_icon.get_icon_name(), button.asb_tip),
                         ("Copy name", "edit-copy-symbolic", name))
        self.assertTrue(button.has_css_class("flat"))
        self.assert_accessible_label(button, "Copy name")
        self.assert_accessible_label(button, name, asb.Gtk.AccessibleProperty.DESCRIPTION)
        self.assertEqual((button.asb_caption.get_label(), button.asb_caption.get_lines()), ("Name: the session title", 1))
        self.assertEqual(panel.asb_title.get_tooltip_text().split("\n")[1], row["externalId"])
        # This mock is an old engine: row 1 says why, has no action, and stays sensitive and focusable.
        older = "The ASB engine is older. Quit ASB and start it again."
        self.assertEqual((full.asb_label.get_label(), full.asb_caption.get_label(), full.asb_caption.get_lines(), full.get_sensitive(),
                          full.get_focusable()), ("Copy absolute reference", older, 2, True, True))
        self.assert_accessible_label(full, "Copy absolute reference")
        self.assert_accessible_label(full, older, asb.Gtk.AccessibleProperty.DESCRIPTION)
        self.assert_accessible_disabled(full, True)
        self.assert_accessible_disabled(button, False)
        full.emit("clicked"); self.drain(.1)
        self.assertEqual(clipboard.texts, [])
        self.assertEqual(window.copy_feedback_ms, 1600)
        window.copy_feedback_ms = 300
        # The button copies the exact name, and the panel stays open.
        button.emit("clicked"); self.drain(.1)
        button.emit("clicked"); self.drain(.1)
        self.assertEqual(clipboard.texts, [name, name])
        self.assertIs(window.context_menu, panel)
        self.assertTrue(panel.get_visible())
        # The caption shows the copied text, so the tooltip keeps the name.
        self.assertEqual((button.asb_icon.get_icon_name(), button.asb_tip), ("object-select-symbolic", name))
        self.assertEqual(button.asb_label.get_label(), "Copy name")
        self.assert_accessible_label(button, "Name copied", asb.Gtk.AccessibleProperty.DESCRIPTION)
        self.drain_until(lambda: panel.asb_copy_timer is None)
        self.assertEqual((button.asb_icon.get_icon_name(), button.asb_tip), ("edit-copy-symbolic", name))
        self.assert_accessible_label(button, name, asb.Gtk.AccessibleProperty.DESCRIPTION)
        # Up and Down reach both copy rows, also the unavailable one, and wrap at the end.
        last = [control for control in panel.asb_actions.values() if control.get_visible()][-1]
        last.grab_focus()
        keys = next(controller for controller in panel.observe_controllers()
                    if isinstance(controller, asb.Gtk.EventControllerKey) and controller.get_propagation_phase() == asb.Gtk.PropagationPhase.CAPTURE)
        for target in (full, button, panel.asb_open):
            self.assertTrue(keys.emit("key-pressed", asb.Gdk.KEY_Down, 0, 0))
            self.assertIs(window.get_focus(), target)
        # A refresh with a new title and ID updates the tooltips and ends the feedback of the old copy.
        button.emit("clicked")
        row["title"] = "New title"
        row["externalId"] = "local_" + "b" * 36
        window.render(); window.sync_row_panel(); self.drain(.1)
        self.assertEqual(button.asb_tip, "New title")
        self.assertEqual(panel.asb_title.get_tooltip_text().split("\n")[1], "local_" + "b" * 36)
        self.assertEqual(button.asb_icon.get_icon_name(), "edit-copy-symbolic")
        # A failed copy keeps the copy icon and shows its error below the list, also after an action error clears.
        def refuse(_text):
            raise TypeError("no clipboard")
        clipboard.set = refuse
        button.emit("clicked"); self.drain(.1)
        copy_error = "Cannot copy the name: no clipboard"
        self.assertEqual((panel.asb_error.get_label(), panel.asb_error.get_visible()), (copy_error, True))
        self.assertEqual(button.asb_icon.get_icon_name(), "edit-copy-symbolic")
        window.open_errors[row["id"]] = "The server did not answer."
        window.sync_row_panel()
        self.assertEqual(panel.asb_error.get_label(), "The server did not answer.")
        window.open_errors.pop(row["id"])
        window.sync_row_panel()
        self.assertEqual((panel.asb_error.get_label(), panel.asb_error.get_visible()), (copy_error, True))
        clipboard.set = clipboard.texts.append
        button.emit("clicked"); self.drain(.1)
        self.assertFalse(panel.asb_error.get_visible())
        window.open_errors[row["id"]] = "The server did not answer."
        window.sync_row_panel(); self.drain(.1)
        def render_panel():
            snapshot = asb.Gtk.Snapshot()
            asb.Gtk.WidgetPaintable.new(panel).snapshot(snapshot, panel.get_width(), panel.get_height())
            renderer = asb.Gsk.CairoRenderer()
            renderer.realize(None)
            viewport = asb.Graphene.Rect().init(0, 0, panel.get_width(), panel.get_height())
            downloader = asb.Gdk.TextureDownloader.new(renderer.render_texture(snapshot.to_node(), viewport))
            downloader.set_format(asb.Gdk.MemoryFormat.R8G8B8A8)
            data, stride = downloader.download_bytes()
            renderer.unrealize()
            data = data.get_data()
            return lambda x, y: "#" + "".join(f"{value:02x}" for value in data[int(y) * stride + int(x) * 4:int(y) * stride + int(x) * 4 + 3])
        def near(first, second, delta=1):
            return all(abs(int(first[i:i + 2], 16) - int(second[i:i + 2], 16)) <= delta for i in (1, 3, 5))
        def bounds_of(widget):
            found, bounds = widget.compute_bounds(panel)
            return bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height
        def text_on(label, background, dimmed=1):
            color = label.get_color()
            # Libadwaita colors can have channels past 1; the screen shows them clamped.
            ink = "#" + "".join(f"{max(0, min(255, round(channel * 255))):02x}" for channel in (color.red, color.green, color.blue))
            return asb.contrast(asb.mix_color(background, ink, color.alpha * dimmed), background)
        for custom in (None, {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}):
            with self.subTest(custom=bool(custom)):
                window.set_palette(custom); self.drain(.2)
                # The panel is raised: the GNOME popover surface, or 10% text in the custom background, with a 1px edge.
                surface, ink = window.popover_colors() if not custom else (asb.mix_color(custom["background"], custom["text"], .10), custom["text"])
                edge = asb.mix_color(surface, ink, .15) if not custom else asb.edge_color(custom["background"], custom["text"], .36, (custom["background"],))
                board = surface
                window.set_focus(panel.asb_open); self.drain(.3)
                pixel = render_panel()
                found, bounds = panel.get_child().compute_bounds(panel)
                painted = pixel(bounds.origin.x - 4, bounds.origin.y + 20)  # Inside the 8px padding.
                self.assertTrue(near(painted, surface), (painted, surface))
                self.assertTrue(near(pixel(bounds.origin.x - 8.5, bounds.origin.y + 20), edge, 2), (pixel(bounds.origin.x - 8.5, bounds.origin.y + 20), edge))
                # The action rows are flat on the surface; native hover and press tint them, and a focused row has its focus ring.
                x, copy_y, _width, copy_height = bounds_of(button)
                self.assertTrue(near(pixel(x + 2, copy_y + copy_height / 2), board, 2), pixel(x + 2, copy_y + copy_height / 2))
                for state in (asb.Gtk.StateFlags.PRELIGHT, asb.Gtk.StateFlags.ACTIVE):
                    button.set_state_flags(state, False); self.drain(.3)
                    self.assertFalse(near(render_panel()(x + 4, copy_y + copy_height / 2), board, 2), state)
                    button.unset_state_flags(state); self.drain(.3)
                pinned = panel.asb_actions["pin"]
                pin_x, pinned_y, _pw, pinned_height = bounds_of(pinned)
                window.set_focus_visible(True)
                pinned.grab_focus(); self.drain(.3)
                self.assertTrue(pinned.has_focus())
                self.assertFalse(near(render_panel()(pin_x + 1, pinned_y + pinned_height / 2), board, 2))  # The ring is on the row edge.
                # The captions use 72% of the text color; custom colors use the muted role.
                for label in (panel.asb_title, panel.asb_open.asb_label, pinned.asb_label, button.asb_label, panel.asb_open.asb_caption, panel.asb_error,
                              button.asb_caption, full.asb_caption):
                    self.assertGreaterEqual(text_on(label, board), 4.5, label.get_css_classes())

    def test_card_copy_kind_switch_tag_wheel_keys_click_and_feedback(self):
        patcher = patch.object(asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None)
        patcher.start()
        self.addCleanup(patcher.stop)
        app_id = "123e4567-e89b-12d3-a456-426614174000"
        absolute = "asb:1/0123456789abcdef/codex/" + "f" * 32 + "/codex:" + app_id
        def row(identity, order, **extra):
            return {"id": identity, "provider": "codex", "providerLabel": "Codex", "title": "Summarize the open issues " + identity,
                    "cwd": "/example/field-notes", "projectName": "field-notes", "state": "idle", "canOpen": True,
                    "externalId": app_id, "reference": absolute,
                    "updatedAtMs": NOW - order * 1000, **extra}
        dashboard = {"generatedAtMs": NOW, "providers": [], "threads": [
            row("local", 1), row("local-2", 2),
            row("m:0123456789abcdef:remote", 3, remote=True, machineName="Desk", externalId="local_" + app_id, canOpen=False)]}
        # Extra columns so the wheel before the rest has a column scroll to take.
        dashboard["threads"] += [row(f"fill-{n}", 10 + n) for n in range(12)]
        with tempfile.TemporaryDirectory(prefix="asb-copy-kind-") as temporary:
            layout_path = Path(temporary) / "layout.json"
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard,
                                          theme_path=False, layout_path=layout_path)
            self.addCleanup(window.close)
            clipboard = SimpleNamespace(texts=[])
            clipboard.set = clipboard.texts.append
            window.get_clipboard = lambda: clipboard  # No write to a real clipboard.
            window.set_default_size(680, 420)
            window.present(); window.set_focus(None); self.drain(.4)
            window.view_filter.set_selected(1); self.drain(.5); window.check_geometry(); self.drain()
            for card in window.focus_widgets.values():
                window.ensure_card_controls(card)
            self.drain()
            cards = {row["id"]: window.focus_widgets[row["id"]] for row in dashboard["threads"]}
            copy_of = lambda identity: cards[identity].asb_copy_button
            tag_of = lambda identity: copy_of(identity).asb_tag
            words_of = lambda identity: cards[identity].asb_copy_words
            # The tag is hidden at rest and shows the complete word after the 250 ms rest.
            self.assertFalse(copy_of("local").asb_tag_shown)
            self.assertFalse(tag_of("local").get_reveal_child())
            def motion(identity, inside):
                button = copy_of(identity)
                controller = SimpleNamespace(get_widget=lambda: button)
                if inside:
                    window.copy_button_enter(controller, 0, 0)
                else:
                    window.copy_button_leave(controller)
            motion("local", True)
            self.assertFalse(copy_of("local").asb_tag_shown)
            self.drain(.05)
            # Before the rest the wheel goes to the column and does not switch the kind.
            adjustment = window.scroll.get_hadjustment()
            before = adjustment.get_value()
            self.assertEqual(window.copy_kind, "absolute")
            self.assertTrue(window.scroll_horizontal(None, 0, 1))
            self.assertEqual(window.copy_kind, "absolute")
            self.assertIsNotNone(window.scroll_target)  # The column spring takes the wheel.
            end = time.monotonic() + 6
            while window.scroll_target is not None and time.monotonic() < end:
                self.drain(.02)
            self.assertIsNone(window.scroll_target)
            self.assertGreater(adjustment.get_value(), before)
            self.assertEqual(window.copy_kind, "absolute")
            # After the rest the tag slides out with the complete word, and the wheel switches every local card.
            self.drain(.3)
            self.assertTrue(copy_of("local").asb_tag_shown)
            self.assertTrue(tag_of("local").get_reveal_child())
            self.assertEqual(words_of("local").get_visible_child_name(), "absolute")
            self.assertEqual(len(cards["local"].asb_copy_dots), 2)
            self.assertEqual(words_of("local").get_child_by_name("name").get_label(), "Name")
            self.assertEqual(words_of("local").get_child_by_name("absolute").get_label(), "Absolute")
            self.assertTrue(window.scroll_horizontal(None, 0, 1))
            self.assertEqual(window.copy_kind, "name")
            self.assertEqual(asb.read_layout(layout_path)["copyKind"], "name")
            self.assertEqual(words_of("local").get_visible_child_name(), "name")
            self.assertEqual(words_of("local-2").get_visible_child_name(), "name")
            # The remote card uses the same two kinds.
            motion("m:0123456789abcdef:remote", True)
            self.drain(.3)
            self.assertEqual(copy_of("m:0123456789abcdef:remote").asb_tag_shown, True)
            self.assertEqual(words_of("m:0123456789abcdef:remote").get_visible_child_name(), "name")
            self.assertTrue(window.scroll_horizontal(None, 0, 1))
            self.assertEqual(window.copy_kind, "absolute")
            motion("m:0123456789abcdef:remote", False)
            # Alt+Up and Alt+Down switch the kind on a focused copy button.
            local_copy = copy_of("local")
            window.set_focus(local_copy); window.set_focus_visible(True); window.key_focus_changed(); self.drain(.1)
            self.assertTrue(local_copy.asb_tag_shown)
            self.assertTrue(window.row_key(None, asb.Gdk.KEY_Up, 0, asb.Gdk.ModifierType.ALT_MASK, "local"))
            self.assertEqual(window.copy_kind, "name")
            self.assertTrue(window.row_key(None, asb.Gdk.KEY_Down, 0, asb.Gdk.ModifierType.ALT_MASK, "local"))
            self.assertEqual(window.copy_kind, "absolute")
            self.assertEqual(asb.read_layout(layout_path)["copyKind"], "absolute")
            # Allow time for optional captures before the feedback expires.
            if not os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS"):
                window.copy_feedback_ms = 300
            footer = cards["local"].asb_footer_stack
            self.assertEqual(footer.get_visible_child_name(), "line")
            local_copy.emit("clicked"); self.drain(.1)
            self.assertEqual(clipboard.texts[-1], absolute)
            self.assertEqual(footer.get_visible_child_name(), "copied")
            self.assertEqual(cards["local"].asb_feedback_label.get_label(), "Absolute session copied")
            # The footer stack never hides the limit clock, state, or age; only the visible page changes.
            self.assertTrue(cards["local"].asb_state_label.get_visible())
            self.assertTrue(cards["local"].asb_age_label.get_parent().get_visible())
            self.assertEqual(local_copy.get_child().get_icon_name(), "object-select-symbolic")
            # The footer shows the copied text, so the tooltip stays.
            self.assertEqual(local_copy.get_tooltip_text(), "Copy absolute reference. Scroll to change the kind.")
            self.assert_accessible_label(local_copy, "Absolute session copied", asb.Gtk.AccessibleProperty.DESCRIPTION)
            output = os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS")
            if output:
                Path(output).mkdir(parents=True, exist_ok=True)
                window.scroll.get_hadjustment().set_value(0); self.drain(.1)
                self.capture(window, Path(output) / "native-copy-absolute-copied.png")
            self.drain_until(lambda: cards["local"].asb_copy_timer is None)
            self.assertEqual(footer.get_visible_child_name(), "line")
            self.assertTrue(cards["local"].asb_state_label.get_visible())
            self.assertTrue(cards["local"].asb_age_label.get_parent().get_visible())
            self.assertEqual(local_copy.get_tooltip_text(), "Copy absolute reference. Scroll to change the kind.")
            # Name copies the title.
            self.assertTrue(window.row_key(None, asb.Gdk.KEY_Up, 0, asb.Gdk.ModifierType.ALT_MASK, "local"))
            self.assertEqual(window.copy_kind, "name")
            local_copy.emit("clicked"); self.drain(.1)
            self.assertEqual(clipboard.texts[-1], dashboard["threads"][0]["title"])
            self.assertEqual(cards["local"].asb_feedback_label.get_label(), "Name copied")
            self.assertEqual(local_copy.get_tooltip_text(), "Copy name. Scroll to change the kind.")
            if output:
                window.scroll.get_hadjustment().set_value(0); self.drain(.1)
                self.capture(window, Path(output) / "native-copy-name-copied.png")
            self.drain_until(lambda: cards["local"].asb_copy_timer is None)
            # The remote card copies the same kind.
            remote_copy = copy_of("m:0123456789abcdef:remote")
            self.assertEqual((remote_copy.get_tooltip_text(), remote_copy.asb_action),
                             ("Copy name. Scroll to change the kind.", "win.copy-reference"))
            remote_copy.emit("clicked"); self.drain(.1)
            self.assertEqual(clipboard.texts[-1], dashboard["threads"][2]["title"])
            self.assertEqual(cards["m:0123456789abcdef:remote"].asb_feedback_label.get_label(), "Name copied")
            self.assertEqual(remote_copy.get_tooltip_text(), "Copy name. Scroll to change the kind.")
            if output:
                window.scroll.get_hadjustment().set_value(0); self.drain(.1)
                self.capture(window, Path(output) / "native-copy-remote-card.png")
            self.drain_until(lambda: cards["m:0123456789abcdef:remote"].asb_copy_timer is None)
            # The row panel caption shows the done text after a copy.
            window.show_context(cards["local"]); self.drain(.3)
            panel = window.context_menu
            panel.asb_copies["name"].emit("clicked"); self.drain(.1)
            self.assertEqual(panel.asb_copies["name"].asb_caption.get_label(), "Name copied")
            self.assertEqual(clipboard.texts[-1], dashboard["threads"][0]["title"])
            self.drain_until(lambda: panel.asb_copy_timer is None)
            self.assertEqual(panel.asb_copies["name"].asb_caption.get_label(), "Name: the session title")
            panel.popdown(); self.drain(.2)
            # The tag captures for asb-main: Name and Absolute words on a Comfortable card.
            if output:
                Path(output).mkdir(parents=True, exist_ok=True)
                def snap(name):
                    window.scroll.get_hadjustment().set_value(0)
                    self.drain(.1)
                    self.capture(window, Path(output) / name)
                window.set_focus(local_copy); window.set_focus_visible(True); window.key_focus_changed()
                window.change_copy_kind("name"); self.drain(.3)
                snap("native-copy-tag-name.png")
                window.change_copy_kind("absolute"); self.drain(.3)
                snap("native-copy-tag-absolute.png")
                # A3 (d): a remote card through the real hover path, only its tag showing.
                window.set_focus(None); window.set_focus_visible(False); window.key_focus_changed()
                window.show_copy_tag(local_copy, False)
                remote_card = cards["m:0123456789abcdef:remote"]
                window.row_hover(SimpleNamespace(contains_pointer=lambda: True, get_widget=lambda: remote_card))
                motion("m:0123456789abcdef:remote", True)
                window.change_copy_kind("name"); self.drain(.35)
                self.assertTrue(remote_card.has_css_class("asb-hovered"))
                self.assertFalse(copy_of("local").asb_tag_shown)
                self.assertTrue(remote_copy.asb_tag_shown)
                snap("native-copy-remote-tag-name.png")
                motion("m:0123456789abcdef:remote", False)
                window.row_hover(SimpleNamespace(contains_pointer=lambda: False, get_widget=lambda: remote_card))
                # R7 (f): 4x nearest-neighbor crops of the actions area of the two tag shots, in one PNG.
                from gi.repository import GdkPixbuf
                def actions_crop(path):
                    pix = GdkPixbuf.Pixbuf.new_from_file(str(path))
                    found, box = cards["local"].asb_copy_button.get_parent().compute_bounds(window)
                    x, y = int(box.origin.x), int(box.origin.y)
                    w, h = max(1, int(box.size.width) + 8), max(1, int(box.size.height) + 4)
                    x, y = max(0, x - 4), max(0, y - 2)
                    w = min(w, pix.get_width() - x)
                    h = min(h, pix.get_height() - y)
                    crop = pix.new_subpixbuf(x, y, w, h)
                    return crop.scale_simple(w * 4, h * 4, GdkPixbuf.InterpType.NEAREST)
                left = actions_crop(Path(output) / "native-copy-tag-name.png")
                right = actions_crop(Path(output) / "native-copy-tag-absolute.png")
                both = GdkPixbuf.Pixbuf.new(GdkPixbuf.Colorspace.RGB, True, 8,
                                            left.get_width() + right.get_width() + 12,
                                            max(left.get_height(), right.get_height()))
                both.fill(0x1e1e1eff)
                left.copy_area(0, 0, left.get_width(), left.get_height(), both, 0, 0)
                right.copy_area(0, 0, right.get_width(), right.get_height(), both, left.get_width() + 12, 0)
                both.savev(str(Path(output) / "native-copy-tag-crops.png"), "png", [], [])

    def mute_wheel_board(self, width=520, threads=None):
        dashboard = {"generatedAtMs": NOW, "providers": [], "threads": threads or [
            {"id": identity, "provider": "codex", "providerLabel": "Codex", "title": "Plan the garden " + identity,
             "cwd": "/example/garden", "projectName": "garden", "state": "idle", "canOpen": True,
             "updatedAtMs": NOW - n * 1000, "unread": identity == "unread"}
            for n, identity in enumerate(("read", "unread", "other"))]}
        temporary = tempfile.TemporaryDirectory(prefix="asb-mute-wheel-")
        self.addCleanup(temporary.cleanup)
        layout = Path(temporary.name) / "layout.json"
        asb.write_layout(layout, 240, "comfortable")
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_a, **_k: None),
                                    (asb, "EventStream", lambda *_a, **_k: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start(); self.addCleanup(patcher.stop)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard, theme_path=False, layout_path=layout)
        self.addCleanup(window.close)
        window.set_default_size(width, 430)
        window.present(); window.set_focus(None); self.drain(.4)
        window.check_geometry(); self.drain(.3)
        for card in window.focus_widgets.values():
            window.ensure_card_controls(card)
        self.drain(.2)
        return window

    def lazy_board(self, count=300, width=420, height=600):
        dashboard = {"generatedAtMs": NOW, "providers": [], "threads": board_rows(count), "persistentUnread": False}
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard, theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.set_default_size(width, height)
        window.present(); self.drain(.3); window.check_geometry(); self.drain()
        return window, dashboard

    def assert_columns_filled(self, window):
        """Each filled column lists the cards of its rows in order, each other column is empty, and only filled cards are in focus_widgets."""
        parts, filled = window.column_parts, window.filled_columns
        for number, part in enumerate(parts):
            cards = board_children(window.list_columns[number])
            self.assertEqual([card.asb_focus_key for card in cards], [row["id"] for row in part] if number in filled else [])
            self.assertEqual(board_listed(window.list_columns[number]), cards)
        self.assertEqual(list(window.focus_widgets), [identity for identity in window.row_order if window.row_columns[identity] in filled])

    def test_five_columns_in_view_fill_two_now_then_one_per_painted_frame(self):
        window, _dashboard = self.lazy_board(300, width=1400, height=900)
        window.view_filter.set_selected(1); self.drain()
        window.set_focus(None)
        window.layout_signature = None
        window.render()
        def wait_for_fill():
            end = time.monotonic() + 6
            while (window.side_fill_tick or window.side_fill_frame or window.side_fill_idle) and time.monotonic() < end:
                self.drain(.02)
        first, last = window.column_range(sides=False)
        self.assertEqual(last - first, 5)
        self.assertEqual(window.filled_columns, {first, first + 1})
        paints, fills = [], []
        clock = window.get_frame_clock()
        handler = clock.connect("after-paint", lambda clock: paints.append((clock.get_frame_counter(), set(window.filled_columns))))
        self.addCleanup(clock.disconnect, handler)
        fill = window.fill_columns
        def record(numbers):
            numbers = tuple(numbers)
            self.assertEqual(len(numbers), 1)
            self.assertTrue(paints)
            fills.append((clock.get_frame_counter(), numbers[0]))
            return fill(numbers)
        with patch.object(window, "fill_columns", record):
            wait_for_fill()
        self.assertEqual(paints[0][1], {first, first + 1})
        self.assertEqual(len({frame for frame, _number in fills}), len(fills))
        self.assertEqual([number for _frame, number in fills[:3]], list(range(first + 2, last)))
        # A fill shows in the next frame's paint. Count by frame, not by paint: a compositor paint can come between fills.
        self.assertTrue(set(range(first, last)) <= next(columns for frame, columns in paints if frame > fills[2][0]))
        self.assert_columns_filled(window)

    def test_side_columns_fill_one_at_a_time_after_the_first_paint(self):
        window, _dashboard = self.lazy_board(300, width=1400, height=900)
        window.set_focus(None)
        window.layout_signature = None
        window.render()
        touching = set(range(*window.column_range(sides=False)))
        page = window.scroll.get_hadjustment().get_page_size()
        nearby = set(range(*window.column_range(-page, 3 * page, sides=False))) & set(range(len(window.column_parts)))
        # The board of lazy_board is Compact, which starts with one column.
        initial = set(sorted(touching)[:1])
        self.assertEqual(window.filled_columns, initial)
        self.assertTrue(nearby - touching)
        first_paint, fills = [], []
        clock = window.get_frame_clock()
        handler = clock.connect("after-paint", lambda _clock: first_paint.append(set(window.filled_columns)))
        self.addCleanup(clock.disconnect, handler)
        fill = window.fill_columns
        def record(numbers):
            fills.append(tuple(numbers))
            self.assertTrue(first_paint)
            return fill(numbers)
        with patch.object(window, "fill_columns", record):
            end = time.monotonic() + 6
            while (window.side_fill_tick or window.side_fill_frame or window.side_fill_idle) and time.monotonic() < end:
                self.drain(.02)
        self.assertEqual(first_paint[0], initial)
        self.assertEqual(window.filled_columns, nearby)
        queued = sorted(nearby - initial, key=lambda number: max(min(touching) - number, number - max(touching), 0))
        self.assertEqual(fills, [(number,) for number in queued])
        self.assertIsNone(window.side_fill_frame)
        self.assertIsNone(window.side_fill_idle)
        self.assertIsNone(window.side_fill_tick)

    def board_window(self, count, limit=0):
        # No server: a failed refresh shows a notice, and the notice changes the list height.
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", {"generatedAtMs": NOW, "providers": [], "threads": board_rows(count)},
                                      theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        # A column that lost a card from its internal list loops forever when GTK frees it; a failed test must not leave one.
        self.addCleanup(lambda: [card.unparent() for column in window.list_columns for card in board_children(column)])
        window.card_limit = limit
        window.set_default_size(1000, 500)
        window.present(); self.drain(.3)
        window.render(); self.drain(.2)
        GTK_WARNINGS.clear()
        return window

    def order_hold_window(self, limit=0):
        window = self.board_window(70, limit=limit)
        window.order_hold_seconds = .12
        return window

    def order_change(self, window):
        board = copy.deepcopy(window.dashboard)
        moved = next(row for row in board["threads"] if row["id"] == window.row_order[-2])
        moved.update(title="New question content", pending=True, questionAttention=True, updatedAtMs=NOW + 60_000)
        return board, moved["id"]

    def column_ids(self, window):
        return [[card.asb_thread["id"] for card in board_children(column)]
                for column in window.list_columns if column.get_parent()]

    def test_order_hold_keeps_columns_and_updates_content_and_removed_rows(self):
        window = self.order_hold_window()
        window.order_hold_seconds = .5
        window.pending = True; window.render(); self.drain(.1)
        columns, order = self.column_ids(window), list(window.row_order)
        places = {identity: card.compute_bounds(window.list_body)[1].origin.y for identity, card in window.focus_widgets.items()}
        board, moved = self.order_change(window)
        leaving = order[0]
        row = next(row for row in board["threads"] if row["id"] == leaving)
        row.update(pending=False, unread=False, drawer=True, title="Now in the drawer")
        window.board_pointer_motion(None, 100, 100)
        window.apply_dashboard(board, None)
        self.assertEqual(self.column_ids(window), columns)
        self.assertEqual(window.focus_widgets[leaving].asb_title_label.get_label(), "Now in the drawer")
        self.assertTrue(window.focus_widgets[leaving].asb_thread["drawer"])
        self.assertTrue(window.focus_widgets[moved].asb_dot.has_css_class("asb-question"))
        self.assertEqual(window.focus_widgets[moved].asb_title_label.get_label(), "New question content")
        board = copy.deepcopy(board)
        removed = order[1]
        board["threads"] = [row for row in board["threads"] if row["id"] != removed]
        board["threads"].append({**board["threads"][0], "id": "new-session", "pending": True})
        window.apply_dashboard(board, None)
        self.assertNotIn(removed, window.row_order)
        self.assertNotIn("new-session", window.row_order)
        self.assertEqual(self.column_ids(window), [[identity for identity in part if identity != removed] for part in columns])
        self.drain(.04)
        for identity in window.row_order:
            self.assertEqual(window.focus_widgets[identity].compute_bounds(window.list_body)[1].origin.y, places[identity])
        # Another refresh keeps the deletion gap and its original hold deadline.
        window.apply_dashboard(copy.deepcopy(board), None); self.drain(.03)
        for identity in window.row_order:
            self.assertEqual(window.focus_widgets[identity].compute_bounds(window.list_body)[1].origin.y, places[identity])
        window.board_pointer_leave()
        self.assertTrue(all(card.get_margin_top() == 0 for card in window.focus_widgets.values()))
        self.assertNotIn(leaving, window.row_order)
        self.assertIn("new-session", window.row_order)

    def test_order_hold_ends_after_idle_and_real_motion_extends_it(self):
        window = self.order_hold_window()
        before = list(window.row_order)
        board, moved = self.order_change(window)
        window.board_pointer_motion(None, 100, 100)
        window.apply_dashboard(board, None)
        self.drain(.08)
        window.board_pointer_motion(None, 101, 100)
        self.drain(.08)
        self.assertEqual(window.row_order, before)
        self.drain(.09)
        self.assertEqual(window.row_order[0], moved)
        self.assertIsNone(window.order_hold_timer)

    def test_order_hold_never_delays_explicit_layout_changes(self):
        changes = {
            "search": lambda w: w.search.set_text("Sample"),
            "states": lambda w: setattr(w, "states", {"idle"}),
            "profiles": lambda w: setattr(w, "profiles", {"|missing"}),
            "pending": lambda w: setattr(w, "pending", True),
            "archived": lambda w: setattr(w, "archived", True),
            "drawer": lambda w: setattr(w, "drawer_view", True),
            "view": lambda w: (setattr(w, "view", "comfortable"), setattr(w, "row_height", asb.COMFORTABLE_ROW_HEIGHT)),
            "window-size": lambda w: setattr(w, "geometry", (w.geometry[0] - 30, w.geometry[1])),
            "column-width": lambda w: setattr(w, "column_width", w.column_width + 30),
            "show-all": lambda w: w.open_row(None, w.card_for(asb.MORE_ID)),
        }
        real_pointer = shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10")
        for name, change in changes.items():
            with self.subTest(change=name):
                if real_pointer:
                    subprocess.run(["xdotool", "mousemove", "9999", "9999"], check=True)
                window = self.order_hold_window(limit=30)
                board, moved = self.order_change(window)
                if real_pointer:
                    from gi.repository import GdkX11
                    ok, point = window.list_body.compute_point(window, asb.Graphene.Point().init(window.column_pixel_width + 6, 12))
                    self.assertTrue(ok)
                    left, top = window.get_surface_transform()
                    subprocess.run(["xdotool", "mousemove", "--window", str(GdkX11.X11Surface.get_xid(window.get_surface())),
                                    str(round(point.x + left)), str(round(point.y + top))], check=True)
                    self.drain(.02)
                else:
                    window.board_pointer_motion(None, 50, 50)
                before, start = self.column_ids(window), time.monotonic()
                window.apply_dashboard(board, None)
                self.assertTrue(window.order_pending)
                self.assertEqual(self.column_ids(window), before)
                change(window); window.render()
                self.assertEqual(window.row_order, [row["id"] for row in window.visible_rows()])
                self.assertFalse(window.order_pending)
                self.assertIsNone(window.order_hold_timer)
                if real_pointer:
                    print(f"ORDER-BYPASS {name} t={time.monotonic() - start:.3f}s before=during={before} after={self.column_ids(window)}", flush=True)
                window.close()

    def assert_board_columns(self, window, laid_out=False):
        """Each column holds its target cards in the target order, as widget children and in the internal list of GTK."""
        shown = [column for column in window.list_columns if column.get_parent()]
        self.assertEqual(len(shown), window.actual_columns)
        # Columns in view that are not filled yet wait for their painted frame; after layout every one has its cards.
        needed = set(range(*window.column_range(sides=False))) & set(range(len(shown)))
        self.assertTrue(needed <= window.filled_columns | (set() if laid_out else set(window.side_columns)))
        for number, column in enumerate(shown):
            identities = window.row_order[number * window.capacity:(number + 1) * window.capacity]
            target = [window.focus_widgets[identity] for identity in identities] if number in window.filled_columns else []
            self.assertEqual(board_children(column), target)
            self.assertEqual(board_listed(column), target)
            if laid_out:
                # Each card sits right under the one before it: no empty slot.
                bottom = 0
                for card in target:
                    self.assertEqual(round(card.compute_bounds(column)[1].origin.y), bottom)
                    bottom += card.get_height()
        self.assertTrue(all(not board_children(column) and not board_listed(column) for column in window.list_columns if not column.get_parent()))
        self.assertEqual(GTK_WARNINGS, [])
        return shown

    def test_board_never_inserts_a_card_twice_or_with_a_parent(self):
        window = self.board_window(70)
        columns = list(window.list_columns)
        original = asb.column_moves
        def twice(current, target):
            # The same card twice in the moves of one column, as one card twice in a column target gives.
            removals, inserts = original(current, target)
            return removals, inserts + inserts[:1]
        with patch.object(asb, "column_moves", twice):
            board = copy.deepcopy(window.dashboard)
            board["threads"][window.capacity * 2]["updatedAtMs"] = NOW + 60_000
            board["threads"][window.capacity * 2].update(pending=True, unread=True)
            window.apply_dashboard(board, None); self.drain(.3)
        self.assertEqual(window.row_order[0], board["threads"][window.capacity * 2]["id"])
        self.assertEqual(self.assert_board_columns(window, laid_out=True), columns[:window.actual_columns])

    def test_board_replaces_the_columns_when_the_internal_list_of_one_has_a_stale_entry(self):
        window = self.board_window(70)
        self.assertGreaterEqual(window.actual_columns, 3)
        columns = list(window.list_columns)
        first, second, third = columns[:3]
        # GTK 4 gives no warning when a card of a column is inserted into the same column again: the internal list holds it twice.
        # The first column then keeps a stale entry for a card that left the widget tree, the second column lists a card twice.
        # GTK lays out the internal list, so each stale entry takes a slot that no card fills.
        card = first.get_row_at_index(1)
        first.insert(card, 0)
        first.remove(card)
        # The last card of a column is the one that a card at the top pushes into the next column.
        second.insert(second.get_row_at_index(window.capacity - 1), 2)
        self.assertNotEqual(board_listed(first), board_children(first))
        self.assertNotEqual(board_listed(second), board_children(second))
        GTK_WARNINGS.clear()
        window.focus_widgets[window.row_order[window.capacity + 3]].grab_focus(); self.drain(.1)
        focused = window.focus_key()
        # A pending card goes to the top: it moves from the third column to the first.
        board = copy.deepcopy(window.dashboard)
        moved = window.row_order[2 * window.capacity + 2]
        next(row for row in board["threads"] if row["id"] == moved).update(pending=True, unread=True, updatedAtMs=NOW + 60_000)
        window.apply_dashboard(board, None); self.drain(.3)
        self.assertEqual(window.row_order[0], moved)
        shown = self.assert_board_columns(window, laid_out=True)
        # All columns are new. The old ones stay alive, with no card, because a card can still point into their internal list.
        self.assertTrue(set(columns).isdisjoint(shown))
        self.assertEqual(window.retired_columns[:len(columns)], columns)
        self.assertEqual([board_children(column) for column in window.retired_columns], [[]] * len(window.retired_columns))
        self.assertEqual(window.focus_key(), focused)
        # Closing the window works with the old columns kept.
        window.close(); self.drain(.2)
        self.assertEqual((window.list_columns, GTK_WARNINGS), ([], []))

    def ink(self, widget):
        """The highest painted alpha of one widget: 0 when CSS hides it, below 255 when CSS dims it."""
        snapshot = asb.Gtk.Snapshot()
        asb.Gtk.WidgetPaintable.new(widget).snapshot(snapshot, widget.get_width(), widget.get_height())
        node = snapshot.to_node()
        if node is None:
            return 0
        # The Cairo renderer needs no surface, and its result does not depend on the renderer of the test display.
        renderer = asb.Gsk.CairoRenderer()
        renderer.realize(None)
        data, _stride = asb.Gdk.TextureDownloader.new(renderer.render_texture(node, None)).download_bytes()
        renderer.unrealize()
        return max(data.get_data()[3::4])

    def settle(self, window):
        # CSS state reaches the widgets in the next frame, and the test display can paint only one frame each second.
        self.drain(.1)
        frames = []
        handler = window.get_frame_clock().connect("after-paint", lambda *_args: frames.append(True))
        window.queue_draw()
        end = time.monotonic() + 6
        while not frames and time.monotonic() < end:
            self.drain(.02)
        window.get_frame_clock().disconnect(handler)
        self.assertTrue(frames)
        self.drain(.05)

    def foreground(self, window, active=True):
        """Set the active state: the board plays the card glide and the message lights, and shows seconds, only while it is active."""
        patcher = patch.object(window, "is_active", return_value=active)
        patcher.start()
        self.addCleanup(patcher.stop)
        window.notify("is-active")

    def card_board(self, rows, palette=None, font="Cantarell 11"):
        asb.Gtk.Settings.get_default().set_property("gtk-font-name", font)
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb, "request_async", lambda *args: None)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", {"generatedAtMs": NOW, "providers": [], "threads": rows},
                                       theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.set_default_size(520, 400)
        window.present(); window.set_focus(None); self.drain(.3)
        window.view_filter.set_selected(1); self.drain(.3); window.check_geometry(); self.drain()
        if palette:
            window.set_palette(palette)
        for card in window.focus_widgets.values():
            window.ensure_card_controls(card)
        self.settle(window)
        return window

    @staticmethod
    def card_row(key, **extra):
        return {"id": key, "provider": "codex", "providerLabel": "Codex", "title": "Write the release notes for the summer catalog",
                "cwd": "/example/docs-site", "projectName": "docs-site", "state": "idle", "canOpen": True,
                "updatedAtMs": NOW - 60_000, **extra}

    def test_zoom_badge_shows_the_level_rings_on_each_change_and_hides_after_a_reset(self):
        window = self.card_board([self.card_row("a"), self.card_row("b")])
        window.set_default_size(900, 600); window.check_geometry(); self.settle(window)
        badge, control = window.zoom_badge, asb.Gdk.ModifierType.CONTROL_MASK
        press = lambda key: window.window_key(None, key, 0, control)
        ringed = lambda: badge.has_css_class("asb-zoom-ring")
        announced = []
        if hasattr(badge, "announce"):
            patcher = patch.object(badge, "announce", lambda text, priority: announced.append((text, priority)))
            patcher.start()
            self.addCleanup(patcher.stop)
        # At 100% the badge hides; it is the first toolbar end button, left of Refresh, with the toolbar button look.
        self.assertFalse(badge.get_visible())
        self.assertIs(badge.get_parent(), window.toolbar_end)
        self.assertIsNone(badge.get_prev_sibling())
        self.assertIs(badge.get_next_sibling(), window.refresh_button)
        self.assertTrue(badge.has_css_class("asb-toolbar-button"))
        self.assertEqual(badge.get_tooltip_text(), "Reset zoom to 100% (Ctrl+0)")
        def shown(label, ring):
            self.assertEqual((badge.get_visible(), badge.get_label(), ringed()), (True, label, ring))
            self.assert_accessible_label(badge, f"Zoom {label}. Reset to 100%")
        def wait_for_ring_to_end(started, duration):
            deadline = started + duration + .25
            while ringed() and time.monotonic() < deadline:
                self.assertTrue(badge.get_visible())
                self.drain(.005)
            self.assertFalse(ringed())
            elapsed = time.monotonic() - started
            self.assertGreaterEqual(elapsed, duration - .1)
            self.assertLessEqual(elapsed, duration + .25)
        # Ctrl+plus shows 110% with the ring, which goes after 400 ms; a new step in that time starts the 400 ms again.
        started = time.monotonic()
        self.assertTrue(press(asb.Gdk.KEY_plus)); shown("110%", True)
        # Under load one main loop turn can outlast the 400 ms: the ring may then be gone, but not before 300 ms.
        self.drain(.25); shown("110%", ringed() or time.monotonic() - started < .3)
        started = time.monotonic()
        self.assertTrue(press(asb.Gdk.KEY_plus)); shown("125%", True)
        wait_for_ring_to_end(started, .4); shown("125%", False)
        if hasattr(badge, "announce"):
            self.assertEqual(announced, [("Zoom 110%", asb.Gtk.AccessibleAnnouncementPriority.MEDIUM),
                                         ("Zoom 125%", asb.Gtk.AccessibleAnnouncementPriority.MEDIUM)])
        # A click resets to 100%: 100% with the ring for 1.5 s, then the badge hides.
        started = time.monotonic()
        badge.emit("clicked")
        self.assertEqual(window.board_zoom, 100)
        shown("100%", True)
        self.settle(window)
        reset_size = (badge.get_width(), badge.get_height(), badge.get_pango_context().get_font_description().get_size())
        wait_for_ring_to_end(started, 1.5); self.assertFalse(badge.get_visible())
        # Ctrl+0 also resets. A step before expiry cancels the hide.
        window.zoom_reset_ms = 250
        self.assertTrue(press(asb.Gdk.KEY_minus)); self.drain(.5); shown("90%", False)
        self.assertTrue(press(asb.Gdk.KEY_0)); shown("100%", True)
        self.drain(.05)
        started = time.monotonic()
        self.assertTrue(press(asb.Gdk.KEY_plus)); shown("110%", True)
        wait_for_ring_to_end(started, .4); shown("110%", False)
        self.assertTrue(press(asb.Gdk.KEY_0))
        self.drain_until(lambda: not badge.get_visible())
        del window.zoom_reset_ms
        # Enter or Space on the badge activates it as a click.
        window.set_board_zoom(150); started = time.monotonic(); badge.activate(); self.drain(.4)
        self.assertEqual(window.board_zoom, 100)
        # The reset ring stays 1.5 s: it is gone, and the badge hidden, only when a slow main loop turn outlasted 1.4 s.
        if ringed() or time.monotonic() - started < 1.4:
            shown("100%", True)
        else:
            self.assertFalse(badge.get_visible())
        # A paint wait can outlast the ring. Check it before measuring the badge at 200%.
        window.set_board_zoom(200); shown("200%", True)
        self.settle(window)
        self.assertEqual((badge.get_width(), badge.get_height(), badge.get_pango_context().get_font_description().get_size()), reset_size)
        # It never covers the window controls and still shows at the narrowest toolbar.
        for width in (900, 400, 300, 160):
            with self.subTest(width=width):
                window.set_default_size(width, 600); window.check_geometry(); self.settle(window)
                self.assertTrue(badge.get_mapped() and badge.get_width() > 0)
                badge_box, controls_box = badge.compute_bounds(window)[1], window.window_controls.compute_bounds(window)[1]
                self.assertLessEqual(badge_box.origin.x + badge_box.size.width, controls_box.origin.x)
                self.assertLessEqual(controls_box.origin.x + controls_box.size.width, window.get_width())
                self.assertGreaterEqual(badge_box.origin.x, 0)

    def test_zoom_badge_shows_a_saved_zoom_at_start_with_no_ring(self):
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb, "request_async", lambda *args: None)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        with tempfile.TemporaryDirectory(prefix="asb-zoom-badge-") as temporary:
            layout = Path(temporary) / "layout.json"
            asb.write_layout(layout, 240, "compact", zoom=125)
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", {"generatedAtMs": NOW, "providers": [], "threads": [self.card_row("a")]},
                                           theme_path=False, layout_path=layout)
            self.addCleanup(window.close)
            window.present(); self.drain(.3)
            badge = window.zoom_badge
            self.assertEqual((badge.get_visible(), badge.get_label(), badge.has_css_class("asb-zoom-ring"), window.zoom_badge_timer),
                             (True, "125%", False, None))
            self.assert_accessible_label(badge, "Zoom 125%. Reset to 100%")

    def test_remote_chat_jump_and_tools(self):
        row = self.card_row("a", remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=True, provider="mcode")
        window = self.card_board([row])
        calls = []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)):
            window.row_no_open_click(SimpleNamespace(get_widget=lambda: window.focus_widgets["a"]), 1, 0, 0, "a")
            chat = window.chat
            self.assertEqual(chat.limit, 4000)
            turns = [{"role": "assistant", "text": "message " + str(i), "atMs": i} for i in range(30)]
            turns.extend([{"role": "tool", "name": "Read", "state": "failed", "text": "test"},
                          {"role": "tool", "name": "Edit", "state": "stopped"}, {"role": "tool", "more": 2}])
            calls.pop()[2]({"turns": turns}, None)
            self.drain(.3)
            self.assertTrue(chat.at_end())
            run = chat.blocks.get_last_child().get_last_child()
            toggle = run.get_first_child()
            self.assertTrue(toggle.get_next_sibling().get_visible())
            self.assertFalse(run.get_last_child().get_visible())
            toggle.set_active(True)
            self.assertTrue(run.get_last_child().get_visible())
            self.assertEqual(run.get_last_child().get_text(), "and 2 more")
            self.assertFalse(chat.jump.get_visible())
            chat.adjustment.set_value(0)
            self.assertTrue(chat.jump.get_visible())
            self.assertFalse(chat.jump_dot.get_visible())
            self.assertEqual((chat.jump.get_halign(), chat.jump.get_valign()), (asb.Gtk.Align.END, asb.Gtk.Align.END))
            self.assert_accessible_label(chat.jump_button, "Jump to latest")
            first = chat.blocks.get_first_child().get_last_child()
            chat.fetch()
            with patch.object(chat, "sync_delivery", side_effect=AssertionError):
                calls.pop()[2]({"turns": turns}, None)
            chat.fetch()
            calls.pop()[2]({"turns": turns + [{"role": "assistant", "text": "reply"}]}, None)
            self.drain(.1)
            self.assertIs(chat.blocks.get_first_child().get_last_child(), first)
            self.assertTrue(chat.jump.get_visible())
            self.assertTrue(chat.jump_dot.get_visible())
            self.assert_accessible_label(chat.jump_button, "New reply · Jump to latest")
            chat.fetch()
            calls.pop()[2]({"turns": chat.latest + [{"role": "peer", "text": "more"}]}, None)
            self.drain(.1)
            self.assertTrue(chat.jump_dot.get_visible())
            self.assertEqual(chat.adjustment.get_value(), 0)
            chat.jump_button.emit("clicked")
            self.assertTrue(chat.at_end())
            self.assertFalse(chat.jump.get_visible())
            self.assertFalse(chat.jump_dot.get_visible())
            chat.fetch()
            calls.pop()[2](None, asb.CHAT_FAILED)
            self.assertEqual(chat.error.get_text(), asb.CHAT_REFRESH_FAILED)
            self.assertEqual(len(chat.thread_entries), 33)

    def test_remote_chat_requests(self):
        # Made-up requests of a remote row: a multi-select question with an Other field and a single-select one, and an approval.
        question = {"requestId": "a" * 32, "questions": [
            {"header": "Checks", "question": "Which made-up checks should run?", "multiSelect": True, "allowOther": True,
             "options": [{"label": "Lint", "description": "Check the style of the sample files."},
                         {"label": "Unit tests", "description": "Run the fast sample tests."},
                         {"label": "Docs", "description": ""}]},
            {"header": "", "question": "Which sample branch?", "multiSelect": False, "allowOther": True,
             "options": [{"label": "main", "description": ""}, {"label": "next", "description": ""}]}]}
        approval = {"requestId": "b" * 32, "kind": "tool", "title": "Run a made-up command?",
                    "display": [{"label": "Command", "text": "npm run sample-check", "mono": True}], "note": True}
        row = self.card_row("a", remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=True,
                            provider="claude-desktop-code", question=question, approval=approval)
        window = self.card_board([row])
        window.set_default_size(900, 820); self.settle(window); window.check_geometry(); self.drain(.1)
        calls = []
        refreshed = []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)), \
                patch.object(window, "refresh", lambda *args, **kwargs: refreshed.append(kwargs)):
            window.row_no_open_click(SimpleNamespace(get_widget=lambda: window.focus_widgets["a"]), 1, 0, 0, "a")
            chat = window.chat
            self.assertEqual(refreshed, [{"queue": True}])
            calls.pop()[2]({"turns": [{"role": "assistant", "text": f"Made-up turn {i}.", "atMs": i} for i in range(15)]}, None)
            self.drain(.3)
            # Android order: the approval card, then the question card, below the turns.
            self.assertEqual(list(chat.request_cards), ["approval:" + "b" * 32, "question:" + "a" * 32])
            approval_card, question_card = chat.request_cards.values()
            self.assertIs(chat.requests.get_first_child(), approval_card)
            self.assertIs(chat.requests.get_parent(), chat.blocks.get_parent())
            self.assertEqual((approval_card.deny_button.get_label(), approval_card.allow_button.get_label()), ("Deny", "Allow once"))
            self.assertEqual(approval_card.entry.get_placeholder_text(), "Note for the agent (sent with Deny)")
            # The buttons work 1 s after the card shows.
            self.assertFalse(approval_card.allow_button.get_sensitive())
            self.drain(1.1)
            self.assertTrue(approval_card.allow_button.get_sensitive())
            # Send needs a valid answer to each question.
            self.assertFalse(question_card.send_button.get_sensitive())
            first, second = question_card.buttons
            first[0].set_active(True); first[2].set_active(True)
            self.assertEqual(question_card.selected[0], ["Lint", "Docs"])
            self.assertFalse(question_card.send_button.get_sensitive())
            second[1].set_active(True)
            self.assertEqual(question_card.selected[1], ["next"])
            # Single select: the Other text clears the choice, and a choice clears the text.
            question_card.entries[1].set_text("feature")
            self.assertEqual((question_card.selected[1], second[1].get_active()), ([], False))
            second[0].set_active(True)
            self.assertEqual((question_card.selected[1], question_card.entries[1].get_text()), (["main"], ""))
            question_card.entries[0].set_text("Spell check")
            self.assertTrue(question_card.send_button.get_sensitive())
            self.settle(window)
            if os.environ.get("ASB_REQUESTS_PNG"):
                chat.adjustment.set_value(0); self.drain(.2)
                found, origin = chat.requests.compute_point(chat.requests.get_parent(), asb.Graphene.Point().init(0, 0))
                chat.adjustment.set_value(origin.y - 40); self.drain(.3)
                self.capture(window, os.environ["ASB_REQUESTS_PNG"])
            question_card.send_button.emit("clicked")
            route, body = calls[-1][1], calls[-1][5]
            self.assertEqual((route, calls[-1][4]), ("/api/threads/a/answer", "POST"))
            self.assertEqual(body, {"requestId": "a" * 32, "answers": [{"selected": ["Lint", "Docs"], "other": "Spell check"},
                                                                       {"selected": ["main"]}]})
            self.assertEqual((question_card.note.get_text(), question_card.send_button.get_sensitive()), ("Sending", False))
            self.assertFalse(first[0].get_sensitive())
            calls.pop()[2]({"answered": True}, None)
            self.assertEqual(question_card.note.get_text(), "Sent")
            self.assertEqual(refreshed[-1], {"queue": True})
            # The deny note goes only with a deny; a replaced request shows the Android text.
            approval_card.entry.set_text("Use the sample script.")
            approval_card.deny_button.emit("clicked")
            self.assertEqual(calls[-1][5], {"requestId": "b" * 32, "decision": "deny", "note": "Use the sample script."})
            calls.pop()[2](None, "409:Replaced by a newer request.")
            self.assertEqual(approval_card.line.get_text(), "Replaced by a newer request.")
            self.assertEqual(approval_card.entry.get_text(), "")
            self.assertFalse(approval_card.allow_button.get_sensitive())
            # A card goes when the row no longer has its request; the other card stays as it is.
            window.apply_dashboard({**window.dashboard, "threads": [{**row, "approval": None}]}, None)
            self.drain(.1)
            self.assertEqual(list(chat.request_cards), ["question:" + "a" * 32])
            self.assertIs(chat.request_cards["question:" + "a" * 32], question_card)
            self.assertIsNone(approval_card.get_parent())
            # A new approval arrives while the reader is higher up: the dot shows, and the jump goes to the request first.
            chat.adjustment.set_value(0); self.drain(.1)
            self.assertFalse(chat.pinned)
            plan = {"requestId": "c" * 32, "kind": "plan", "title": "Approve the made-up plan?", "display": [], "note": False}
            window.apply_dashboard({**window.dashboard, "threads": [{**row, "approval": plan}]}, None)
            self.drain(.2)
            card = chat.request_cards["approval:" + "c" * 32]
            self.assertEqual((card.deny_button.get_label(), card.allow_button.get_label()), ("Keep planning", "Approve plan"))
            self.assertEqual(chat.jump_request, "approval:" + "c" * 32)
            self.assertTrue(chat.jump_dot.get_visible())
            self.drain(1.1)
            self.assertTrue(card.allow_button.get_sensitive())
            chat.jump_button.emit("clicked"); self.drain(.1)
            found, point = card.compute_point(chat.requests.get_parent(), asb.Graphene.Point().init(0, 0))
            adj = chat.adjustment
            self.assertEqual(adj.get_value(), min(point.y, adj.get_upper() - adj.get_page_size()))
            self.assertFalse(chat.jump_dot.get_visible())
            # Always allow shows only with its label, and it follows the card state as the other two buttons do.
            self.assertEqual(len(card.buttons), 2)
            always = {**approval, "requestId": "d" * 32, "allowAlwaysLabel": "Always allow"}
            window.apply_dashboard({**window.dashboard, "threads": [{**row, "approval": always}]}, None)
            self.drain(.1)
            card = chat.request_cards["approval:" + "d" * 32]
            self.assertEqual([button.get_label() for button in card.buttons], ["Deny", "Allow once", "Always allow"])
            self.assertEqual([button.get_sensitive() for button in card.buttons], [False] * 3)
            self.drain(1.1)
            self.assertEqual([button.get_sensitive() for button in card.buttons], [True] * 3)
            card.buttons[2].emit("clicked")
            self.assertEqual(calls[-1][5], {"requestId": "d" * 32, "decision": "allow_always"})
            self.assertEqual([button.get_sensitive() for button in card.buttons], [False] * 3)
            # The jump moved the card under the pointer: its buttons wait 1 s again.
            self.assertFalse(card.allow_button.get_sensitive())
            # Other replies, as Android maps them.
            for error, kind in ((None, "sent"), ("409:This request is closed.", "closed"), ("409:agy shows no answer form.", "text"),
                                ("400:Invalid answer.", "refused"), ("404:Route is not available.", "off"), ("404:Thread not found", "closed"),
                                ("0:", "error"), ("500:Cannot save the answer.", "error")):
                self.assertEqual(asb.answer_outcome(error)[0], kind, error)
            self.assertEqual(asb.answer_outcome("409:Already answered.", True), ("text", "Already answered."))
            # Closing the pane stops the dashboard text requests.
            window.close_chat()
            self.assertIsNone(window.chat)
        self.assertEqual(GTK_WARNINGS, [])

    def test_chat_opens_only_for_remote_cards(self):
        rows = [self.card_row("local", chat=True, canMessage=True, provider="claude-desktop-code", providerLabel="Claude"),
                self.card_row("remote", remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=True)]
        window = self.card_board(rows)
        calls = []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)):
            window.open_row(None, window.focus_widgets["local"])
            self.assertIsNone(window.chat)
            self.assertEqual([call[1] for call in calls], ["/api/threads/local/open"])
            calls.clear()
            window.open_row(None, window.focus_widgets["remote"])
            self.assertEqual(window.chat.row["id"], "remote")
            self.assertEqual([call[1] for call in calls], ["/api/threads/remote/chat?tools=1"])

    def test_chat_draft_and_failure(self):
        rows = [self.card_row(key, remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=True)
                for key in ("a", "b")]
        window = self.card_board(rows)
        calls = []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)):
            def show(key):
                window.open_row(None, window.focus_widgets[key])
                calls.pop()[2]({"turns": []}, None)
                self.drain(.1)
                return window.chat
            chat = show("a")
            editor = chat.entry.get_parent()
            single = editor.get_height()
            chat.buffer.set_text("line\n" * 12)
            self.drain(.1)
            self.assertGreater(editor.get_height(), single)
            self.assertEqual(editor.get_height(), round(24 + 170 * window.text_scale))
            chat.buffer.set_text("draft")
            self.assertEqual(show("b").buffer.props.text, "")
            chat = show("a")
            self.assertEqual(chat.buffer.props.text, "draft")
            chat.entry.emit("preedit-changed", "a")
            self.assertFalse(chat.entry_key(None, asb.Gdk.KEY_Return, 0, 0))
            self.assertFalse(calls)
            chat.entry.emit("preedit-changed", "")
            chat.send()
            chat.send()
            self.assertEqual(len(calls), 1)
            request = calls.pop()
            request[2](None, "Refused")
            self.assertEqual(chat.status.get_text(), "Refused")
            self.assertTrue(chat.status.has_css_class("chat-error"))
            self.assertIs(chat.delivery.get_parent(), chat.composer.get_parent())
            self.assertEqual(chat.retry_button.get_label(), "Retry")
            chat.retry_button.emit("clicked")
            self.assertEqual(calls[0][5], request[5])
            calls.pop()[2](None, "Refused")
            chat.edit_button.emit("clicked")
            self.assertEqual(chat.buffer.props.text, "draft")
            self.assertFalse(chat.thread_entries)
            chat.send()
            calls.pop()[2](None, "Refused")
            chat.dismiss_button.emit("clicked")
            self.assertFalse(chat.thread_entries)
            self.assertEqual(chat.buffer.props.text, "")
            window.set_visible(False)
            chat.fetch()
            self.assertFalse(calls)
            self.assertIsNone(chat.poll)
            window.present()
            self.drain(.1)
            self.assertEqual(len(calls), 1)

    def test_chat_older_and_pin(self):
        row = self.card_row("a", remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=True)
        window = self.card_board([row])
        calls = []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)):
            window.open_row(None, window.focus_widgets["a"])
            chat = window.chat
            turns = [{"role": "assistant", "text": "test" * 20, "atMs": 1700000000000 + i} for i in range(25)]
            calls.pop()[2]({"turns": turns, "older": "a"}, None)
            self.drain(.3)
            turn = chat.blocks.get_first_child().get_last_child()
            self.assertGreaterEqual(turn.get_width(), chat.get_width() * .85)
            self.assertEqual((turn.get_margin_start(), turn.get_margin_end(), turn.get_tooltip_text()), (12, 12, None))
            self.assertTrue(chat.older.has_css_class("chat-older"))
            adj = chat.adjustment
            adj.set_value(adj.get_upper() - adj.get_page_size() - 23)
            self.assertTrue(chat.pinned)
            turns += [{"role": "assistant", "text": "next"}]
            chat.fetch()
            calls.pop()[2]({"turns": turns, "older": "a"}, None)
            self.drain(.1)
            self.assertTrue(chat.at_end())
            # The viewport shows the value that resized() set inside the scroll's allocation.
            self.settle(window)
            feed = chat.scroll.get_child().get_child()
            self.assertEqual(feed.compute_point(chat.scroll, asb.Graphene.Point().init(0, 0))[1].y, feed.get_margin_top() - adj.get_value())
            adj.set_value(0)
            self.assertFalse(chat.pinned)
            self.assertFalse(calls)
            height = adj.get_upper()
            chat.older.emit("clicked")
            calls.pop()[2](None, "Failed")
            self.assertEqual(chat.older.get_label(), "Cannot load older turns. Tap to retry.")
            self.assertTrue(chat.older.has_css_class("chat-error"))
            chat.older.emit("clicked")
            self.assertFalse(chat.older.has_css_class("chat-error"))
            calls.pop()[2]({"turns": turns[:5]}, None)
            self.drain(.3)
            self.assertGreater(adj.get_value(), 0)
            self.assertAlmostEqual(adj.get_value(), adj.get_upper() - height, delta=1)

    CHAT_MARKDOWN = "\n".join([
        "# Release notes", "### Smaller heading", "Plain <b>tag</b> & <span>x</span> with **bold**, *italic*, ~~strike~~, `code`,",
        "[a site](https://example.test/a?b=1&c=2) and [a script](javascript:alert) <mailto:someone@example.test>.", "",
        "```python", *[f"print({n})  # a long line that needs the horizontal scroll to read in a narrow chat" for n in range(30)], "```",
        "- first item", "  - [x] a done task", "  - [ ] an open task", "1. numbered item", "",
        "> A quote with *style*", "> > and a nested quote", "", "---", "",
        "| Name | Count | State |", "|:--|--:|:-:|", "| alpha | 12 | ok |", "| beta | 3 | **slow** |"])

    def test_chat_markdown(self):
        row = self.card_row("a", remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=True)
        window = self.card_board([row])
        calls, opened = [], []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)), \
                patch.object(asb, "open_uri", lambda parent, url: opened.append(url)):
            window.open_row(None, window.focus_widgets["a"])
            chat = window.chat
            turns = [{"role": "assistant", "text": self.CHAT_MARKDOWN, "atMs": NOW},
                     {"role": "peer", "name": "user", "fromPhone": True, "text": "[Sent from the owner's phone (Pixel) through ASB.]\n**hi**", "atMs": NOW + 1}]
            calls.pop()[2]({"turns": turns}, None)
            self.drain(.3)
            turn = chat.blocks.get_first_child().get_last_child()
            self.assert_accessible_label(turn, chat.sender(turns[0]))
            blocks = board_children(turn.get_last_child())
            self.assertEqual(len(blocks), 8)
            heading, small, paragraph, code, items, quote, rule, table = blocks
            self.assertEqual((heading.get_text(), heading.get_accessible_role()), ("Release notes", asb.Gtk.AccessibleRole.HEADING))
            self.assertTrue(heading.has_css_class("chat-h1") and small.has_css_class("chat-h3"))
            # Turn text is escaped: tags and entities show as text, and only an http(s) link has a link tag.
            self.assertTrue(paragraph.get_text().startswith("Plain <b>tag</b> & <span>x</span> with bold, italic, strike, code,"))
            self.assertIn("&lt;b&gt;tag&lt;/b&gt; &amp; &lt;span&gt;", paragraph.get_label())
            self.assertEqual(re.findall(r'<a href="([^"]*)"', paragraph.get_label()), ["https://example.test/a?b=1&amp;c=2"])
            self.assertTrue(paragraph.get_selectable())
            self.assertEqual(asb.md_markup("a\0b <x>", "#000000"), "a\ufffdb &lt;x&gt;")
            self.assertTrue(paragraph.emit("activate-link", "https://example.test/a?b=1&c=2"))
            self.assertTrue(paragraph.emit("activate-link", "javascript:alert"))
            self.assertEqual(opened, ["https://example.test/a?b=1&c=2"])
            self.assertEqual([item.get_first_child().get_text() for item in board_children(items)], ["-", "☑", "☐", "1."])
            self.assertEqual([item.get_margin_start() for item in board_children(items)], [0, 16, 16, 0])
            self.assertEqual(items.get_last_child().get_last_child().get_text(), "numbered item")
            self.assertTrue(quote.get_first_child().has_css_class("chat-quote-bar"))
            self.assertIsInstance(rule, asb.Gtk.Separator)
            grid = table.get_child().get_child()
            self.assertEqual([grid.get_child_at(column, 0).get_text() for column in range(3)], ["Name", "Count", "State"])
            self.assertEqual([grid.get_child_at(column, 4).get_text() for column in range(3)], ["beta", "3", "slow"])
            self.assertEqual(grid.get_child_at(1, 2).get_xalign(), 1)
            self.assertTrue(grid.get_child_at(0, 3).has_css_class("chat-table-faint"))
            # The phone turn drops its first line.
            mine = chat.blocks.get_last_child().get_last_child()
            self.assertEqual(mine.get_last_child().get_first_child().get_text(), "hi")
            # A tall code block folds to 10 lines; its fold state stays when the turn is built again.
            code_text, toggle = code.get_first_child().get_child().get_child(), code.get_last_child()
            self.assertEqual((code_text.get_text().count("\n"), toggle.get_label()), (9, "Show all 30 lines"))
            self.assertEqual(code_text.get_selectable(), True)
            toggle.emit("clicked")
            self.assertEqual((code_text.get_text().count("\n"), toggle.get_label()), (29, "Show fewer lines"))
            # A poll with no change does no widget work.
            chat.fetch()
            with patch.object(chat, "markdown", side_effect=AssertionError):
                calls.pop()[2]({"turns": turns}, None)
            chat.restyle()
            self.drain(.3)
            code = (board_children(chat.blocks.get_first_child().get_last_child().get_last_child()))[3]
            self.assertEqual((code.get_first_child().get_child().get_child().get_text().count("\n"), code.get_last_child().get_label()),
                             (29, "Show fewer lines"))
            window.set_default_size(900, 700); self.settle(window); window.check_geometry(); self.drain(.2)
        self.assertEqual(GTK_WARNINGS, [])

    def test_remote_chat(self):
        rows = [self.card_row(key, remote=True, machineName="Studio", canOpen=False, chat=True, canMessage=key == "a")
                for key in ("a", "b")]
        window = self.card_board(rows)
        calls = []
        with patch.object(asb, "request_async", lambda *args: calls.append(args)):
            def reply(result=None, error=None):
                calls.pop(0)[2](result, error)
                self.drain(.08)
            def update(stamp):
                window.apply_dashboard({**window.dashboard, "threads": [{**rows[0], "updatedAtMs": stamp}, rows[1]]}, None)
            update(NOW)
            self.assertFalse(calls)
            window.row_no_open_click(SimpleNamespace(get_widget=lambda: window.focus_widgets["a"]), 1, 0, 0, "a")
            chat = window.chat
            self.assertEqual(calls[0][1], "/api/threads/a/chat?tools=1")
            turns = [{"role": "user", "text": "hello"}, {"role": "peer", "name": "user", "fromPhone": True, "text": "[Sent from the owner's phone (Pixel) through ASB.]\nhello"},
                     {"role": "tool", "state": "failed"}, {"role": "tool", "state": "done"}, {"role": "peer", "name": "test", "text": "reply"}]
            reply({"turns": turns, "older": "abc+"})
            self.assertFalse(window.toast_overlay.get_sensitive())
            first_block = chat.blocks.get_first_child()
            mine = first_block.get_next_sibling().get_last_child()
            self.assertEqual(first_block.get_first_child(), first_block.get_last_child())
            self.assertEqual(first_block.get_last_child().get_first_child().get_text(), "You")
            # The phone turn: "You" without the header line, full width with the accent rule, no bubble.
            self.assertEqual(mine.get_first_child().get_text(), "You")
            self.assertTrue(mine.get_first_child().has_css_class("chat-you"))
            self.assertEqual(mine.get_last_child().get_first_child().get_text(), "hello")
            self.assertEqual((mine.get_halign(), mine.get_margin_start(), mine.get_margin_end()), (asb.Gtk.Align.FILL, 6, 12))
            self.assertTrue(mine.has_css_class("chat-yours"))
            self.assertFalse(mine.has_css_class("chat-bubble"))
            self.assert_accessible_label(mine, "You")
            divider = first_block.get_next_sibling().get_first_child()
            self.assertIsInstance(divider, asb.Gtk.Separator)
            self.assertEqual((divider.get_margin_start(), divider.get_margin_end(), divider.get_margin_top(), divider.get_margin_bottom()),
                             (12, 12, 6, 10))
            self.assertEqual(chat.blocks.get_spacing(), 10)
            self.assertFalse(chat.status.get_visible())
            self.assertTrue(chat.send_button.get_sensitive())
            self.assertEqual(chat.send_button.get_tooltip_text(), "Write a message first")
            self.assertEqual(asb.chat_run_label(chat.thread_entries[2]), "2 tool calls, 1 failed")
            peer = chat.blocks.get_last_child().get_last_child()
            self.assertEqual(peer.get_first_child().get_text(), "Peer · test")
            self.assertTrue(peer.get_first_child().has_css_class("chat-peer"))
            self.assertFalse(peer.has_css_class("chat-yours"))
            self.assertEqual((peer.get_margin_start(), peer.get_margin_end()), (12, 12))
            window.set_default_size(900, 550); self.settle(window); window.check_geometry(); self.drain(.1)
            self.assertEqual(chat.get_allocated_width(), 360)
            self.assertTrue(window.toast_overlay.get_sensitive())
            update(NOW)
            self.assertFalse(calls)
            first = chat.blocks.get_first_child()
            update(NOW + 1)
            reply({"turns": turns + [{"role": "assistant", "text": "ok"}], "older": "abc+"})
            self.assertIs(chat.blocks.get_first_child(), first)
            chat.older.emit("clicked")
            self.assertTrue(calls[0][1].endswith("&before=abc%2B"))
            reply({"turns": [{"role": "assistant", "text": "first"}]})
            self.assertFalse(chat.older.get_visible())
            chat.buffer.set_text("a" * 20001)
            self.assertEqual(chat.buffer.get_char_count(), 20000)
            self.assertTrue(chat.cut_note.get_visible())
            self.assertEqual(chat.limit_note.get_text(), "Shorten to 12,000 characters to send.")
            self.assertFalse(chat.send_button.get_sensitive())
            chat.buffer.set_text("text\nmore")
            self.assertFalse(chat.entry_key(None, asb.Gdk.KEY_Return, 0, asb.Gdk.ModifierType.SHIFT_MASK))
            self.assertTrue(chat.entry_key(None, asb.Gdk.KEY_Return, 0, 0))
            self.assertEqual(chat.status.get_text(), "Sending")
            self.assertFalse(chat.send_button.get_sensitive())
            message = calls[0][5]
            self.assertRegex(message["messageId"], "^[0-9a-f]{32}$")
            reply(error="Not confirmed. Try again: the session gets it only once.")
            self.assertEqual(chat.status.get_text(), "Not confirmed. Try again: the session gets it only once.")
            reply({"turns": turns})
            self.assertEqual(chat.retry_button.get_label(), "Send again")
            chat.retry_button.emit("clicked")
            self.assertEqual(calls[0][5], message)
            reply({"sent": True})
            self.assertEqual(chat.status.get_text(), "Sent.")
            self.assertEqual(chat.buffer.props.text, "")
            window.open_row(None, window.focus_widgets["b"])
            self.assertFalse(window.chat.entry.get_sensitive())
            self.assertFalse(window.chat.composer.get_visible())
            self.assertEqual(window.chat.footer_note.get_text(), "This session cannot get messages.")
            reply(error="stale")
            self.assertFalse(window.chat.error.get_visible())
            reply(error=asb.CHAT_NONE)
            self.assertEqual(window.chat.error.get_text(), asb.CHAT_NONE)
            window.search.set_text("summer")
            escape = lambda: window.window_key(None, asb.Gdk.KEY_Escape, 0, 0)
            self.assertTrue(escape())
            self.assertIsNone(window.chat)
            self.assertEqual(window.search.get_text(), "summer")
            self.assertTrue(escape())
            self.assertEqual(window.search.get_text(), "")
            update(NOW + 2)
            chat.tick()
            self.assertFalse(calls)

    def test_no_open_toast_says_why_a_card_does_not_open_and_offers_show_messages(self):
        asb.gi.require_version("GdkX11", "4.0")
        from gi.repository import GdkX11
        def row(identity, **extra):
            return self.card_row(identity, **{"title": "Check the " + identity, "canOpen": False, **extra})
        rows = [row("remote", remote=True, machineName="studio", surface="app"), row("nameless", remote=True, surface="cli"),
                row("cli", surface="cli", provider="claude-desktop-code", providerLabel="Claude Code CLI"),
                row("opencode", provider="opencode", providerLabel="OpenCode"), row("other"), self.card_row("opens")]
        titles = {"remote": "Runs on studio. Open it on studio.", "nameless": "Runs on another machine. Open it on another machine.",
                  "cli": "Runs in a terminal. ASB does not open CLI sessions.", "opencode": "ASB cannot open OpenCode sessions. Open it in OpenCode.",
                  "other": "ASB cannot open this session. Open it in Codex."}
        window = self.card_board(rows)
        requests, activity = [], []
        for target, name, value in ((asb, "request_async", lambda *args: requests.append(args)),
                                    (self.application, "show_activity", lambda *args, **kwargs: activity.append((args, kwargs)))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window.set_default_size(1400, 600); window.check_geometry(); self.settle(window)
        for card in window.focus_widgets.values():
            window.ensure_card_controls(card)
        self.settle(window)
        def xdo(*args):
            return subprocess.run(["xdotool", *map(str, args)], check=True, capture_output=True, text=True).stdout
        x, y = (line.split("=")[1] for line in xdo("getmouselocation", "--shell").splitlines()[:2])
        self.addCleanup(xdo, "mousemove", x, y)
        xid = GdkX11.X11Surface.get_xid(window.get_surface())
        def click(widget, button=1):
            found, bounds = widget.compute_bounds(window)
            self.assertTrue(found)
            left, top = window.get_surface_transform()
            xdo("mousemove", "--window", xid, int(bounds.origin.x + bounds.size.width / 2 + left), int(bounds.origin.y + bounds.size.height / 2 + top))
            self.drain(.3)
            xdo("click", button)
            self.drain(.4)
        dismissed = []
        def toast(identity):
            shown = window.no_open_toast
            self.assertIsNotNone(shown)
            self.assertEqual((shown.get_custom_title().get_label(), shown.get_button_label(), shown.get_timeout()), (titles[identity], "Show messages", 4))
            shown.connect("dismissed", lambda item: dismissed.append(item))
            return shown
        for identity in titles:
            with self.subTest(identity=identity):
                card = window.focus_widgets[identity]
                self.assertFalse(card.get_activatable())
                # A card that cannot open has no number key (Ctrl+1 to Ctrl+9 number only cards that open).
                window.update_number_keys()
                self.assertNotIn(identity, window.number_keys)
                def key(keyval):
                    card.grab_focus(); self.drain(.1)
                    return window.row_key(None, keyval, 0, 0, identity)
                triggers = [("click", lambda: click(card.asb_title_label)), ("enter", lambda: key(asb.Gdk.KEY_Return)),
                            ("space", lambda: key(asb.Gdk.KEY_space)), ("keypad enter", lambda: key(asb.Gdk.KEY_KP_Enter))]
                previous = None
                for name, trigger in triggers:
                    del requests[:]
                    trigger(); self.drain(.1)
                    shown = toast(identity)
                    # A new toast first dismisses the shown one, so toasts never queue.
                    self.assertIsNot(shown, previous, name)
                    if previous is not None:
                        self.assertIn(previous, dismissed, name)
                    previous = shown
                    self.assertEqual((requests, window.opening), ([], set()), name)
                # Show messages opens Messages for that session, as the row panel row does.
                del activity[:]
                shown.emit("button-clicked")
                self.assertEqual(activity, [(("messages",), {"seat": identity, "title": "Check the " + identity})])
                shown.dismiss()
                self.drain_until(lambda: window.no_open_toast is None)
        # A card button, a right-click (the row panel), and a card with an action in flight show no toast.
        card = window.focus_widgets["cli"]
        del requests[:]
        click(card.asb_pin_button)
        self.assertEqual([request[1] for request in requests], ["/api/threads/cli/pin"])
        requests[-1][2](None, "Cannot change this session."); self.drain(.3)
        self.assertIsNone(window.no_open_toast)
        click(card.asb_title_label, 3); self.drain(.3)
        self.assertTrue(window.context_menu and window.context_menu.get_visible())
        self.assertIsNone(window.no_open_toast)
        window.context_menu.popdown(); self.drain(.3)
        window.session_actions.add("cli")
        click(card.asb_title_label)
        self.assertIsNone(window.no_open_toast)
        window.session_actions.discard("cli")
        # A card that opens still opens and shows no toast.
        del requests[:]
        click(window.focus_widgets["opens"].asb_title_label)
        self.assertEqual([request[1] for request in requests], ["/api/threads/opens/open"])
        self.assertIsNone(window.no_open_toast)
        requests[-1][2]({"opened": True}, None); self.drain(.2)

    def test_no_open_toast_escape_keeps_board_state_and_popovers_keep_the_toast(self):
        asb.gi.require_version("GdkX11", "4.0")
        from gi.repository import GdkX11
        row = self.card_row("cli", canOpen=False, surface="cli")
        window = self.card_board([row])
        xid = GdkX11.X11Surface.get_xid(window.get_surface())
        def escape():
            subprocess.run(["xdotool", "windowfocus", str(xid), "key", "Escape"], check=True, capture_output=True)
            self.drain(.15)
        card = window.card_for("cli")
        for target in (None, card, card.asb_pin_button, window.search_button, window.drawer_only):
            window.search.set_text("release"); self.settle(window)
            window.set_focus(target)
            window.restore_card_controls(card)
            window.show_no_open_toast(row); self.drain(.15)
            escape()
            self.assertIsNone(window.no_open_toast)
            self.assertEqual(window.search.get_text(), "release")
            self.assertFalse(window.card_dismissed(card))
            escape()
            self.assertEqual(window.search.get_text(), "")
        window.set_focus_visible(True)
        card.grab_focus()
        window.show_no_open_toast(row); self.drain(.15)
        escape()
        self.assertFalse(window.card_dismissed(card))
        escape()
        self.assertTrue(window.card_dismissed(card))
        window.restore_card_controls(card)
        window.show_context(card); self.drain(.15)
        window.show_no_open_toast(row); self.drain(.15)
        shown = window.no_open_toast
        escape()
        self.assertFalse(window.context_menu and window.context_menu.get_visible())
        self.assertIs(window.no_open_toast, shown)
        window.search.set_text("release"); window.search.grab_focus(); self.drain(.1)
        escape()
        self.assertEqual(window.search.get_text(), "")
        self.assertIs(window.no_open_toast, shown)
        window.open_filters_popover(); self.drain(.15)
        escape()
        self.assertFalse(window.filter_popover and window.filter_popover.get_visible())
        self.assertIs(window.no_open_toast, shown)
        window.menu_button.popup(); self.drain(.15)
        escape()
        self.assertFalse(window.menu_button.get_popover().get_visible())
        self.assertIs(window.no_open_toast, shown)
        window.open_preferences(); self.drain(.15)
        preferences = window.preferences_window
        self.assertTrue(preferences.window_key(None, asb.Gdk.KEY_Escape, 0, 0)); self.drain(.1)
        self.assertIs(window.no_open_toast, shown)

    def test_opencode_open_chips_and_panel(self):
        rune = {"provider": "opencode", "providerLabel": "OpenCode", "opensInRune": True}
        window = self.card_board([self.card_row("choice", openChoice=True, **rune), self.card_row("live", inRune=True, **rune)])
        card = window.card_for("choice")
        self.assertFalse(hasattr(window.card_for("live"), "asb_open_chips"))
        chips = card.asb_open_chips
        window.set_row_hover(card, False)
        self.assertFalse(chips.get_visible())
        self.assertTrue(card.asb_age_label.get_visible())
        window.set_row_hover(card, True)
        self.assertTrue(chips.get_visible())
        self.assertFalse(card.asb_age_label.get_visible())
        for via, button, label, tip in (("cli", chips.get_first_child(), "CLI", "Open on the CLI"),
                                        ("rune", chips.get_last_child(), "App", "Open in the OpenCode app")):
            self.assertEqual(button.get_child().get_last_child().get_label(), label)
            self.assertEqual(button.get_tooltip_text(), tip)
            self.assert_accessible_label(button, tip)
            with patch.object(asb, "request_async") as request:
                button.emit("clicked")
                request.assert_called_once()
                args = request.call_args.args
                self.assertEqual((args[1], args[4], json.loads(args[5])), ("/api/threads/choice/open", "POST", {"via": via}))
                args[2]({}, None)
        window.set_row_hover(card, False)
        window.set_focus(card); window.set_focus_visible(True); window.key_focus_changed()
        self.assertTrue(chips.get_visible())
        self.assertFalse(card.asb_age_label.get_visible())
        for view in (1, 0):
            window.view_filter.set_selected(view); self.drain(.3)
            if view == 0:
                self.assertFalse(hasattr(window.card_for("choice"), "asb_open_chips"))
            for identity in ("choice", "live"):
                window.show_context(window.card_for(identity)); self.drain(.2)
                panel = window.context_menu
                self.assertEqual(panel.asb_cli.get_visible(), identity == "choice")
                self.assertEqual(panel.asb_cli.asb_label.get_label(), "Open on the CLI")
                self.assertEqual(panel.asb_cli.asb_caption.get_label(), "Starts it in kitty.")
                if identity == "live":
                    self.assertEqual(panel.asb_open.asb_caption.get_label(), "Open in Rune now.")
                else:
                    self.assertIs(panel.asb_open.get_next_sibling(), panel.asb_cli)
                    with patch.object(window, "open_row") as opened:
                        panel.asb_cli.emit("clicked")
                        opened.assert_called_once_with(None, window.card_for(identity), "cli")
                panel.popdown(); self.drain(.1)

    def test_opencode_rune_row_opens_in_rune_with_its_panel_label_and_caption(self):
        rune = {"provider": "opencode", "providerLabel": "OpenCode", "opensInRune": True}
        rows = [self.card_row("rune", **rune), self.card_row("kitty", **{**rune, "opensInKitty": True}),
                self.card_row("question", inRune=True, questionPending=True, state="waiting", **rune)]
        window = self.card_board(rows)
        for identity, caption in (("rune", "Opens in the OpenCode app."), ("kitty", "Opens in kitty."), ("question", "Waits for your answer.")):
            with self.subTest(row=identity):
                card = window.card_for(identity)
                self.assertTrue(card.get_activatable())
                window.show_context(card); self.drain(.2)
                button = window.context_menu.asb_open
                self.assertEqual(button.asb_label.get_label(), "Open in the OpenCode app")
                self.assertEqual(button.asb_caption.get_label(), caption)
                self.assertTrue(button.get_sensitive())
                self.assertFalse(button.has_css_class("asb-panel-where"))
                window.context_menu.popdown(); self.drain(.1)
        self.assertEqual(asb.tooltip_model({**rows[0]}, NOW, "/home/test")["flags"], "Opens in the OpenCode app.")

    def test_agy_question_caption_shows_why_it_cannot_answer(self):
        agy = {"provider": "antigravity", "providerLabel": "Antigravity CLI", "surface": "cli", "canFocus": True,
               "questionPending": True, "state": "waiting"}
        no_form = "agy shows no answer form. Answer or press Esc in the agy window on the PC."
        window = self.card_board([self.card_row("question", **agy), self.card_row("no-form", questionUnavailable=no_form, **agy)])
        for identity, caption in (("question", "Waits for your answer."), ("no-form", no_form)):
            with self.subTest(row=identity):
                window.show_context(window.card_for(identity)); self.drain(.2)
                self.assertEqual(window.context_menu.asb_open.asb_caption.get_label(), caption)
                window.context_menu.popdown(); self.drain(.1)

    def test_cli_panel_open_resumes_in_kitty(self):
        window = self.card_board([self.card_row("cli", surface="cli", canOpen=False, canResume=True)])
        card = window.card_for("cli")
        self.assertTrue(card.get_activatable())
        window.show_context(card); self.drain(.2)
        button = window.context_menu.asb_open
        self.assertTrue(button.get_sensitive())
        self.assertEqual(button.asb_label.get_label(), "Resume in kitty")
        self.assertEqual(button.asb_caption.get_label(), "CLI session. Resumes in a new kitty window.")
        with patch.object(asb, "request_async") as request:
            button.emit("clicked")
            request.assert_called_once()
            args = request.call_args.args
            self.assertEqual((args[1], args[4], json.loads(args[5])), ("/api/threads/cli/open", "POST", {"via": "resume"}))
            args[2]({}, None)

    def test_focusable_agy_row_opens_and_says_it_opens_its_kitty_window(self):
        agy = {"provider": "antigravity", "providerLabel": "Antigravity CLI", "surface": "cli"}
        rows = [self.card_row("focus", canFocus=True, **agy), self.card_row("plain", canOpen=False, **agy)]
        window = self.card_board(rows)
        expected = {"focus": ("Open in Antigravity CLI", "CLI session. Opens its kitty window.", True, False),
                    "plain": ("Runs in a terminal", "ASB does not open CLI sessions.", False, True)}
        for identity, (text, caption, sensitive, where) in expected.items():
            with self.subTest(row=identity):
                card = window.card_for(identity)
                self.assertEqual(card.get_activatable(), sensitive)
                self.assertEqual(card.asb_accessible_label.endswith(" CLI session. Opens its kitty window."), sensitive)
                self.assertEqual(card.asb_accessible_label.endswith(" CLI session. View only."), not sensitive)
                window.show_context(card); self.drain(.2)
                button = window.context_menu.asb_open
                self.assertEqual((button.asb_label.get_label(), button.asb_caption.get_label()), (text, caption))
                self.assertEqual((button.get_sensitive(), button.has_css_class("asb-panel-where")), (sensitive, where))
                window.context_menu.popdown(); self.drain(.1)

        # The card marks do not change (test_opencode_card_mark_uses_sixty_percent_with_floor_in_both_views).

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real clicks need xdotool and DISPLAY=:9 or :10")
    def test_row_panel_real_click_on_the_mute_tag_shows_the_times_and_a_pick_mutes(self):
        window = self.mute_wheel_board()
        window.session_action = Mock()
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        def open_times():
            window.show_context(window.focus_widgets["read"], 20, 20); self.drain(.4)
            panel = window.context_menu
            # The tag slides away under a still pointer; the panel stays open and nothing mutes.
            self.held_popover_click(window, panel.asb_mute_tag)
            window.session_action.assert_not_called()
            self.assertTrue(panel.get_visible())
            self.assertEqual(panel.asb_pages.get_visible_child_name(), "times")
            return panel
        # Enter and Space pick a time: it is saved, the session mutes for it, and the panel closes.
        for key, choice in (("Return", "1h"), ("space", "8h")):
            panel = open_times()
            subprocess.run(["xdotool", "key", "Down", key], check=True); self.drain(.4)
            window.session_action.assert_called_once_with("read", "mute", asb.mute_body(choice))
            self.assertEqual((window.mute_for, panel.get_visible()), (choice, False))
            window.session_action.reset_mock()
        # Escape first goes back with no change, then closes the main page.
        panel = open_times()
        subprocess.run(["xdotool", "key", "Escape"], check=True); self.drain(.4)
        self.assertEqual((window.mute_for, panel.asb_pages.get_visible_child_name()), ("8h", "main"))
        self.assertTrue(panel.get_visible())
        subprocess.run(["xdotool", "key", "Escape"], check=True); self.drain(.3)
        self.assertFalse(panel.get_visible())
        window.session_action.assert_not_called()
        # A held click on a time row and a quick click mute for it.
        for held, choice in ((True, "1d"), (False, "30m")):
            panel = open_times()
            if held:
                self.held_popover_click(window, panel.asb_times[choice])
            else:
                button = panel.asb_times[choice]
                found, point = button.compute_point(window, asb.Graphene.Point().init(button.get_width() / 2, button.get_height() / 2))
                left, top = window.get_surface_transform()
                subprocess.run(["xdotool", "mousemove", "--window", str(window.get_surface().get_xid()),
                                str(round(point.x + left)), str(round(point.y + top)), "click", "1"], check=True)
                self.drain(.4)
            window.session_action.assert_called_once_with("read", "mute", asb.mute_body(choice))
            self.assertEqual((window.mute_for, panel.get_visible()), (choice, False))
            window.session_action.reset_mock()
            self.drain(asb.Gtk.Settings.get_default().get_property("gtk-double-click-time") / 1000)

    def test_drawer_panel_wheel_tag_and_pick(self):
        window = self.mute_wheel_board()
        window.session_action = Mock()
        card = window.focus_widgets["unread"]
        window.show_context(card, 100, 10); self.drain(.4)
        panel = window.context_menu
        button = panel.asb_actions["drawer"]
        self.assertEqual(len(panel.asb_drawer_dots), 4)
        zoom = next(c for c in panel.observe_controllers() if isinstance(c, asb.Gtk.EventControllerScroll))
        with patch.object(zoom, "get_current_event_state", return_value=asb.Gdk.ModifierType.CONTROL_MASK), \
                patch.object(window, "set_board_zoom") as change:
            self.assertTrue(zoom.emit("scroll", 0, -1))
            change.assert_called_once()
        self.assertEqual(window.drawer_for, "always")
        wheel = next(c for c in button.observe_controllers() if isinstance(c, asb.Gtk.EventControllerScroll))
        for _ in range(2):
            wheel.emit("scroll", 0, -1)
        self.assertEqual(asb.read_layout(window.layout_path)["drawerFor"], "8h")
        self.assertEqual(panel.asb_drawer_words.get_visible_child_name(), "8h")
        for part in (button, panel.asb_drawer_tag):
            self.assertEqual(part.get_tooltip_text(), "Put in drawer for 8 hours")
        button.emit("clicked")
        window.session_action.assert_called_once_with("unread", "drawer-in", {"durationMs": 28800000})
        window.session_action.reset_mock()
        main = panel.asb_pages.get_child_by_name("main")
        gesture = next(c for c in main.observe_controllers() if isinstance(c, asb.Gtk.GestureClick))
        tag = panel.asb_drawer_tag
        found, point = tag.compute_point(main, asb.Graphene.Point().init(tag.get_width() / 2, tag.get_height() / 2))
        self.assertTrue(found)
        gesture.emit("pressed", 1, point.x, point.y)
        gesture.emit("released", 1, point.x, point.y); self.drain(.4)
        self.assertEqual(panel.asb_pages.get_visible_child_name(), "times")
        self.assert_accessible_label(panel.asb_times_back, "Back to Put in drawer")
        self.assert_accessible_label(panel.asb_time_group, "Drawer time")
        self.assertEqual([choice for choice, row in panel.asb_times.items() if row.get_visible()], list(asb.DRAWER_CHOICES))
        self.assertTrue(panel.asb_times["8h"].asb_icon.has_css_class("asb-radio-on"))
        for choice in asb.DRAWER_CHOICES:
            row = panel.asb_times[choice]
            self.assertEqual(row.get_accessible_role(), asb.Gtk.AccessibleRole.RADIO)
            self.assertEqual(row.asb_label.get_label(), asb.DRAWER_WORDS[choice])
            self.assertEqual(bool(row.asb_end.get_label()), choice != "always")
        panel.asb_times["1h"].emit("clicked"); self.drain(.3)
        window.session_action.assert_called_once_with("unread", "drawer-in", {"durationMs": 3600000})
        self.assertEqual(asb.read_layout(window.layout_path)["drawerFor"], "1h")
        self.assertFalse(panel.get_visible())

    def test_drawer_corner_wheel_click_and_alt_d(self):
        window = self.mute_wheel_board()
        window.session_action = Mock()
        card = window.focus_widgets["unread"]
        window.set_row_hover(card, True)
        button = card.asb_drawer_button
        window.copy_button_enter(SimpleNamespace(get_widget=lambda: button), 0, 0); self.drain(.6)
        self.assertTrue(button.asb_tag_shown)
        window.scroll_horizontal(None, 0, -1); self.drain(.3)
        self.assertEqual(card.asb_drawer_words.get_visible_child_name(), "1d")
        button.emit("clicked")
        window.session_action.assert_called_once_with("unread", "drawer-in", {"durationMs": 86400000})
        window.session_action.reset_mock()
        window.card_key(asb.Gdk.KEY_d, asb.CARD_KEY_ALT, "unread")
        window.session_action.assert_called_once_with("unread", "drawer-in", {"durationMs": 86400000})

    def test_drawer_card_clock_and_take_out_caption(self):
        now = int(time.time() * 1000)
        window = self.mute_wheel_board(threads=[{"id": "stored", "title": "Review the invoice", "projectName": "web-app",
                                               "provider": "codex", "state": "idle", "updatedAtMs": now, "drawer": True,
                                               "drawerUntilMs": now + 432 * 60000}])
        for view in (1, 0):
            window.view_filter.set_selected(view); self.drain(.3)
            card = window.focus_widgets["stored"]
            card.asb_thread.update(muted=True, mutedUntilMs=now + 3600000, drawerUntilMs=now + 432 * 60000)
            window.update_row_text(card, now)
            self.assertIs(card.asb_mute_box.get_next_sibling(), card.asb_drawer_box)
            self.assertEqual(card.asb_drawer_time.get_label(), "7h12m")
            window.update_row_text(card, now + 60000)
            self.assertEqual(card.asb_drawer_time.get_label(), "7h11m")
            card.asb_thread.update(drawerUntilMs=0)
            window.update_row_text(card, now)
            self.assertTrue(card.asb_drawer_box.get_visible())
            self.assertFalse(card.asb_drawer_time.get_visible())
        window.show_context(card, 100, 10); self.drain(.4)
        panel = window.context_menu
        self.assertFalse(panel.asb_drawer_tag.get_visible())
        self.assertEqual(panel.asb_actions["drawer"].asb_caption.get_label(), "Until you take it out")
        card.asb_thread.update(drawerUntilMs=now + 3600000)
        window.sync_row_panel()
        self.assertEqual(panel.asb_actions["drawer"].asb_caption.get_label(), asb.drawer_caption_text(card.asb_thread, now))

    def test_row_panel_mute_tag_opens_a_list_of_times(self):
        window = self.mute_wheel_board()
        window.session_action = Mock()
        window.change_mute_for("1h")
        card = window.focus_widgets["read"]
        keys = lambda panel: SimpleNamespace(get_widget=lambda: panel)
        def header(panel):
            found, point = panel.asb_title.compute_point(window, asb.Graphene.Point().init(0, 0))
            self.assertTrue(found)
            return round(point.x), round(point.y)
        def bottom_padding(panel, row):
            content = panel.get_child().get_parent().compute_bounds(panel)[1]
            bottom = row.compute_bounds(panel)[1]
            return round(content.origin.y + content.size.height - bottom.origin.y - bottom.size.height)
        def open_list(panel):
            # The main page claims a press on the tag in the capture phase, before the Mute button.
            main = panel.asb_pages.get_child_by_name("main")
            gesture = next(controller for controller in main.observe_controllers() if isinstance(controller, asb.Gtk.GestureClick))
            self.assertEqual(gesture.get_propagation_phase(), asb.Gtk.PropagationPhase.CAPTURE)
            label = panel.asb_actions["mute"].asb_label
            for widget, claimed in ((label, False), (panel.asb_mute_tag, True)):
                found, point = widget.compute_point(main, asb.Graphene.Point().init(widget.get_width() / 2, widget.get_height() / 2))
                self.assertTrue(found)
                with patch.object(gesture, "set_state") as state:
                    window.panel_tag_pressed(gesture, 1, point.x, point.y)
                state.assert_called_once_with(asb.Gtk.EventSequenceState.CLAIMED if claimed else asb.Gtk.EventSequenceState.DENIED)
            gesture.emit("released", 1, point.x, point.y)
            self.drain(.4)
        found, top = card.compute_point(window, asb.Graphene.Point().init(0, 0))
        self.assertTrue(found)
        settings = asb.Gtk.Settings.get_default()
        for side, y in (("bottom", 20), ("top", window.get_height() - 30)):
            with self.subTest(side=side):
                window.show_context(card, card.get_width() / 2, y - top.y); self.drain(.4)
                panel = window.context_menu
                self.assertEqual(panel.get_position(), asb.Gtk.PositionType.TOP if side == "top" else asb.Gtk.PositionType.BOTTOM)
                self.assertFalse(panel.asb_pages.get_vhomogeneous())
                mute = panel.asb_actions["mute"]
                self.assertEqual(mute.get_tooltip_text(), "Click the time to choose it. Scroll or press Left and Right to change it.")
                self.assertEqual(panel.asb_mute_tag.get_tooltip_text(), "Choose how long to mute")
                before, height = header(panel), panel.get_child().get_height()
                padding = bottom_padding(panel, panel.asb_copies["name"])
                open_list(panel)
                window.session_action.assert_not_called()
                self.assertEqual(panel.asb_pages.get_visible_child_name(), "times")
                self.assertEqual(header(panel), before)
                # Both placements fit the shorter time list, with no band under Always.
                self.assertLess(panel.get_child().get_height(), height)
                self.assertEqual(bottom_padding(panel, panel.asb_times["always"]), padding)
                print("panel geometry", side, "title", before[1], header(panel)[1], "padding", padding,
                      bottom_padding(panel, panel.asb_times["always"]), "height", height, panel.get_child().get_height())
                self.assertEqual(panel.asb_pages.get_height(), panel.asb_pages.get_child_by_name("times").get_height())
                # A back row, a separator, then five 30 px radio rows in MUTE_CHOICES order, with the current time checked.
                times = panel.asb_pages.get_child_by_name("times")
                children = board_children(times)
                self.assertIs(children[0], panel.asb_times_back)
                self.assertIsInstance(children[1], asb.Gtk.Separator)
                self.assertEqual(children[2:], [panel.asb_time_group])
                self.assertEqual(board_children(panel.asb_time_group), [panel.asb_times[choice] for choice in asb.MUTE_CHOICES])
                self.assertEqual(panel.asb_time_group.get_accessible_role(), asb.Gtk.AccessibleRole.RADIO_GROUP)
                self.assert_accessible_label(panel.asb_time_group, "Mute time")
                self.assert_accessible_label(panel.asb_times_back, "Back to Mute")
                self.assertEqual((icon_name(panel.asb_times_back.asb_icon), panel.asb_times_back.asb_label.get_label(),
                                  panel.asb_times_back.get_height()), ("go-previous-symbolic", "Mute", 30))
                for choice, button in panel.asb_times.items():
                    self.assertEqual((button.asb_label.get_label(), button.get_height(), button.get_accessible_role()),
                                     (asb.MUTE_WORDS[choice], 30, asb.Gtk.AccessibleRole.RADIO))
                    self.assertEqual(button.asb_icon.has_css_class("asb-radio-on"), choice == "1h")
                    # The row end says when a mute for this time would end, also as the accessible description.
                    end = asb.mute_end_text(choice, time.time() * 1000)
                    self.assertEqual(button.asb_end.get_label(), end)
                    self.assertTrue(button.asb_end.has_css_class("asb-panel-caption") and button.asb_end.has_css_class("asb-panel-key"))
                    self.assert_accessible_label(button, end, asb.Gtk.AccessibleProperty.DESCRIPTION)
                    self.assert_accessible_label(button, asb.MUTE_WORDS[choice])
                    self.assertEqual(button.asb_label.get_ellipsize(), asb.Pango.EllipsizeMode.END)
                    self.assertFalse(button.asb_label.get_layout().is_ellipsized(), choice)
                    found, bounds = button.asb_icon.compute_bounds(button)
                    self.assertEqual((found, bounds.size.width, bounds.size.height), (True, 14, 14))
                    error = self.gtk_state(self.capsule_pointer(button.__gpointer__, None), int(asb.Gtk.AccessibleState.CHECKED),
                                           ctypes.c_int(choice == "1h"))
                    self.assertFalse(error, choice)
                self.assertIs(window.get_focus(), panel.asb_times["1h"])
                # Up and Down move in the list.
                self.assertTrue(window.panel_key(keys(panel), asb.Gdk.KEY_Down, 0, asb.Gdk.ModifierType(0)))
                self.assertIs(window.get_focus(), panel.asb_times["8h"])
                self.assertTrue(window.panel_key(keys(panel), asb.Gdk.KEY_Up, 0, asb.Gdk.ModifierType(0)))
                self.assertIs(window.get_focus(), panel.asb_times["1h"])
                # The back row and Escape go back with no change and do not mute; Escape on the main page is left to the popover, which closes.
                panel.asb_times_back.emit("clicked"); self.drain(.4)
                self.assertEqual((window.mute_for, panel.asb_pages.get_visible_child_name(), window.get_focus()), ("1h", "main", mute))
                self.assertEqual(header(panel), before)
                self.assertEqual(bottom_padding(panel, panel.asb_copies["name"]), padding)
                print("panel return", side, "title", header(panel)[1], "padding", bottom_padding(panel, panel.asb_copies["name"]))
                open_list(panel)
                self.assertIs(window.get_focus(), panel.asb_times["1h"])
                self.assertTrue(window.panel_key(keys(panel), asb.Gdk.KEY_Escape, 0, asb.Gdk.ModifierType(0)))
                self.drain(.4)
                self.assertEqual((window.mute_for, panel.asb_pages.get_visible_child_name(), window.get_focus()), ("1h", "main", mute))
                self.assertFalse(window.panel_key(keys(panel), asb.Gdk.KEY_Escape, 0, asb.Gdk.ModifierType(0)))
                window.session_action.assert_not_called()
                # The slide lasts at most 200 ms, and with animations off the page changes with no motion.
                self.assertLessEqual(panel.asb_pages.get_transition_duration(), 200)
                self.assertEqual(panel.asb_pages.get_transition_type(), asb.Gtk.StackTransitionType.SLIDE_LEFT_RIGHT)
                previous = settings.get_property("gtk-enable-animations")
                settings.set_property("gtk-enable-animations", False)
                try:
                    open_list(panel)
                    self.assertEqual(panel.asb_pages.get_visible_child_name(), "times")
                    self.assertFalse(panel.asb_pages.get_transition_running())
                    panel.asb_times_back.emit("clicked")
                    self.assertFalse(panel.asb_pages.get_transition_running())
                finally:
                    settings.set_property("gtk-enable-animations", previous)
                # A pick saves the time, mutes for it, and closes the panel.
                open_list(panel)
                panel.asb_times["8h"].activate(); self.drain(.5)
                window.session_action.assert_called_once_with("read", "mute", asb.mute_body("8h"))
                self.assertEqual(window.mute_for, "8h")
                self.assertEqual(asb.read_layout(window.layout_path)["muteFor"], "8h")
                self.assertFalse(panel.get_visible())
                window.session_action.reset_mock()
                window.change_mute_for("1h")
        # A click on the rest of the Mute row still mutes for the saved time and closes the panel.
        window.show_context(card); self.drain(.3)
        panel = window.context_menu
        panel.asb_actions["mute"].emit("clicked"); self.drain(.3)
        window.session_action.assert_called_once_with("read", "mute", asb.mute_body("1h"))
        self.assertFalse(panel.get_visible())

    def pet_board(self, layout, count=9, size=(900, 300)):
        """A foreground board with made-up cards and a layout file; board() makes a dashboard with new messages."""
        threads = [{"id": f"m{n}", "provider": "codex", "providerLabel": "Codex", "title": f"Sample session {n}",
                    "cwd": "/example/notes", "projectName": "notes", "state": "idle", "canOpen": True,
                    "updatedAtMs": NOW - n * 60_000} for n in range(1, count + 1)]
        at = time.time() * 1000
        sent = []
        def board(*messages):
            sent.extend(messages)
            return {"generatedAtMs": NOW, "providers": [], "threads": threads,
                    "messages": [{"from": source, "to": target, "atMs": at + index} for index, (source, target) in enumerate(sent)]}
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        directory = tempfile.TemporaryDirectory(prefix="asb-pets-test-")
        self.addCleanup(directory.cleanup)
        layout_path = Path(directory.name) / "layout.json"
        layout_path.write_text(json.dumps({"version": 1, "columnWidth": 240, **layout}))
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", board(), theme_path=False, layout_path=layout_path)
        self.addCleanup(window.close)
        window.set_default_size(*size)
        window.present()
        self.foreground(window)
        self.settle(window)
        self.drain(.3)
        return window, board, layout_path

    def pets_preferences(self, pet="off", width=780):
        window, _board, path = self.pet_board({"pet": pet}, count=3, size=(700, 420))
        settings = window.get_settings()
        self.addCleanup(settings.set_property, "gtk-enable-animations", settings.get_property("gtk-enable-animations"))
        settings.set_property("gtk-enable-animations", True)
        window.open_preferences(); self.drain(.2)
        preferences = window.preferences_window
        preferences.set_default_size(width, 560); self.drain(.3)
        preferences.show_section("appearance"); self.drain(.05)
        return window, preferences, path

    def assert_pet_choice(self, window, index, focused=False):
        for position, tile in enumerate(window.pet_tiles):
            chosen = position == index
            self.assertEqual((tile.get_active(), tile.get_focusable()), (chosen, chosen))
            error = self.gtk_state(self.capsule_pointer(tile.__gpointer__, None), int(asb.Gtk.AccessibleState.CHECKED),
                                   ctypes.c_int(asb.Gtk.AccessibleTristate.TRUE if chosen else asb.Gtk.AccessibleTristate.FALSE))
            if error:
                message = ctypes.string_at(error).decode()
                self.g_free(error)
                self.fail(message)
        if focused:
            self.assertIs(window.preferences_window.get_focus(), window.pet_tiles[index])

    def test_sounds_preference_is_on_by_default_and_saves_off(self):
        window, _preferences, layout_path = self.pets_preferences()
        row = window.sounds_setting
        # The switch is the row after Background counts in the same list.
        self.assertIs(row.get_parent(), window.background_counts_setting.get_parent())
        self.assertEqual((row.get_title(), row.get_active(), window.sounds), ("Sounds", True, True))
        row.set_active(False); self.drain(.05)
        self.assertFalse(window.sounds)
        self.assertIs(json.loads(Path(layout_path).read_text())["sounds"], False)
        row.set_active(True); self.drain(.05)
        self.assertTrue(window.sounds)
        self.assertNotIn("sounds", json.loads(Path(layout_path).read_text()))

    def test_pets_preference_saves_and_keeps_the_old_pet_on_error(self):
        window, preferences, layout_path = self.pets_preferences()
        tiles = window.pet_tiles
        strip = tiles[0].get_parent()
        pets_label = window.background_counts_setting.get_parent().get_next_sibling()
        self.assertEqual((pets_label.get_label(), pets_label.get_xalign()), ("Pets", 0))
        self.assertIs(pets_label.get_next_sibling(), strip)
        self.assertEqual([tile.name for tile in tiles], list(asb.PETS))
        self.assertEqual(window.pet, "off")
        self.assertFalse(hasattr(window, "pet_setting"))
        self.assertEqual(strip.get_accessible_role(), asb.Gtk.AccessibleRole.RADIO_GROUP)
        self.assert_accessible_label(strip, "Pets")
        for tile, name in zip(tiles, ("Off", "Crab", "Pigeon", "Cat")):
            self.assertEqual(tile.get_accessible_role(), asb.Gtk.AccessibleRole.RADIO)
            self.assert_accessible_label(tile, name)
        self.assert_pet_choice(window, 0)
        caption = strip.get_next_sibling()
        self.assertEqual(caption.get_label(), "A pixel pet carries each message from card to card.")
        self.assertTrue(caption.has_css_class("caption") and caption.get_wrap() and caption.get_xalign() == 0)
        self.assertIs(caption.get_next_sibling(), window.pet_stage)
        self.assertIs(window.pet_stage.get_next_sibling(), window.width_control.get_parent())
        self.assertTrue(caption.get_mapped() and strip.get_mapped())
        tiles[3].emit("clicked"); self.drain(.1)
        self.assert_pet_choice(window, 3)
        self.assertEqual((window.pet, json.loads(layout_path.read_text())["pet"]), ("cat", "cat"))
        self.assertEqual(window.layout_error.get_label(), "")
        self.drain(.35)
        before = layout_path.read_bytes()
        with patch.object(asb, "write_layout", side_effect=OSError("Cannot save.")):
            tiles[1].emit("clicked"); self.drain(.05)
        self.assert_pet_choice(window, 3)
        self.assertEqual((window.pet, layout_path.read_bytes()), ("cat", before))
        self.assertIsNone(tiles[1].chosen_at)
        self.assertEqual(window.layout_error.get_label(), "Cannot save.")
        tiles[3].emit("clicked")
        self.assert_pet_choice(window, 3)
        tiles[0].emit("clicked"); self.drain(.1)
        self.assert_pet_choice(window, 0)
        self.assertEqual((window.pet, window.layout_error.get_label()), ("off", ""))
        self.assertNotIn("pet", json.loads(layout_path.read_text()))

    def test_real_pointer_click_on_a_corner_button_does_not_open_the_session(self):
        asb.gi.require_version("GdkX11", "4.0")
        from gi.repository import GdkX11
        def row(n, **extra):
            return {"id": f"s{n}", "provider": "codex", "providerLabel": "Codex", "title": f"Summarize the open issues {n}",
                    "cwd": "/example/field-notes", "projectName": "field-notes", "state": "idle", "canOpen": True,
                    "updatedAtMs": NOW - n * 60_000, **extra}
        unread = dict(pending=True, unread=True, completionAttention=True, pendingSource="observed-completion")
        dashboard = {"generatedAtMs": NOW, "providers": [], "threads": [row(1, **unread), row(2, **unread, compactReference="asb:0123/abcdefg2"), row(3, state="working"), row(4, compactReference="asb:0123/abcdefgh")]}
        requests = []
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb, "request_async", lambda *args: requests.append(args))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        def xdo(*args):
            return subprocess.run(["xdotool", *map(str, args)], check=True, capture_output=True, text=True).stdout
        x, y = (line.split("=")[1] for line in xdo("getmouselocation", "--shell").splitlines()[:2])
        self.addCleanup(xdo, "mousemove", x, y)  # A pointer that stays on the window changes the hover state in the next tests.
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard, theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.set_default_size(700, 420)
        window.present(); window.set_focus(None); self.drain(.4)
        window.view_filter.set_selected(1); self.drain(.4); window.check_geometry(); self.drain(.3)
        for card in window.focus_widgets.values():
            window.ensure_card_controls(card)
        self.drain()
        cards = window.focus_widgets
        def click(widget):
            found, bounds = widget.compute_bounds(window)
            self.assertTrue(found)
            left, top = window.get_surface_transform()
            xdo("mousemove", "--window", GdkX11.X11Surface.get_xid(window.get_surface()),
                int(bounds.origin.x + bounds.size.width / 2 + left), int(bounds.origin.y + bounds.size.height / 2 + top))
            self.drain(.3)
            del requests[:]
            xdo("click", 1)
            self.drain(.4)
            return [request[1] for request in requests]
        failed = lambda: (requests[-1][2](None, "Cannot change this session."), self.drain(.3))
        # Copy is local: no request, no open, and the nested display's clipboard has the exact reference.
        self.assertEqual(click(cards["s4"].asb_copy_button), [])
        self.assertEqual(window.opening, set())
        copied = []
        clipboard = window.get_clipboard()
        clipboard.read_text_async(None, lambda source, result: copied.append(source.read_text_finish(result))); self.drain(.3)
        self.assertEqual(copied, ["asb:0123/abcdefgh"])
        self.assertEqual(cards["s4"].asb_copy_button.get_child().get_icon_name(), "object-select-symbolic")
        self.assertEqual(click(cards["s4"].asb_mute_button), ["/api/threads/s4/mute"])
        self.assertEqual(window.opening, set())
        failed()
        self.assertEqual(click(cards["s2"].asb_drawer_button), ["/api/threads/s2/drawer-in"])
        pending = list(requests)
        self.assertEqual(click(cards["s2"].asb_title_label), [])  # The card does not open while its action is in flight.
        requests.extend(pending)
        failed()
        self.assertEqual(click(cards["s2"].asb_read_button), ["/api/threads/s2/mark-read"])
        failed()
        self.assertEqual(click(cards["s3"].asb_read_button), ["/api/threads/s3/discard-result"])
        failed()
        self.assertEqual(click(cards["s2"].asb_pin_button), ["/api/threads/s2/pin"])
        requests[-1][2]({"changed": True, "pinnedOrder": ["s2"]}, None); self.drain(.3)
        self.assertNotEqual(window.row_order[0], "s2")
        self.drain(1.1)
        self.assertEqual(window.row_order[0], "s2")
        self.assertFalse(window.opening or window.session_actions)
        # Directly after an action is complete, a click on the card body opens the session one time.
        self.assertEqual(click(cards["s2"].asb_title_label), ["/api/threads/s2/open"])
        requests[-1][2]({"opened": True}, None); self.drain(.2)
        self.assertEqual(click(cards["s4"].asb_title_label), ["/api/threads/s4/open"])
        requests[-1][2]({"opened": True}, None); self.drain(.2)
        # Focus from a mouse click does not change the row: after the pointer leaves, the dot stays and no drawer button shows.
        one, two = cards["s1"], cards["s2"]
        self.assertEqual(click(one.asb_read_button), ["/api/threads/s1/mark-read"])
        failed()
        xid = GdkX11.X11Surface.get_xid(window.get_surface())
        xdo("mousemove", "--window", xid, 3, window.get_height() - 3); self.settle(window)
        self.assertEqual(window.focus_key(), "s1")
        self.assertTrue(one.get_state_flags() & asb.Gtk.StateFlags.FOCUS_WITHIN)
        self.assertEqual((window.get_focus_visible(), one.has_css_class("asb-key-focus")), (False, False))
        self.assertFalse(one.get_state_flags() & asb.Gtk.StateFlags.PRELIGHT)
        shown = lambda card: (self.ink(card.asb_dot), self.ink(card.asb_read_button.get_child().get_first_child().get_next_sibling()) > 0,
                              self.ink(card.asb_drawer_button))
        self.assertEqual(shown(one), (255, False, 0))
        self.assertGreater(self.ink(one.asb_pin_button), 0)  # The pin rule of 1.5.0.
        # The keyboard makes the focus visible. Tab from the row goes to mute, copy, drawer, read, pin, with the controls shown.
        xdo("windowfocus", xid)
        xdo("key", "Up"); self.settle(window)
        self.assertIs(window.get_focus(), two)
        self.assertEqual((window.get_focus_visible(), two.has_css_class("asb-key-focus"), one.has_css_class("asb-key-focus")), (True, True, False))
        self.assertEqual((shown(one), shown(two)), ((255, False, 0), (255, False, 255)))
        for control in (two.asb_drawer_button, two.asb_mute_button, two.asb_copy_button, two.asb_read_button, two.asb_pin_button):
            xdo("key", "Tab"); self.settle(window)
            self.assertIs(window.get_focus(), control)
            self.assertEqual(shown(two), (0, True, 255) if control is two.asb_read_button else (255, False, 255))
            self.assertGreater(self.ink(two.asb_copy_button), 0)  # The kind glyph is present (hollow link peaks below 255).
        # Space and Enter on the focused Copy go through the row keys: a copy, with no request and no open.
        two.asb_copy_button.grab_focus(); self.settle(window)
        for key in ("space", "Return"):
            del requests[:]
            xdo("key", key); self.drain(.3)
            self.assertEqual((requests, window.opening), ([], set()))
            self.assertEqual(two.asb_copy_button.get_child().get_icon_name(), "object-select-symbolic")
        window.close(); self.drain(.03)

    def test_card_tooltips_use_solid_css_and_one_width_across_zooms_and_long_paths(self):
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False)),
                                    (asb, "request_async", lambda *_args, **_kwargs: None)):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        GTK_WARNINGS.clear()
        short_row = {
            "id": "short", "provider": "codex", "providerLabel": "Codex", "title": "Hi",
            "cwd": "/a", "projectName": "a", "state": "idle", "canOpen": True,
            "updatedAtMs": NOW - 60_000, "readStatus": "read",
        }
        long_row = {
            "id": "long", "provider": "claude", "providerLabel": "Claude Desktop Code",
            "title": "Refactor the distributed cache invalidation pipeline across every worker node and test suite in detail",
            "cwd": "/example/workspaces/deep/nested/project/directory/subcomponent", "projectName": "subcomponent",
            "state": "waiting", "questionPending": True, "questionAttention": True, "pending": True,
            "canOpen": True, "updatedAtMs": NOW - 120_000, "readStatus": "unread",
        }
        unbroken_row = {
            "id": "unbroken", "provider": "opencode", "providerLabel": "OpenCode", "title": "Path wrap check",
            "cwd": "/" + "a" * 200, "projectName": "a" * 200, "state": "idle", "canOpen": True,
            "updatedAtMs": NOW - 180_000, "readStatus": "read",
        }
        dashboard = {"generatedAtMs": NOW, "providers": [], "threads": [short_row, long_row, unbroken_row], "messages": []}
        window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", dashboard, theme_path=False, layout_path=False)
        self.addCleanup(window.close)
        window.present(); self.drain(.3)
        loaded = []
        orig_load = window.css.load_from_string
        def record_css(text):
            loaded.append(text)
            return orig_load(text)
        window.set_palette({"background": "#10141c", "text": "#e8eaee", "accent": "#7cc4ff", "muted": "#9aa4b2", "divider": "#232a36"})

        def walk(widget):
            yield widget
            child = widget.get_first_child()
            while child:
                yield from walk(child)
                child = child.get_next_sibling()

        def measure_tooltip(row, error="", check=None):
            model = asb.tooltip_model(row, NOW, Path("/home/example"), error, False, False)
            content = window.tooltip_content(row, model)
            host = asb.Gtk.Window(application=self.application, decorated=False)
            host.set_child(content)
            host.present(); self.drain(.2)
            size = (content.get_width(), content.get_height())
            if check:
                check(content, model)
            host.close(); self.drain(.05)
            return size

        def check_layout(content, model):
            widgets = list(walk(content))
            title = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-title"))
            path = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-path"))
            state = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-state-word"))
            age = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-state-age"))
            footer = next(w for w in widgets if isinstance(w, asb.Gtk.FlowBox) and w.has_css_class("asb-tooltip-footer"))
            _, title_box = title.compute_bounds(content)
            _, path_box = path.compute_bounds(content)
            _, state_box = state.compute_bounds(content)
            # Title precedes footer and path; footer left edge aligns with title left edge.
            self.assertLess(title_box.origin.y, state_box.origin.y)
            self.assertLess(state_box.origin.y, path_box.origin.y)
            self.assertAlmostEqual(state_box.origin.x, title_box.origin.x, delta=1)
            # State word carries state class, while separator + age stay muted and not state-colored.
            self.assertTrue(state.has_css_class("asb-state"))
            self.assertTrue(age.has_css_class("asb-tooltip-muted"))
            self.assertFalse(age.has_css_class("asb-state"))
            self.assertTrue(age.get_label().startswith(" · "))
            # Path label disables Pango automatic hyphenation and uses joiners (unlike accessible description).
            attrs = path.get_attributes()
            self.assertIsNotNone(attrs)
            hyphens = [a.as_int().value for a in attrs.get_attributes() if a.klass.type == asb.Pango.AttrType.INSERT_HYPHENS]
            self.assertEqual(hyphens, [0])
            self.assertIn("\u2060", path.get_label())
            # Indicator note sits above path with no-break space before last word, and no separator.
            note_label = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and "Open the chat" in w.get_label())
            _, note_box = note_label.compute_bounds(content)
            self.assertLess(note_box.origin.y, path_box.origin.y)
            self.assertIn("\u00a0", note_label.get_label())
            desc = asb.tooltip_description(model)
            self.assertNotIn("\u2060", desc)
            self.assertNotIn("\u00a0", desc)
            self.assertFalse(any(isinstance(w, asb.Gtk.Separator) for w in widgets))
            self.assertEqual(footer.get_first_child().get_margin_start(), 0)

        def check_short(content, _model):
            widgets = list(walk(content))
            state = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-state-word"))
            age = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-state-age"))
            # Non-Working state word uses primary tooltip text color (no dim-label or muted class); age stays muted.
            self.assertFalse(state.has_css_class("dim-label"))
            self.assertFalse(state.has_css_class("asb-tooltip-muted"))
            self.assertTrue(age.has_css_class("asb-tooltip-muted"))

        def check_status_and_divider(content, _model):
            widgets = list(walk(content))
            path = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-path"))
            indicator = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and "Open the chat" in w.get_label())
            limit_lbl = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and "out of usage" in w.get_label())
            error_lbl = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and "Could not open" in w.get_label())
            flags_lbl = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-flags"))
            sep = next(w for w in widgets if isinstance(w, asb.Gtk.Separator))
            _, ind_box = indicator.compute_bounds(content)
            _, lim_box = limit_lbl.compute_bounds(content)
            _, err_box = error_lbl.compute_bounds(content)
            _, path_box = path.compute_bounds(content)
            _, sep_box = sep.compute_bounds(content)
            _, flags_box = flags_lbl.compute_bounds(content)
            # Indicator -> limit -> error -> path -> separator (margin 0) -> flags.
            self.assertLess(ind_box.origin.y, lim_box.origin.y)
            self.assertLess(lim_box.origin.y, err_box.origin.y)
            self.assertLess(err_box.origin.y, path_box.origin.y)
            self.assertLess(path_box.origin.y, sep_box.origin.y)
            self.assertLess(sep_box.origin.y, flags_box.origin.y)
            self.assertEqual((sep.get_margin_top(), sep.get_margin_bottom()), (0, 0))
            # Open error line gets a 16 px '!' alert dot.
            self.assertTrue(any(w.has_css_class("asb-alert") for w in widgets))
            # Indicator, limit, and error labels reuse SentenceLabel with sentence-fit and no hyphens.
            for note_w in (indicator, limit_lbl, error_lbl):
                self.assertIsInstance(note_w, asb.SentenceLabel)
                self.assertTrue(note_w.no_hyphens)
                self.assertTrue(note_w.fit_sentences)
            # When the two-sentence limit line wraps to 2 lines, it breaks cleanly between the two sentences.
            lim_layout = limit_lbl.get_layout()
            if lim_layout.get_line_count() == 2:
                raw = lim_layout.get_text().encode("utf-8")
                first = lim_layout.get_line_readonly(0)
                self.assertTrue(raw[first.start_index:first.start_index + first.length].decode("utf-8").rstrip().endswith("."))

        def check_plain_hint_no_divider(content, _model):
            widgets = list(walk(content))
            self.assertFalse(any(isinstance(w, asb.Gtk.Separator) for w in widgets))
            path = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-path"))
            hint = next(w for w in widgets if isinstance(w, asb.Gtk.Label) and "OpenCode" in w.get_label() and "Opens" in w.get_label())
            _, path_box = path.compute_bounds(content)
            _, hint_box = hint.compute_bounds(content)
            self.assertLess(path_box.origin.y, hint_box.origin.y)
            self.assertEqual(path.get_parent().get_spacing(), 8)

        def check_unbroken(content, _model):
            path = next(w for w in walk(content) if isinstance(w, asb.Gtk.Label) and w.has_css_class("asb-tooltip-path"))
            layout = path.get_layout()
            text = layout.get_text()
            for idx in range(layout.get_line_count()):
                line = layout.get_line_readonly(idx)
                segment = text.encode("utf-8")[line.start_index:line.start_index + line.length].decode("utf-8")
                self.assertNotEqual(segment.strip(), "/")

        for zoom, expected_width in ((100, asb.TOOLTIP_WIDTH), (150, asb.zoomed(asb.TOOLTIP_WIDTH, 150))):
            window.board_zoom = zoom
            with patch.object(window.css, "load_from_string", side_effect=record_css):
                window.set_palette(window.hover_colors)
            if zoom == 150:
                rule_150 = re.search(r"tooltip\.background[^{]*\{([^}]*)\}", loaded[-1])
                self.assertIn("padding: 12px 15px;", rule_150.group(1))
                self.assertIn("border-radius: 12px;", rule_150.group(1))
            short_w, short_h = measure_tooltip(short_row, check=check_short if zoom == 100 else None)
            long_w, long_h = measure_tooltip(long_row, check=check_layout if zoom == 100 else None)
            self.assertEqual((short_w, long_w), (expected_width, expected_width), f"zoom {zoom}")
            self.assertGreater(long_h, short_h)
            if zoom == 100:
                unbroken_w, unbroken_h = measure_tooltip(unbroken_row, check=check_unbroken)
                self.assertEqual(unbroken_w, expected_width)
                self.assertGreater(unbroken_h, short_h)
                status_row = {**long_row, "lastOutcome": "limit", "limitResetsAtMs": NOW + 3_600_000, "pinned": True}
                measure_tooltip(status_row, error="Could not open the session window.", check=check_status_and_divider)
                opencode_hint_row = {**unbroken_row, "cwd": "/example/notes", "opensInRune": True}
                measure_tooltip(opencode_hint_row, check=check_plain_hint_no_divider)
        self.assertEqual(GTK_WARNINGS, [])
        window.close(); self.drain(.03)

class ActivityFixture:
    """The GTK fixture of WidgetCheck for the Messages and Usage window checks."""
    @classmethod
    def setUpClass(cls):
        WidgetCheck.setUpClass.__func__(cls)

    drain = WidgetCheck.drain
    drain_until = WidgetCheck.drain_until
    held_popover_click = WidgetCheck.held_popover_click
    check_popover_lifetime = WidgetCheck.check_popover_lifetime
    capture = WidgetCheck.capture
    assert_accessible_label = WidgetCheck.assert_accessible_label
    close_windows = WidgetCheck.close_windows

    def pixels(self, widget):
        """The unpremultiplied RGBA bytes of one widget, rendered with the Cairo renderer, and the row stride."""
        snapshot = asb.Gtk.Snapshot()
        asb.Gtk.WidgetPaintable.new(widget).snapshot(snapshot, widget.get_width(), widget.get_height())
        renderer = asb.Gsk.CairoRenderer()
        renderer.realize(None)
        viewport = asb.Graphene.Rect().init(0, 0, widget.get_width(), widget.get_height())
        downloader = asb.Gdk.TextureDownloader.new(renderer.render_texture(snapshot.to_node(), viewport))
        downloader.set_format(asb.Gdk.MemoryFormat.R8G8B8A8)
        data, stride = downloader.download_bytes()
        renderer.unrealize()
        return data.get_data(), stride

@unittest.skipUnless(asb.Gtk.init_check(), "A GTK display is not available.")
class UsageWindowCheck(ActivityFixture, unittest.TestCase):
    REPLIES = json.loads((Path(__file__).parent / "fixtures" / "activity" / "usage-sample.json").read_text())
    ALL = {"desk", "laptop", "studio"}

    def setUp(self):
        saved = os.environ.get("TZ")
        os.environ["TZ"] = "UTC"
        time.tzset()

        def restore():
            if saved is None:
                os.environ.pop("TZ", None)
            else:
                os.environ["TZ"] = saved
            time.tzset()
        self.addCleanup(restore)
        directory = tempfile.TemporaryDirectory(prefix="asb-usage-test-")
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        patcher = patch.object(asb, "THEME_PATH", self.directory / "theme.json")
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.close_windows)
        self.warnings = len(GTK_WARNINGS)

    def window(self, replies=None, size=(948, 760), period="30d"):
        """A shown Usage window that explicitly reads 30d sample replies (or replies[period]) and records its routes."""
        replies, routes = replies or self.REPLIES, []

        def fetch(route):
            routes.append(route)
            return copy.deepcopy(replies[route.rsplit("=", 1)[1]])
        window = asb.UsageWindow(self.application, "http://127.0.0.1:1", fetch=fetch)
        window.routes = routes
        window.set_default_size(*size)
        window.present()
        self.drain(.1)
        window.set_period(period)
        self.drain(.25)
        return window

    @staticmethod
    def children(widget):
        child, found = widget.get_first_child(), []
        while child:
            found.append(child)
            child = child.get_next_sibling()
        return found

    def labels(self, widget):
        """Every label text under widget, in order."""
        found = [widget.get_label()] if isinstance(widget, asb.Gtk.Label) else []
        for child in self.children(widget):
            found += self.labels(child)
        return found

    def figures(self, window):
        return {self.labels(figure)[0]: self.labels(figure)[1] for figure in self.children(window.figures)}

    def model_rows(self, window):
        cells = [child for child in self.children(window.models) if hasattr(child, "asb_model")]
        rows = []
        for cell in cells:
            if not rows or rows[-1][0] != cell.asb_model:
                rows.append((cell.asb_model, []))
            rows[-1][1].append(cell)
        return rows

    def assert_no_new_warnings(self):
        self.assertEqual(GTK_WARNINGS[self.warnings:], [])

    def test_a_new_usage_window_reads_all_time_first(self):
        routes = []
        def fetch(route):
            routes.append(route)
            return copy.deepcopy(self.REPLIES[route.rsplit("=", 1)[1]])
        window = asb.UsageWindow(self.application, "http://127.0.0.1:1", fetch=fetch)
        window.present(); self.drain(.1)
        window.refresh(); self.drain(.2)
        self.assertEqual(routes, ["/api/activity/usage?period=all"])
        self.assertEqual(window.period, "all")
        self.assertEqual(window.period_menu.get_selected(), 4)
        window.set_period("7d")
        window.close_to_hidden(); window.present(); window.refresh(); self.drain(.2)
        self.assertEqual(window.period, "7d")
        self.assertEqual(window.period_menu.get_selected(), 1)

    def test_toolbar(self):
        window = self.window()
        self.assertEqual((window.get_title(), window.KIND), ("Usage", "usage"))
        self.assertIs(asb.ACTIVITY_WINDOW_CLASSES["usage"], asb.UsageWindow)
        self.assertEqual(window.routes, ["/api/activity/usage?period=30d"])
        menu = window.period_menu
        self.assertEqual([menu.get_model().get_string(index) for index in range(menu.get_model().get_n_items())],
                         ["24 hours", "7 days", "30 days", "90 days", "All time"])
        self.assertEqual(menu.get_selected(), 2)
        self.assertEqual([(button.get_label(), button.get_active()) for button in window.metric_buttons.values()], [("Cost", True), ("Tokens", False)])
        self.assertEqual(window.chips.get_orientation(), asb.Gtk.Orientation.VERTICAL)
        self.assertTrue(all(chip.get_halign() == asb.Gtk.Align.FILL for chip in window.chip_buttons.values()))
        self.assert_accessible_label(window.machine_filter, "Machine filter")
        chips = window.chip_buttons
        self.assertEqual(list(chips), ["desk", "laptop", "studio"])
        self.assertEqual([self.labels(chip) for chip in chips.values()], [["Desk"], ["Laptop"], ["Studio", "Offline"]])
        self.assertTrue(all(chip.get_active() and chip.get_sensitive() for chip in chips.values()))
        self.assertEqual([chip.get_tooltip_text() for chip in chips.values()], ["Local", "Connected", "Last report Oct 25, 14:30"])
        for chip, expected in zip(chips.values(), ("Desk, Local", "Laptop, Connected", "Studio, Offline")):
            self.assert_accessible_label(chip, expected)
        # The ring tooltip: the price line, then the unpriced note and the model names.
        self.assertEqual(window.round.get_tooltip_text(), "Prices: LiteLLM, Oct 26\n1 unpriced model: 144.2M tokens not in the cost.\nmimo-v2.6-pro")
        self.assertFalse(hasattr(window, "prices_label"))
        self.assertFalse(any(text.startswith("Prices:") for text in self.labels(window.toolbar)))
        self.assertFalse(window.scan_label.get_visible())
        self.assert_no_new_warnings()

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_machine_filter_no_grab_escape_focus_inactive_unmap_and_close(self):
        window = self.window()
        def opened():
            window.machine_filter.popup()
            return window.machine_filter.get_popover()
        self.check_popover_lifetime(window, opened, window.machine_filter, window.metric_buttons["tokens"])
        self.assert_no_new_warnings()

    def test_chart_period_and_metric(self):
        window = self.window()
        chart = window.chart
        self.assert_accessible_label(chart, "Usage over time")
        self.assertEqual(chart.get_accessible_role(), asb.Gtk.AccessibleRole.IMG)
        self.assertEqual((len(chart.bars), window.chart_title.get_label(), chart.get_height()), (30, "Daily cost", chart.HEIGHT))
        self.assertEqual(chart.HEIGHT, chart.BOTTOM + 6 + chart.label_height + 6 * chart.text_scale + 2)
        self.assertEqual(chart.axis, ["$50", "$100", "$150"])
        self.assertEqual([key for key, _label, _color in chart.series], ["codex", "claude", "opencode"])
        self.assertAlmostEqual(sum(chart.sums), asb.usage_view(self.REPLIES["30d"], self.ALL, "cost")["total"], delta=.01)
        window.split_buttons["machine"].set_active(True)
        self.assertEqual([key for key, _label, _color in chart.series], ["desk", "laptop", "studio"])
        self.assertEqual(chart.progress, 0)
        self.drain(.4)
        self.assertEqual(chart.progress, 1)
        window.set_period("24h")
        self.drain(.1)
        self.assertEqual(window.routes[-1], "/api/activity/usage?period=24h")
        self.assertEqual((len(chart.bars), window.chart_title.get_label()), (24, "Hourly cost"))
        window.metric_buttons["tokens"].set_active(True)
        self.assertEqual(len(window.routes), 2)
        self.assertEqual(window.chart_title.get_label(), "Hourly tokens")
        value, sub = window.round.center()
        self.assertEqual((value, sub), ("99.4M", "processed tokens"))
        self.assertRegex(value, r"^[\d.]+[MB]$")
        self.assertEqual(window.round.note_text, "")
        self.assertEqual(chart.axis, ["2.5M", "5M", "7.5M", "10M"])
        window.set_period("90d")
        self.drain(.1)
        self.assertRegex(window.round.center()[0], r"^[\d.]+[MB]$")
        self.assertEqual((len(chart.bars), window.chart_title.get_label()), (90, "Daily tokens"))
        self.assert_no_new_warnings()

    def test_a_chip_changes_every_number_and_the_last_stays_on(self):
        window = self.window()
        chips = window.chip_buttons
        chips["studio"].set_active(False)
        self.drain(.05)
        view = asb.usage_view(self.REPLIES["30d"], {"desk", "laptop"}, "cost")
        self.assertEqual(window.routes, ["/api/activity/usage?period=30d"])
        self.assertEqual(window.round.center()[0], "$2,096.01")
        self.assertEqual(window.round.center()[0], asb.format_cost(view["total"]))
        self.assertEqual([row.asb_machine for row in self.children(window.machine_rows)], ["desk", "laptop"])
        self.assertEqual(self.figures(window)["Processed tokens"], asb.format_tokens(view["tokens"]))
        self.assertNotEqual(self.figures(window)["Processed tokens"], "3.33B")
        self.assertNotIn("studio", {key for bar in asb.usage_view(self.REPLIES["30d"], {"desk", "laptop"}, "cost")["bars"] for key in bar["machine"]})
        self.assertFalse(chips["studio"].get_active())
        self.assertTrue(all(chip.get_sensitive() for chip in chips.values()))
        chips["laptop"].set_active(False)
        self.drain(.05)
        self.assertEqual([row.asb_machine for row in self.children(window.machine_rows)], ["desk"])
        self.assertFalse(chips["desk"].get_sensitive())
        self.assertEqual(chips["desk"].get_tooltip_text(), "Keep one machine")
        self.assertEqual(chips["studio"].get_tooltip_text(), "Last report Oct 25, 14:30")
        # A refresh keeps the filter.
        window.refresh()
        self.assertEqual([row.asb_machine for row in self.children(window.machine_rows)], ["desk"])
        chips["studio"].set_active(True)
        self.assertTrue(chips["desk"].get_sensitive())
        self.assertEqual(chips["desk"].get_tooltip_text(), "Local")
        self.assertTrue(chips["studio"].get_active())
        self.assert_no_new_warnings()

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real clicks need xdotool and DISPLAY=:9 or :10")
    def test_one_held_click_on_cost_closes_the_period_menu_and_sets_cost(self):
        window = self.window()
        window.set_metric("tokens"); self.drain(.1)
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        popup = next(widget for widget in descendants(window.period_menu) if isinstance(widget, asb.Gtk.Popover))
        self.held_popover_click(window, window.period_menu)
        self.assertTrue(popup.get_mapped())
        self.held_popover_click(window, window.metric_buttons["cost"])
        self.assertFalse(popup.get_visible())
        self.assertEqual(window.metric, "cost")
        self.assert_no_new_warnings()

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys need xdotool and DISPLAY=:9 or :10")
    def test_usage_escape_closes_only_after_the_open_menu(self):
        window = self.window(period="30d")
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        def key(text):
            subprocess.run(["xdotool", "key", text], check=True)
            self.drain(.2)
        def popovers(widget):
            return ([widget] if isinstance(widget, asb.Gtk.Popover) else []) + [
                pop for child in self.children(widget) for pop in popovers(child)]
        window.period_menu.grab_focus()
        key("space")
        menus = popovers(window.period_menu)
        self.assertTrue(any(menu.get_visible() for menu in menus))
        key("Escape")
        self.assertFalse(any(menu.get_visible() for menu in menus))
        self.assertTrue(window.get_visible())
        window.machine_filter.popup(); self.drain(.2)
        self.assertTrue(window.machine_filter.get_popover().get_visible())
        key("Escape")
        self.assertFalse(window.machine_filter.get_popover().get_visible())
        self.assertTrue(window.get_visible())
        key("ctrl+Escape")
        self.assertTrue(window.get_visible())
        key("Escape")
        self.assertFalse(window.get_visible())
        self.assertTrue(window.closed)
        self.assert_no_new_warnings()

    def test_R1_one_escape_closes_the_usage_window_after_a_reopen(self):
        # R1: a hidden window gets no key release, so one Escape press closes it again after the next open.
        window = self.window()
        # An open board: closing hides the window instead of ending it.
        board = Mock(spec=asb.SwitchboardWindow, closed=False)
        self.enterContext(patch.object(window.application, "get_windows", return_value=[board, window]))
        for _round in range(2):
            self.assertTrue(window.get_visible())
            window.escape_pressed(); self.drain(.1)
            self.assertFalse(window.get_visible())
            window.present(); self.drain(.2)
            # The pointer of the hidden display can rest on a chart: no cursor, so Escape has only the window to close.
            for widget in window.escape_cursors():
                widget.set_hover(None)

    def test_a_split_switch_changes_only_the_chart(self):
        window = self.window()
        widgets = [self.children(box) for box in (window.machine_rows, window.app_rows, window.maker_rows, window.figures, window.models)]
        window.split_buttons["machine"].set_active(True)
        self.assertEqual([key for key, _label, _color in window.chart.series], ["desk", "laptop", "studio"])
        self.assertEqual(window.chart.bars, [bar["machine"] for bar in asb.usage_view(self.REPLIES["30d"], self.ALL, "cost")["bars"]])
        self.assertEqual([self.children(box) for box in (window.machine_rows, window.app_rows, window.maker_rows, window.figures, window.models)],
                         widgets)
        window.split_buttons["app"].set_active(True)
        self.assertEqual([key for key, _label, _color in window.chart.series], ["codex", "claude", "opencode"])
        self.assert_no_new_warnings()

    def test_empty_period(self):
        empty = {key: dict(reply, records=[]) for key, reply in self.REPLIES.items()}
        window = self.window(empty)
        self.assertTrue(window.empty.get_visible())
        self.assertFalse(window.scroll.get_visible())
        # A centered block: the title (15 px, weight 600), the dim line, and Show all time.
        self.assertEqual(self.labels(window.empty), ["No usage in the last 30 days", "Usage shows here after Codex, Claude Code, OpenCode, or another agent app runs on one of your machines.", "Show all time"])
        self.assertEqual((window.empty.get_halign(), window.empty.get_valign()), (asb.Gtk.Align.CENTER, asb.Gtk.Align.CENTER))
        self.assertTrue(window.empty_title.has_css_class("asb-error-title"))
        line = window.empty_title.get_next_sibling().get_child()
        self.assertTrue(line.has_css_class("asb-dim") and line.has_css_class("asb-error-text"))
        self.assertTrue(window.empty_all_time.get_visible())
        self.assertEqual((window.empty_icon.get_gicon().get_file().get_basename(), window.empty_icon.get_pixel_size()), ("asb-usage-symbolic.svg", 128))
        self.assertTrue(window.empty_icon.has_css_class("asb-dim"))
        self.assertTrue(window.empty_all_time.has_css_class("suggested-action") and window.empty_all_time.has_css_class("pill"))
        self.assertEqual(list(window.chip_buttons), ["desk", "laptop", "studio"])
        window.set_period("24h")
        self.drain(.05)
        self.assertEqual(window.empty_title.get_label(), "No usage in the last 24 hours")
        window.empty_all_time.emit("clicked")
        self.drain(.05)
        self.assertEqual((window.period, window.period_menu.get_selected(), window.routes[-1]), ("all", 4, "/api/activity/usage?period=all"))
        self.assertEqual(window.empty_title.get_label(), "No usage yet")
        self.assertFalse(window.empty_all_time.get_visible())
        self.assert_no_new_warnings()

    def test_without_gsk_paths_nothing_is_drawn(self):
        with patch.object(asb, "ACTIVITY_PATHS", False):
            window = self.window()
            self.assertTrue(window.paths_note.get_visible())
            for widget in (window.round, window.chart):
                snapshot = asb.Gtk.Snapshot()
                widget.do_snapshot(snapshot)
                self.assertIsNone(snapshot.to_node())
            self.assertEqual(len(self.children(window.machine_rows)), 3)
            self.assertEqual(len(self.model_rows(window)), 7)
            self.assertEqual(self.figures(window)["Processed tokens"], "3.33B")
            self.capture(window, self.directory / "usage-no-paths.png")
        self.assert_no_new_warnings()

    # The user, gnome, and blue looks of the round 5 captures.
    @staticmethod
    def shortcut(window, trigger):
        """Run the window shortcut with this trigger; its result (False: not handled)."""
        controllers = [controller for controller in window.observe_controllers() if isinstance(controller, asb.Gtk.ShortcutController)]
        found = [controller.get_item(index) for controller in controllers for index in range(controller.get_n_items())
                 if controller.get_item(index).get_trigger().to_string() == trigger]
        assert len(found) == 1, (trigger, len(found))
        return found[0].get_action().activate(asb.Gtk.ShortcutActionFlags.EXCLUSIVE, window, None)

    def test_round_five_shortcuts_and_period_rows(self):
        window = self.window(period="30d")
        self.assertEqual(self.shortcut(window, "<Control>2"), True)
        self.assertEqual(window.period, "7d")
        self.shortcut(window, "<Control>5"); self.drain(.1)
        self.assertEqual((window.period, window.period_menu.get_selected()), ("all", 4))
        self.shortcut(window, "<Control>1"); self.drain(.1)
        self.assertEqual(window.period, "24h")
        self.assertTrue(self.shortcut(window, "<Control>t"))
        self.assertEqual((window.metric, window.metric_buttons["tokens"].get_active()), ("tokens", True))
        self.shortcut(window, "<Control>t")
        self.assertEqual(window.metric, "cost")
        self.assertTrue(self.shortcut(window, "<Control>b"))
        self.assertEqual((window.split, window.split_buttons["machine"].get_active()), ("machine", True))
        self.shortcut(window, "<Control>b")
        self.assertEqual(window.split, "app")
        self.assertEqual([button.get_tooltip_text() for button in (*window.metric_buttons.values(), *window.split_buttons.values())],
                         ["Show cost (Ctrl+T)", "Show tokens (Ctrl+T)", "Split by app (Ctrl+B)", "Split by machine (Ctrl+B)"])
        # Nothing happens while a text entry has the focus.
        entry = asb.Gtk.Entry()
        window.data_page.append(entry)
        entry.grab_focus(); self.drain(.05)
        for trigger in ("<Control>3", "<Control>t", "<Control>b"):
            self.assertFalse(self.shortcut(window, trigger))
        self.assertEqual((window.period, window.metric, window.split), ("24h", "cost", "app"))
        window.data_page.remove(entry)
        self.assert_no_new_warnings()

@unittest.skipUnless(asb.Gtk.init_check(), "A GTK display is not available.")
class ActivityWindowCheck(ActivityFixture, unittest.TestCase):
    snapshot_window = WidgetCheck.snapshot_window

    class Probe(asb.ActivityWindow):
        KIND, TITLE, ROUTE = "test", "Test activity", "/api/activity/messages"
        PERIODS, DEFAULT_PERIOD, DEFAULT_SIZE = asb.MESSAGE_PERIODS, "7d", (640, 480)

        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.renders, self.sessions = [], []

        def render(self, data, previous):
            self.renders.append((data, previous))

        def show_session(self, seat, title=""):
            self.sessions.append((seat, title))

    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="asb-activity-test-")
        self.addCleanup(directory.cleanup)
        # A missing theme file: the windows start with the GNOME colors, whatever this machine saved.
        patcher = patch.object(asb, "THEME_PATH", Path(directory.name) / "theme.json")
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.close_windows)

    def probe(self, answers=None, **kwargs):
        """A window with a fake fetch: each read takes the next answer (an exception is raised), then {"read": n}."""
        answers, routes, pages = list(answers or ()), [], []

        def fetch(route):
            routes.append(route)
            pages.append(window.stack.get_visible_child_name())
            answer = answers.pop(0) if answers else {"read": len(routes)}
            if isinstance(answer, Exception):
                raise answer
            return answer
        window = self.Probe(self.application, "http://127.0.0.1:1", fetch=fetch, **kwargs)
        window.routes, window.pages = routes, pages
        return window

    def test_window_title_periods_and_loading_page(self):
        window = self.probe()
        window.present()
        self.drain(.05)
        self.assertEqual(window.get_title(), "Test activity")
        self.assertFalse(window.get_modal())
        self.assertIsNone(window.get_transient_for())
        self.assertIs(window.get_application(), self.application)
        menu = window.period_menu
        self.assertEqual([menu.get_model().get_string(index) for index in range(menu.get_model().get_n_items())], ["24 hours", "7 days", "30 days"])
        self.assertEqual((menu.get_selected(), menu.get_tooltip_text()), (1, "Period"))
        self.assert_accessible_label(menu, "Period")
        self.assertEqual((window.period, window.data, window.routes), ("7d", None, []))
        self.assertEqual(window.stack.get_visible_child_name(), "loading")
        self.assertTrue(window.stack.get_visible_child().get_spinning())

    def test_http_304_keeps_data_skips_render_and_advances_clock(self):
        requests = []

        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            requests.append((route, etag, callback))

        window = self.Probe(self.application, "http://127.0.0.1:1", clock=lambda: 1234)
        with patch.object(asb, "request_async", request):
            window.refresh()
            route, tag, callback = requests[-1]
            self.assertEqual(tag, [None])
            tag[0] = '"first"'
            data = {"nowMs": 100, "messages": []}
            callback(data, None)
            window.refresh()
            self.assertEqual(requests[-1][1], ['"first"'])
            requests[-1][2](None, None)
        self.assertIs(window.data, data)
        self.assertEqual(window.renders, [(data, None)])
        self.assertEqual(window.data["nowMs"], 1234)

    def test_http_period_change_never_reuses_another_period_tag(self):
        requests = []

        def request(_base, route, callback, _dispatch, method="GET", body=None, etag=None, headers=None):
            requests.append((route, etag))
            if etag is not None:
                self.assertIsNone(etag[0])
                etag[0] = '"' + route + '"'
            callback({"nowMs": 100}, None)

        window = self.Probe(self.application, "http://127.0.0.1:1")
        with patch.object(asb, "request_async", request):
            window.refresh()
            window.set_period("30d")
            window.set_period("7d")
        self.assertTrue(all(tag is not None for _route, tag in requests))
        self.assertEqual([route for route, _tag in requests], ["/api/activity/messages?period=7d",
                         "/api/activity/messages?period=30d", "/api/activity/messages?period=7d"])

    def test_errors_before_and_after_data(self):
        window = self.probe([RuntimeError("Cannot load the activity. Check that ASB is running, then try again."), {"n": 1},
                             RuntimeError("Later failure.")])
        window.refresh()
        self.assertEqual(window.stack.get_visible_child_name(), "error")
        self.assertEqual(window.error_label.get_label(), "Cannot load the activity. Check that ASB is running, then try again.")
        self.assertTrue(window.error_label.get_wrap())
        self.assertEqual(window.retry_button.get_label(), "Try again")
        # The parts of the error page, 12 px apart: the icon, the title, the error text, and Try again.
        page = window.stack.get_child_by_name("error")
        self.assertEqual(page.get_spacing(), 12)
        parts, child = [], page.get_first_child()
        while child:
            parts.append(child)
            child = child.get_next_sibling()
        icon, title, clamp, command, reason_clamp, button = parts
        self.assertIs(command, window.error_command_row)
        self.assertFalse(command.get_visible())
        self.assertFalse(reason_clamp.get_visible())
        self.assertIs(reason_clamp.get_child(), window.error_reason)
        self.assertTrue(window.error_reason.get_selectable())
        self.assertEqual((icon.get_icon_name(), icon.get_pixel_size()), ("computer-fail-symbolic", 128))
        self.assertTrue(icon.has_css_class("asb-dim"))
        self.assertEqual(title.get_label(), "Cannot load test activity")
        self.assertTrue(title.has_css_class("asb-error-title"))
        self.assertEqual((clamp.get_child(), clamp.get_maximum_size()), (window.error_label, 360))
        self.assertTrue(window.error_label.has_css_class("asb-dim") and window.error_label.has_css_class("asb-error-text"))
        self.assertIs(button, window.retry_button)
        self.assertTrue(button.has_css_class("suggested-action") and button.has_css_class("pill"))
        rules = window.css.to_string()
        self.assertIn(".asb-error-title {\n  font-size: 26px;\n  font-weight: 700;", rules)
        self.assertIn(".asb-status-compact.", rules)
        self.assertIn(".asb-error-text {\n  font-size: 13px;", rules)
        window.set_palette(asb.validate_theme(CUSTOM))
        rules = window.css.to_string()
        # With custom colors: the accent background and window-colored text.
        custom = rules.split("button.suggested-action {")[1].split("}")[0].replace(" ", "")
        self.assertIn("background-color:rgb(243,198,107);", custom)
        self.assertIn("color:rgb(23,28,34);", custom)
        window.retry_button.emit("clicked")
        self.assertEqual((len(window.routes), window.stack.get_visible_child_name(), window.renders), (2, "data", [({"n": 1}, None)]))
        window.refresh()
        self.assertEqual((len(window.routes), window.stack.get_visible_child_name(), window.data), (3, "data", {"n": 1}))
        self.assertEqual(len(window.renders), 1)

    def test_period_change_reads_the_new_period(self):
        window = self.probe()
        window.refresh()
        window.set_period("30d")
        self.assertEqual(window.routes[-1], "/api/activity/messages?period=30d")
        self.assertEqual(window.pages[-1], "loading")
        self.assertIsNone(window.renders[-1][1])
        self.assertEqual(window.period_menu.get_selected(), 2)
        with self.assertRaises(ValueError):
            window.set_period("x")
        self.assertEqual(window.period, "30d")
        reads = len(window.routes)
        window.period_menu.set_selected(2)
        self.assertEqual(len(window.routes), reads)
        window.period_menu.set_selected(0)
        self.assertEqual((window.period, window.routes[-1], window.pages[-1]), ("24h", "/api/activity/messages?period=24h", "loading"))
        self.assertEqual(len(window.routes), 3)
        self.assertEqual(window.stack.get_visible_child_name(), "data")

    def test_live_refresh_runs_only_while_mapped(self):
        streams = []
        stream = lambda *args: streams.append((args, Mock())) or streams[-1][1]
        with patch.object(asb, "EventStream", side_effect=stream), patch.object(asb, "request_async") as request:
            window = self.Probe(self.application, "http://127.0.0.1:1")
            self.assertEqual((streams, request.call_count), ([], 0))
            self.poll_calls.reset_mock()
            self.poll_calls.return_value = 0
            window.present()
            self.drain(.1)
            self.assertEqual(len(streams), 1)
            self.assertEqual(streams[0][0], ("http://127.0.0.1:1", window.on_dashboard_event, asb.GLib.idle_add))
            self.poll_calls.assert_called_once_with(15, window.poll_tick)
            self.assertEqual(request.call_args.args[:2], ("http://127.0.0.1:1", "/api/activity/messages?period=7d"))
            # A reconnect while mapped starts a new stream on the new engine.
            request.call_args.args[2]({"n": 1}, None)
            window.reconnect("http://127.0.0.1:2")
            streams[0][1].close.assert_called_once()
            self.assertEqual(streams[1][0][0], "http://127.0.0.1:2")
            self.assertEqual(request.call_args.args[:2], ("http://127.0.0.1:2", "/api/activity/messages?period=7d"))
            window.set_visible(False)
            self.drain(.05)
            streams[1][1].close.assert_called_once()
            self.assertIsNone(window.events)
            window.present()
            self.drain(.1)
            self.assertEqual(len(streams), 3)
            window.close()
            self.drain(.05)
            streams[2][1].close.assert_called_once()
            self.assertTrue(window.closed)

    def test_control_w_closes_and_forgets_the_window(self):
        with patch.dict(asb.ACTIVITY_WINDOW_CLASSES, {"test": lambda application, base: self.probe()}):
            window = self.application.show_activity("test")
        self.drain(.05)
        self.assertIs(self.application.activity_windows["test"], window)
        controllers = [controller for controller in window.observe_controllers() if isinstance(controller, asb.Gtk.ShortcutController)]
        shortcuts = [controller.get_item(index) for controller in controllers for index in range(controller.get_n_items())]
        closing = [shortcut for shortcut in shortcuts if shortcut.get_trigger().to_string() == "<Control>w"]
        self.assertEqual(len(closing), 1)
        closing[0].get_action().activate(asb.Gtk.ShortcutActionFlags.EXCLUSIVE, window, None)
        self.drain(.05)
        self.assertTrue(window.closed)
        self.assertNotIn("test", self.application.activity_windows)
        self.assertNotIn(window, self.application.get_windows())

    def test_show_activity_keeps_one_window_per_kind(self):
        made = []
        factory = lambda application, base: made.append(self.probe()) or made[-1]
        with patch.dict(asb.ACTIVITY_WINDOW_CLASSES, {"test": factory}):
            first = self.application.show_activity("test")
            with patch.object(first, "present", wraps=first.present) as present:
                second = self.application.show_activity("test", seat="first")
            present.assert_called_once()
            with self.assertRaises(ValueError):
                self.application.show_activity("nope")
        self.assertIs(first, second)
        self.assertEqual(len(made), 1)
        self.assertEqual(first.sessions, [("first", "")])
        self.assertEqual([window for window in self.application.get_windows() if isinstance(window, self.Probe)], [first])
        self.addCleanup(setattr, self.application, "base", self.application.base)
        with patch.object(first, "reconnect") as moved, patch.object(asb, "SOURCE_TOKEN", ""):
            self.application.reconnect("http://127.0.0.1:3", "")
        moved.assert_called_once_with("http://127.0.0.1:3")
        first.close()
        self.drain(.05)
        self.assertNotIn("test", self.application.activity_windows)
        # Reopening makes a new window; a window destroyed without a close request is forgotten too.
        with patch.dict(asb.ACTIVITY_WINDOW_CLASSES, {"test": factory}):
            third = self.application.show_activity("test")
        self.assertIsNot(third, first)
        third.destroy()
        self.drain(.05)
        self.assertTrue(third.closed)
        self.assertNotIn("test", self.application.activity_windows)

@unittest.skipUnless(asb.Gtk.init_check(), "A GTK display is not available.")
class MessagesWindowCheck(ActivityFixture, unittest.TestCase):
    SAMPLE = Path(__file__).with_name("fixtures") / "activity" / "messages-sample.json"

    @classmethod
    def setUpClass(cls):
        ActivityFixture.setUpClass.__func__(cls)
        cls.sample = json.loads(cls.SAMPLE.read_text())
        # The sample times are UTC: the buckets, clocks, and day lines are checked in UTC.
        saved = os.environ.get("TZ")
        os.environ["TZ"] = "UTC"
        time.tzset()

        def restore():
            if saved is None:
                os.environ.pop("TZ", None)
            else:
                os.environ["TZ"] = saved
            time.tzset()
        cls.addClassCleanup(restore)

    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="asb-messages-test-")
        self.addCleanup(directory.cleanup)
        patcher = patch.object(asb, "THEME_PATH", Path(directory.name) / "theme.json")
        patcher.start()
        self.addCleanup(patcher.stop)
        settings = asb.Gtk.Settings.get_default()
        self.addCleanup(settings.set_property, "gtk-font-name", settings.get_property("gtk-font-name"))
        settings.set_property("gtk-font-name", "Cantarell 11")
        self.addCleanup(settings.set_property, "gtk-enable-animations", settings.get_property("gtk-enable-animations"))
        settings.set_property("gtk-enable-animations", True)
        self.addCleanup(self.close_windows)
        self.extra, self.routes = [], []
        self.warnings = len(GTK_WARNINGS)
        self.addCleanup(lambda: self.assertEqual(GTK_WARNINGS[self.warnings:], []))

    def fetch(self, route):
        """The engine replies of the sample data: buckets in UTC, the seats of the period, no text in the report, and in a thread
        text only for local messages; an unknown end has the name from the message (record[7], record[8])."""
        from urllib.parse import parse_qs
        self.routes.append(route)
        path, _mark, query = route.partition("?")
        args = {key: values[0] for key, values in parse_qs(query).items()}
        sample, now = self.sample, self.sample["nowMs"]
        count, size = {"24h": (24, 3_600_000), "7d": (7, 86_400_000), "30d": (30, 86_400_000)}[args["period"]]
        starts = [now // size * size - (count - 1 - index) * size for index in range(count)]
        records = sorted((record for record in sample["messages"] + self.extra if record[3] >= starts[0]), key=lambda record: record[3])
        seats = sample["seats"] + [{"id": seat_id, "title": "Other sessions", "app": "", "machineId": seat_id[len("unknown:"):]}
                                   for seat_id in sorted({end for record in records for end in record[1:3] if end.startswith("unknown:")})]
        machine = {seat["id"]: seat["machineId"] for seat in seats}
        local = lambda record: "desk" in (machine[record[1]], machine[record[2]])

        def message(record, text):
            return {"id": record[0], "from": record[1], "to": record[2], "atMs": record[3], "status": record[4], "reason": record[5],
                    "fromLabel": record[7] if len(record) > 7 else "", "toLabel": record[8] if len(record) > 8 else "",
                    "text": record[6] if text and local(record) else None}
        if path == "/api/activity/messages":
            ends = {record[1] for record in records} | {record[2] for record in records}
            return {"period": args["period"], "nowMs": now, "buckets": {"unit": "hour" if count == 24 else "day", "startsMs": starts},
                    "machines": sample["machines"], "truncated": False,
                    "seats": [dict(seat, order=index) for index, seat in enumerate(seats) if seat["id"] in ends],
                    "messages": [{key: value for key, value in dict(message(record, False), local=local(record)).items() if key != "text"}
                                 for record in records]}
        self.assertEqual(path, "/api/activity/thread")
        if "all" in args:
            mine = [record for record in records if int(args.get("from", 0)) <= record[3] < int(args.get("to", 2 ** 63))]
        elif "seat" in args:
            mine = [record for record in records if args["seat"] in record[1:3]]
        elif "status" in args:
            mine = [record for record in records if record[4] == args["status"]]
        else:
            mine = [record for record in records if {record[1], record[2]} == {args["a"], args["b"]}]
        return {"total": len(mine), "messages": [message(record, True) for record in mine[-int(args.get("limit", 60)):]]}

    def window(self, size=(968, 760), refresh=True, period="7d"):
        window = asb.MessagesWindow(self.application, "http://127.0.0.1:1", fetch=self.fetch)
        window.set_default_size(*size)
        window.present()
        self.drain(.2)
        if refresh:
            window.set_period(period)
            self.drain(.4)
        return window

    def test_R1_one_escape_closes_the_messages_window_after_a_reopen(self):
        # R1: a hidden window gets no key release, so one Escape press closes it again after the next open.
        window = self.window(period="7d")
        # An open board: closing hides the window instead of ending it.
        board = Mock(spec=asb.SwitchboardWindow, closed=False)
        self.enterContext(patch.object(window.application, "get_windows", return_value=[board, window]))
        for _round in range(2):
            self.assertTrue(window.get_visible())
            window.escape_pressed(); self.drain(.1)
            self.assertFalse(window.get_visible())
            window.present(); self.drain(.2)
            # The pointer of the hidden display can rest on a chart: no cursor, so Escape has only the window to close.
            for widget in window.escape_cursors():
                widget.set_hover(None)

    def test_a_new_messages_window_reads_24_hours_first(self):
        window = asb.MessagesWindow(self.application, "http://127.0.0.1:1", fetch=self.fetch)
        window.present(); self.drain(.1)
        window.show_session("docs", "docs")
        window.refresh(); self.drain(.2)
        self.assertEqual(self.routes[0], "/api/activity/messages?period=24h")
        self.assertIn("/api/activity/thread?period=24h&seat=docs", self.routes)
        self.assertEqual(window.period, "24h")
        self.assertEqual(window.period_menu.get_selected(), 0)
        window.set_period("7d")
        window.close_to_hidden(); window.present(); window.refresh(); self.drain(.2)
        self.assertEqual(window.period, "7d")
        self.assertEqual(window.period_menu.get_selected(), 1)

    def records(self, period="7d"):
        now = self.sample["nowMs"]
        count, size = {"24h": (24, 3_600_000), "7d": (7, 86_400_000), "30d": (30, 86_400_000)}[period]
        start = now // size * size - (count - 1) * size
        return [record for record in self.sample["messages"] + self.extra if record[3] >= start]

    @staticmethod
    def labels(widget):
        found, child = [], widget.get_first_child()
        while child is not None:
            if isinstance(child, asb.Gtk.Label) and child.get_visible():
                found.append(child.get_label())
            found.extend(MessagesWindowCheck.labels(child))
            child = child.get_next_sibling()
        return found

    def tree(self, widget):
        found, child = [widget], widget.get_first_child()
        while child is not None:
            found += self.tree(child)
            child = child.get_next_sibling()
        return found

    def test_a_pair_thread_and_escape(self):
        window = self.window()
        key = ("release-plan", "parser-review")
        proxy = window.table.proxies[("chord", key)]
        self.assertTrue(proxy.key_pressed(None, asb.Gdk.KEY_Return, 0, 0))
        self.drain(.3)
        self.assertEqual(window.ledger.get_visible_child_name(), "thread")
        self.assertEqual(window.thread_route.get_label(), "release-plan ⇄ parser-review")
        mine = [record for record in self.records() if {record[1], record[2]} == set(key)]
        forward = sum(record[1] == "release-plan" for record in mine)
        self.assertEqual(window.thread_counts.get_label(), f"→ {forward}  ← {len(mine) - forward}")
        self.assertEqual(len(mine), 139)
        self.assertEqual(self.labels(window.thread_list)[0], "Newest 60 of 139")
        self.assertEqual(list(window.thread_blocks), [record[0] for record in mine[-60:]])
        last = window.thread_blocks[mine[-1][0]]
        self.assertEqual(self.labels(last)[-1], mine[-1][6])
        self.assertEqual(last.get_halign(), asb.Gtk.Align.START if mine[-1][1] == "release-plan" else asb.Gtk.Align.END)
        self.assertIn("/api/activity/thread?period=7d&a=release-plan&b=parser-review", self.routes)
        self.assertIn(asb.day_line(mine[-1][3], self.sample["nowMs"]), self.labels(window.thread_list))
        # A pair with no local endpoint shows no text.
        window.open_thread("pair", ("parser-review", "render-farm"))
        self.assertTrue(window.thread_blocks)
        self.assertTrue(all(self.labels(block)[-1] == "Text not available" for block in window.thread_blocks.values()))
        self.assertEqual({block.get_last_child().get_tooltip_text() for block in window.thread_blocks.values()}, {"ASB has no copy of this text."})
        self.assertTrue(window.window_key(None, asb.Gdk.KEY_Escape, 0, 0))
        self.drain(.3)
        self.assertEqual(window.thread["key"], key)
        window.window_key(None, asb.Gdk.KEY_Escape, 0, 0)
        self.assertEqual(window.ledger.get_visible_child_name(), "stats")
        self.assertIsNone(window.thread)
        # A click on an empty part of the table closes a thread too.
        window.open_thread("pair", key)
        window.table.clicked(None, 1, window.table.geometry["cx"], window.table.geometry["cy"])
        self.assertIsNone(window.thread)

    def test_show_session_opens_and_seats_the_session(self):
        window = self.window()
        outside = next(seat_id for seat_id in window.view["circle"] if seat_id not in window.view["seated"])
        window.show_session(outside)
        self.drain(.6)
        self.assertEqual(window.ledger.get_visible_child_name(), "thread")
        self.assertIn(outside, window.view["seated"])
        self.assertEqual(len(window.view["seated"]), 12)
        self.assertIn(("pin", outside), window.table.proxies)
        self.assertIn(f"/api/activity/thread?period=7d&seat={outside}", self.routes)
        window.show_session("parser-review")
        self.drain(.6)
        self.assertEqual(window.thread_route.get_label(), "parser-review")
        # The count line adds the not-sent messages of the session in the error text color.
        self.assertEqual(window.thread_counts.get_text(), "Outgoing 81 · 1 not sent   Incoming 109")
        self.assertIn(f'<span foreground="{asb.status_text_on(window.palette, "not-sent", window.palette["win"])}">1 not sent</span>',
                      window.thread_counts.get_label())
        self.assertTrue(window.table.proxies[("pin", "parser-review")].has_focus())
        # The other blocks go in at idle: wait for all of them, so the first block is the oldest message.
        self.drain_until(lambda: not window.thread_steps_left())
        first = next(iter(window.thread_blocks))
        record = next(record for record in self.records() if record[0] == first)
        self.assertEqual(self.labels(window.thread_blocks[first])[0], ("To " + record[2]) if record[1] == "parser-review" else ("From " + record[1]))
        # A card with no message in the period.
        window.show_session("not-in-reply", "Write the API examples")
        self.assertEqual(window.thread_route.get_label(), "Write the API examples")
        self.assertEqual(window.thread_counts.get_text(), "Outgoing 0   Incoming 0")
        self.assertEqual(self.labels(window.thread_list), ["No messages in 7 days."])
        window.show_session("not-in-reply")
        self.assertEqual(window.thread_route.get_label(), "This session")
        # Before the first reply, the window waits.
        later = self.window(refresh=False)
        later.show_session("docs")
        self.assertIsNone(later.thread)
        later.refresh()
        self.assertEqual(later.thread["key"], "docs")
        self.assertEqual(later.thread_route.get_label(), "docs")

    def texts(self, box):
        """The shown text of each visible label, with no markup."""
        return [widget.get_text() for widget in self.tree(box)[1:] if isinstance(widget, asb.Gtk.Label) and widget.get_visible()]

    def thread_page_back(self, window):
        head = window.ledger.get_child_by_name("thread").get_first_child()
        return head.get_first_child().get_first_child()

    def all_labels(self, window):
        return [widget.get_label() for widget in self.tree(window) if isinstance(widget, asb.Gtk.Label) and widget.get_mapped()]

    def test_the_window_opens_on_the_totals_and_reads_no_thread_before_a_click(self):
        window = self.window()
        self.assertEqual(window.ledger.get_visible_child_name(), "stats")
        self.assertIsNone(window.thread)
        self.assertIsNone(window.thread_list.get_first_child())
        self.assertEqual(self.routes, ["/api/activity/messages?period=7d"])
        # The report has no text, as from the engine: the reply key, the lights, and the center work without it.
        self.assertFalse(any("text" in record for record in window.data["messages"]))
        # No message text shows before a thread opens: the center has only the route of the newest message.
        texts = {record[6] for record in self.records() if record[6]}
        self.assertFalse(texts & set(self.all_labels(window)))
        self.assertEqual(self.labels(window.table.center)[1], "docs \u2192\u00a0release-plan")
        # Focus, hover, a period change, and a new message open nothing.
        window.table.proxies[("pin", "docs")].grab_focus()
        window.table.pointer_moved(None, *window.table.chords[0]["table"][0][32])
        window.table.pointer_left()
        window.set_period("24h"); self.drain(.2)
        self.extra = [["m-quiet", "docs", "release-plan", self.sample["nowMs"] - 1000, "accepted", "", "Quiet text."]]
        window.refresh(); self.drain(.2)
        self.assertIsNone(window.thread)
        self.assertEqual(window.ledger.get_visible_child_name(), "stats")
        self.assertFalse([route for route in self.routes if route.startswith("/api/activity/thread")])

    def test_each_opener_shows_the_thread_and_escape_or_back_shows_the_totals(self):
        window = self.window()
        table = window.table
        pair = ("release-plan", "parser-review")
        middle = next(chord for chord in table.chords if chord["key"] == pair)["table"][0][32]
        pin = asb.table_point(table.geometry, table.geometry["Rp"], table.geometry["seat"]["docs"])
        label = next(seat_id for seat_id, item in table.labels.items() if item["shown"])
        box = table.labels[label]["box"]
        recent = window.view["recent"][0]
        circle = window.view["circle"]
        openers = (("chord click", lambda: table.clicked(None, 1, *middle), ("pair", pair)),
                   ("pin click", lambda: table.clicked(None, 1, *pin), ("session", "docs")),
                   ("seat label click", lambda: table.clicked(None, 1, (box[0] + box[2]) / 2, (box[1] + box[3]) / 2), ("session", label)),
                   ("Recent row", lambda: window.recent_rows[0].emit("clicked"), ("pair", tuple(sorted((recent["from"], recent["to"]), key=circle.index)))),
                   ("Enter on a pin", lambda: table.proxies[("pin", "parser-review")].key_pressed(None, asb.Gdk.KEY_Return, 0, 0), ("session", "parser-review")),
                   ("Space on a chord", lambda: table.proxies[("chord", pair)].key_pressed(None, asb.Gdk.KEY_space, 0, 0), ("pair", pair)))
        for index, (name, opener, (kind, key)) in enumerate(openers):
            with self.subTest(opener=name):
                self.routes.clear()
                opener(); self.drain(.3)
                self.assertEqual((window.thread["kind"], window.thread["key"]), (kind, key))
                self.assertEqual(window.ledger.get_visible_child_name(), "thread")
                query = f"a={key[0]}&b={key[1]}" if kind == "pair" else f"seat={key}"
                self.assertEqual(self.routes, [f"/api/activity/thread?period=7d&{query}"])
                texts = [self.labels(block)[-1] for block in window.thread_blocks.values()]
                reply = self.fetch(self.routes[0])
                self.assertTrue(texts)
                self.assertEqual(texts, [record["text"] if record["text"] is not None else "Text not available" for record in reply["messages"]])
                if index % 2:
                    self.thread_page_back(window).emit("clicked")
                else:
                    self.assertTrue(window.window_key(None, asb.Gdk.KEY_Escape, 0, 0))
                self.drain(.3)
                self.assertIsNone(window.thread)
                self.assertEqual(window.ledger.get_visible_child_name(), "stats")
        back = self.thread_page_back(window)
        self.assertEqual(back.get_tooltip_text(), "Back to the overview (Esc)")
        self.assert_accessible_label(back, "Back to the overview")

    def test_names_texts_and_reasons_come_from_the_reply(self):
        now = self.sample["nowMs"]
        long_text = ("Check the guide and keep the release steps in order. " * 11 + "\n\n") * 2
        self.extra = [["m-long", "docs", "release-plan", now - 4000, "accepted", "", long_text],
                      ["m-in", "unknown:laptop", "docs", now - 3000, "held", "", "From a helper.", "beta-helper", ""],
                      ["m-out", "docs", "unknown:laptop", now - 2000, "written", "", "To a helper.", "", "gamma-helper"],
                      ["m-off", "unknown:laptop", "docs", now - 1000, "not-sent", "Machine offline", None, "beta-helper", ""]]
        window = self.window()
        # The center: the route with the name from the message, with no thread read.
        self.assertEqual(self.texts(window.table.center)[1:3], ["beta-helper \u2192\u00a0docs", f"{asb.format_clock(now - 1000)} · Not sent · Desk was not reachable"])
        self.assertEqual(self.routes, ["/api/activity/messages?period=7d"])
        self.assertEqual([self.labels(row)[1] for row in window.recent_rows[:4]],
                         ["beta-helper \u2192 docs", "docs \u2192 gamma-helper", "beta-helper \u2192 docs", "docs \u2192 release-plan"])
        self.assertEqual(window.recent_rows[0].get_child().get_last_child().get_prev_sibling().get_tooltip_text(), "Not sent · Desk was not reachable")
        # The thread of the session: sender lines, status marks, and texts.
        window.show_session("docs"); self.drain(.3)
        blocks = window.thread_blocks
        self.assertEqual(self.labels(blocks["m-off"]), ["From beta-helper", asb.format_clock(now - 1000), "Not sent · Desk was not reachable", "Text not available"])
        self.assertTrue(blocks["m-off"].get_last_child().has_css_class("asb-dim"))
        self.assertEqual(self.labels(blocks["m-out"]), ["To gamma-helper", asb.format_clock(now - 2000), "No receipt", "To a helper."])
        self.assertEqual(self.labels(blocks["m-in"]), ["From beta-helper", asb.format_clock(now - 3000), "On hold", "From a helper."])
        # Accepted shows no mark; the text keeps its line breaks, wraps, and can be selected.
        self.assertEqual(self.labels(blocks["m-long"]), [asb.format_clock(now - 4000), long_text])
        text = blocks["m-long"].get_last_child()
        self.assertFalse(text.has_css_class("asb-dim"))
        self.assertEqual((text.get_wrap(), text.get_wrap_mode(), text.get_selectable(), text.get_width_chars()),
                         (True, asb.Pango.WrapMode.WORD_CHAR, True, 20))
        self.assertLessEqual(blocks["m-long"].get_width(), window.thread_list.get_width())
        self.assertNotIn("Body not shared", self.all_labels(window))

    def test_escape_on_the_dashboard_closes_the_window(self):
        window = self.window()
        window.open_thread("pair", ("release-plan", "parser-review"))
        self.assertTrue(window.window_key(None, asb.Gdk.KEY_Escape, 0, 0))
        self.assertIsNone(window.thread)
        self.assertFalse(window.closed)
        # A new press (a key release came after the last one) 400 ms or more after the Escape that closed the thread.
        window.escape_key_released(None, asb.Gdk.KEY_Escape, 0, 0)
        window.thread_closed_at -= .4
        self.assertTrue(window.window_key(None, asb.Gdk.KEY_Escape, 0, 0))
        self.drain(.1)
        self.assertTrue(window.closed or not window.get_visible())
        # Alt+Left on the dashboard does nothing.
        other = self.window()
        self.assertFalse(other.window_key(None, asb.Gdk.KEY_Left, 0, asb.Gdk.ModifierType.ALT_MASK))
        self.assertFalse(other.window_key(None, asb.Gdk.KEY_Left, 0, 0))

    def test_an_empty_period_shows_the_machines_and_a_way_to_a_longer_period(self):
        self.sample = dict(self.sample, messages=[])
        window = self.window(period="24h")
        table = window.table
        self.assertEqual(table.pins, {})
        self.assertEqual(set(table.geometry["mach"]), {"desk", "laptop", "studio"})
        self.assertEqual([entries[0]["layout"].get_text() for entries in table.machine_items.values()], ["Desk", "Laptop", "Studio"])
        snapshot = asb.Gtk.Snapshot()
        asb.Gtk.WidgetPaintable.new(table).snapshot(snapshot, table.get_width(), table.get_height())
        self.assertIsNotNone(snapshot.to_node())
        self.assertTrue(table.center.get_visible())
        self.assertEqual(self.texts(table.center), ["No messages in the last 24 hours", "When an agent sends a message to another session with ASB\u00a0Bridge, it shows here.",
                                                    "Show the last 7 days"])
        # The block of the Usage empty page: the dim icon (96 px, or 128 px in a disc of 520 px or more), the bold title on at most
        # 2 lines, the hint, and the pill.
        icon = self.tree(table.center)[1]
        size = 128 if 2 * table.geometry["Rc"] >= 520 else 96
        self.assertEqual((icon.get_icon_name(), icon.get_pixel_size(), icon.has_css_class("asb-dim")), ("asb-messages-symbolic", size, True))
        title = self.tree(table.center)[2]
        self.assertTrue(title.has_css_class("asb-msg-empty-title"))
        self.assertIn(".asb-msg-empty-title { font-size: 20px; font-weight: 700; }", window.palette_css(window.palette))
        self.assertEqual((title.get_lines(), title.get_ellipsize()), (2, asb.Pango.EllipsizeMode.END))
        self.assertTrue(title.get_wrap())
        # The thin band (8 px) and the disc that takes the free radius inside it (less 24 px).
        geometry = table.geometry
        self.assertEqual((geometry["Ro"] - geometry["Ri"], geometry["Rc"]), (8, geometry["Ri"] - 24))
        self.assertEqual(table.center.get_layout_manager().gap, 12)
        hint = next(widget for widget in self.tree(table.center) if isinstance(widget, asb.Gtk.Label) and widget.get_wrap() and widget.has_css_class("asb-dim"))
        self.assertEqual(hint.get_max_width_chars(), 52)
        button = next(widget for widget in self.tree(table.center) if isinstance(widget, asb.Gtk.Button))
        self.assertEqual(button.get_label(), "Show the last 7 days")
        self.assertTrue(button.has_css_class("suggested-action") and button.has_css_class("pill"))
        # The pill keeps 12 px or more from the disc edge.
        found, bounds = button.compute_bounds(table)
        self.assertTrue(found)
        corners = [(x, y) for x in (bounds.get_x(), bounds.get_x() + bounds.get_width()) for y in (bounds.get_y(), bounds.get_y() + bounds.get_height())]
        self.assertLessEqual(max(math.hypot(x - geometry["cx"], y - geometry["cy"]) for x, y in corners), geometry["Rc"] - 12 + .5)
        self.assertFalse(window.ledger.get_visible())
        self.assertEqual(window.table.get_width(), window.get_width())
        self.assertEqual([widget.get_visible() for widget in (window.share, window.legend, window.recent_section, window.machines_section, window.apps_section)],
                         [False] * 5)
        self.assertEqual(window.total.get_visible_child().get_label(), "0")
        self.assertFalse(window.not_sent.get_visible())
        button.emit("clicked"); self.drain(.3)
        self.assertEqual(window.period, "7d")
        self.assertEqual(self.texts(table.center)[0], "No messages in the last 7 days")
        self.assertEqual(next(widget for widget in self.tree(table.center) if isinstance(widget, asb.Gtk.Button)).get_label(), "Show the last 30 days")
        window.set_period("30d"); self.drain(.3)
        self.assertFalse(any(isinstance(widget, asb.Gtk.Button) for widget in self.tree(table.center)))
        self.assertEqual(self.texts(table.center)[0], "No messages in the last 30 days")

    def test_without_gsk_paths_nothing_is_drawn(self):
        with patch.object(asb, "ACTIVITY_PATHS", False):
            window = self.window()
            self.assertTrue(window.paths_note.get_visible())
            self.assertEqual(window.table.proxies, {})
            self.assertFalse(window.table.center.get_visible())
            self.assertEqual(window.total.get_visible_child().get_label(), "479")
            snapshot = asb.Gtk.Snapshot()
            asb.Gtk.WidgetPaintable.new(window.table).snapshot(snapshot, window.table.get_width(), window.table.get_height())
            self.assertIsNone(snapshot.to_node())


@unittest.skipUnless(asb.Gtk.init_check(), "A GTK display is not available.")
class BoardWindowsCheck(ActivityFixture, unittest.TestCase):
    """The Board side of Messages and Usage: the icon-only toolbar, the main menu, the keys, the row panel, the tray event, and the sizes."""
    snapshot_window = WidgetCheck.snapshot_window
    fetch = MessagesWindowCheck.fetch
    USAGE = UsageWindowCheck.REPLIES
    REAL_KEYS = bool(shutil.which("xdotool")) and os.environ.get("DISPLAY") in (":9", ":10")

    def setUp(self):
        directory = tempfile.TemporaryDirectory(prefix="asb-board-windows-test-")
        self.addCleanup(directory.cleanup)
        self.directory = Path(directory.name)
        patcher = patch.object(asb, "THEME_PATH", self.directory / "theme.json")
        patcher.start()
        self.addCleanup(patcher.stop)
        settings = asb.Gtk.Settings.get_default()
        self.addCleanup(settings.set_property, "gtk-font-name", settings.get_property("gtk-font-name"))
        settings.set_property("gtk-font-name", "Cantarell 11")
        self.addCleanup(settings.set_property, "gtk-enable-animations", settings.get_property("gtk-enable-animations"))
        settings.set_property("gtk-enable-animations", False)
        self.sample = json.loads(MessagesWindowCheck.SAMPLE.read_text())
        self.extra, self.routes = [], []
        # The activity windows read the synthetic sample replies, never the network.
        classes = {"messages": lambda application, base: asb.MessagesWindow(application, base, fetch=self.fetch),
                   "usage": lambda application, base: asb.UsageWindow(application, base,
                                                                      fetch=lambda route: copy.deepcopy(self.USAGE[route.rsplit("=", 1)[1]]))}
        patcher = patch.dict(asb.ACTIVITY_WINDOW_CLASSES, classes)
        patcher.start()
        self.addCleanup(patcher.stop)
        self.addCleanup(self.close_windows)
        self.warnings = len(GTK_WARNINGS)
        self.addCleanup(lambda: self.assertEqual(GTK_WARNINGS[self.warnings:], []))
        self.output = os.environ.get("ASB_NATIVE_TEST_SNAPSHOTS")

    def board(self, dashboard=None):
        window = self.snapshot_window()
        if dashboard is not None:
            window.apply_dashboard(dashboard, None)
        window.present(); window.set_focus(None); self.drain(.3)
        return window

    def resize(self, window, width):
        border = window.get_default_size().width - window.get_width()
        window.set_default_size(width + border, 420); self.drain(.3); window.check_geometry(); self.drain(.1)
        self.assertEqual(window.get_width(), width)

    def keys(self, *args, wait=.15):
        subprocess.run(["xdotool", *args], check=True)
        self.drain(wait)

    def focus(self, window):
        import gi
        gi.require_version("GdkX11", "4.0")
        from gi.repository import GdkX11  # noqa: F401  The X11 surface gives the window ID for the key focus.
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        self.drain(.3)

    def shot(self, widget, name):
        if self.output:
            self.drain(.15)
            self.capture(widget, Path(self.output) / name)

    def held_click(self, widget, window):
        from gi.repository import GdkX11
        position = subprocess.run(["xdotool", "getmouselocation", "--shell"], check=True, capture_output=True, text=True).stdout
        x, y = [line.split("=")[1] for line in position.splitlines()[:2]]
        self.addCleanup(self.keys, "mousemove", x, y)
        found, bounds = widget.compute_bounds(window)
        self.assertTrue(found)
        left, top = window.get_surface_transform()
        self.keys("mousemove", "--window", str(GdkX11.X11Surface.get_xid(window.get_surface())),
                  str(int(bounds.origin.x + bounds.size.width / 2 + left)),
                  str(int(bounds.origin.y + bounds.size.height / 2 + top)))
        self.keys("mousedown", "1", wait=.12)
        self.keys("mouseup", "1", wait=.3)

    @unittest.skipUnless(REAL_KEYS, "Real pointer clicks need xdotool and DISPLAY=:9 or :10")
    def test_one_pointer_click_opens_a_matching_card_while_searching(self):
        activation = patch.object(asb.SwitchboardWindow, "open_row", autospec=True, side_effect=asb.SwitchboardWindow.open_row)
        activated = activation.start()
        self.addCleanup(activation.stop)
        window = self.board()
        self.resize(window, 900)
        self.focus(window)
        window.set_focus(None)
        self.keys("key", "a", "c", wait=.3)
        self.assertEqual(window.search.get_text(), "ac")
        self.assertTrue(window.row_order)
        card = window.focus_widgets[window.row_order[0]]
        self.assertTrue(card.get_parent().get_activate_on_single_click())
        with patch.object(asb, "request_async") as opened:
            self.held_click(card.asb_title_label, window)
            requests = [call for call in opened.call_args_list if call.args[1].endswith("/open")]
            self.assertEqual(len(requests), 1, "One click on a matching card must open it")
            self.assertEqual(requests[0].args[1], "/api/threads/" + card.asb_thread["id"] + "/open")
            activated.assert_called_once_with(window, card.get_parent(), card)
        self.assertEqual(window.search.get_text(), "ac")
        self.assertTrue(window.search_row.get_reveal_child())

    @unittest.skipUnless(REAL_KEYS, "Real pointer clicks need xdotool and DISPLAY=:9 or :10")
    def test_clear_icon_resets_search_and_all_filters_with_one_render(self):
        window = self.board()
        self.resize(window, 900)
        self.focus(window)
        window.pending, window.archived, window.show_all_cards = True, True, True
        window.states, window.profiles = {"waiting"}, {"|codex"}
        window.open_search()
        window.search.set_text("ac"); self.drain(.4)
        clear = next(child for child in descendants(window.search)
                     if isinstance(child, asb.Gtk.Image) and child.get_icon_name() == "edit-clear-symbolic")
        self.assertTrue(clear.get_mapped())
        with patch.object(window, "render", wraps=window.render) as rendered:
            self.held_click(clear, window)
            # One render for the filters, and one layout when the hidden search row gives its height back to the board.
            self.assertEqual(rendered.call_args_list, [call(), call(reveal_focus=True)])
        self.assertEqual(window.search.get_text(), "")
        self.assertFalse(window.search_expanded or window.search_row.get_reveal_child())
        self.assertFalse(window.filters_active() or window.show_all_cards or window.drawer_view or window.drawer_only.get_active())
        self.assertIs(window.get_focus(), window.search_button)

    @staticmethod
    def group_dashboard():
        """Made-up rows: this machine, Laptop with five profiles (two Claude Desktop Code profiles), and Studio with one."""
        dashboard = mock_dashboard()
        dashboard["providers"] = [{"provider": "codex", "id": "codex", "label": "Codex", "color": "#8296b4"},
                                  {"provider": "claude-desktop-code", "id": "claude-desktop-code", "label": "Claude Desktop Code"}]
        remote = (("laptop", "Laptop", "codex", "codex", "Codex"), ("laptop", "Laptop", "claude-desktop-code", "work", "Work"),
                  ("laptop", "Laptop", "claude-desktop-code", "home", "Home"), ("laptop", "Laptop", "opencode", "opencode", "OpenCode"),
                  ("laptop", "Laptop", "pi", "pi", "Pi"), ("studio", "Studio", "codex", "codex", "Codex"))
        for index, (machine, name, provider, source, source_label) in enumerate(remote):
            dashboard["threads"].append({"id": f"remote-{index}", "provider": provider, "title": f"Remote task {index}", "cwd": "/example/remote",
                                         "projectName": "remote", "state": "idle", "canOpen": False, "updatedAtMs": NOW - index * 1000,
                                         "remote": True, "machineId": machine, "machineName": name, "sourceId": source, "sourceLabel": source_label})
        return dashboard

    def test_filter_only_button_shows_one_profile_and_keeps_the_popover_open(self):
        window = self.board(self.group_dashboard())
        window.states, window.archived = {"idle"}, True
        window.profiles.update({"|codex", "studio|codex"})
        window.filter_changed()
        window.open_filters_popover(); self.drain(.2)
        check = window.filter_popover_rows["profile:laptop|work"]
        line = check.get_parent()
        only = line.asb_only
        # The Only button is a sibling of the check, never inside it; it takes its width also while it is not shown.
        self.assertIs(only.get_parent(), line)
        self.assertIsNone(only.get_ancestor(asb.Gtk.CheckButton))
        self.assertTrue(check.get_hexpand() and only.has_css_class("asb-filter-only") and only.has_css_class("flat"))
        self.assertGreater(only.get_width(), 0)
        self.assert_accessible_label(only, "Show only Work")
        # The app group row has no Only button; each profile row has one.
        self.assertNotIsInstance(window.filter_popover_rows["app:laptop:claude-desktop-code"].get_parent().get_last_child(), asb.Gtk.Button)
        self.assertTrue(all(getattr(row.get_parent(), "asb_only", None) for action, row in window.filter_popover_rows.items()
                            if action.startswith("profile:")))
        def only_ink():
            # The highest alpha in the Only button's place of the rendered row: 0 while the button is not shown.
            data, stride = self.pixels(line)
            found, bounds = only.compute_bounds(line)
            self.assertTrue(found)
            left, right = round(bounds.origin.x), round(bounds.origin.x + bounds.size.width)
            top, bottom = round(bounds.origin.y), round(bounds.origin.y + bounds.size.height)
            return max(data[y * stride + x * 4 + 3] for y in range(top, bottom) for x in range(left, right))
        if shutil.which("xdotool"):
            # The pointer must not hover the row.
            subprocess.run(["xdotool", "mousemove", "9999", "9999"], check=True)
        window.filter_popover_rows["profile:|codex"].grab_focus(); self.drain(.1)
        hidden_ink = only_ink()
        # By keyboard: the Only button shows while its row has the focus, and is the next focus stop after its check.
        self.assertTrue(check.grab_focus()); self.drain(.1)
        self.assertGreater(only_ink(), hidden_ink)
        self.assertEqual(hidden_ink, 0)
        self.assertTrue(window.filter_popover_key(None, asb.Gdk.KEY_Down, 0, 0))
        self.assertIs(window.get_focus(), only)
        with patch.object(window, "sync_filter_chips", wraps=window.sync_filter_chips) as chips, \
                patch.object(window, "render", wraps=window.render) as rendered:
            only.emit("clicked"); self.drain(.2)
            chips.assert_called_once_with()
            rendered.assert_called_once_with()
        self.assertEqual(window.profiles, {"laptop|work"})
        self.assertEqual((window.states, window.archived), ({"idle"}, True))
        self.assertTrue(window.filter_popover.get_visible())
        self.assertTrue(check.get_active())
        self.assertFalse(window.filter_popover_rows["profile:|codex"].get_active() or window.filter_popover_rows["profile:studio|codex"].get_active())
        self.assertTrue(window.filter_popover_rows["app:laptop:claude-desktop-code"].get_inconsistent())
        self.assertEqual(window.row_order, ["remote-1"])

    def test_filter_machine_sections_fold_and_the_board_keeps_the_fold(self):
        layout = self.directory / "layout.json"
        # A machine that left the group is dropped at the next save.
        layout.write_text(json.dumps({"version": 1, "columnWidth": 240, "foldedMachines": ["gone"]}))

        def make_board():
            window = asb.SwitchboardWindow(self.application, "http://127.0.0.1:1", self.group_dashboard(), theme_path=False, layout_path=layout)
            self.addCleanup(window.close)
            window.present(); window.set_focus(None); self.drain(.3)
            window.open_filters_popover(); self.drain(.2)
            return window

        def expanded(widget, value):
            error = self.gtk_state(self.capsule_pointer(widget.__gpointer__, None), int(asb.Gtk.AccessibleState.EXPANDED), ctypes.c_int(value))
            if error:
                message = ctypes.string_at(error).decode()
                self.g_free(error)
                self.fail(message)

        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        window = make_board()
        heads = {head.asb_machine: head for head in window.filter_machine_heads}
        self.assertEqual(list(heads), ["", "laptop", "studio"])
        laptop = heads["laptop"]
        self.assert_accessible_label(laptop, "Laptop")
        self.assertEqual([laptop.asb_count.get_label(), heads["studio"].asb_count.get_label()], ["5", "1"])
        self.assertEqual(laptop.asb_chevron.get_icon_name(), "pan-down-symbolic")
        expanded(laptop, 1)
        self.assertTrue(all(row.get_visible() for row in laptop.asb_rows))
        window.filter_popover_rows["profile:laptop|pi"].set_active(True); self.drain(.1)
        self.assertEqual(laptop.asb_count.get_label(), "1 of 5")
        self.assertTrue(laptop.get_focusable())
        laptop.emit("clicked"); self.drain(.2)
        # Five profile rows and the Claude Desktop Code app row.
        self.assertEqual(len(laptop.asb_rows), 6)
        self.assertFalse(any(row.get_visible() for row in laptop.asb_rows))
        self.assertTrue(all(row.get_visible() for row in heads["studio"].asb_rows))
        self.assertEqual(laptop.asb_chevron.get_icon_name(), "pan-end-symbolic")
        expanded(laptop, 0)
        self.assertEqual(json.loads(layout.read_text())["foldedMachines"], ["laptop"])
        self.assertEqual(window.profiles, {"laptop|pi"})
        self.assertTrue(window.filter_popover.get_visible())
        window.close(); self.drain(.2)
        # A new board with the same layout file starts with Laptop folded.
        window = make_board()
        self.assertEqual(window.folded_machines, {"laptop"})
        laptop = next(head for head in window.filter_machine_heads if head.asb_machine == "laptop")
        self.assertFalse(any(row.get_visible() for row in laptop.asb_rows))
        expanded(laptop, 0)
        laptop.emit("clicked"); self.drain(.2)
        self.assertTrue(all(row.get_visible() for row in laptop.asb_rows))
        expanded(laptop, 1)
        self.assertNotIn("foldedMachines", json.loads(layout.read_text()))

    def test_filter_popover_with_one_machine_has_no_fold_header(self):
        dashboard = self.group_dashboard()
        dashboard["threads"] = [row for row in dashboard["threads"] if not row.get("remote")]
        window = self.board(dashboard)
        window.open_filters_popover(); self.drain(.2)
        self.assertEqual(window.filter_machine_heads, [])
        self.assertTrue(window.filter_popover_rows["profile:|codex"].get_parent().asb_only.get_visible())
        self.assertFalse([widget for widget in descendants(window.filter_popover.get_child())
                          if isinstance(widget, asb.Gtk.Button) and not widget.has_css_class("asb-filter-only")
                          and widget is not window.filter_popover_rows["clear"]])

    @unittest.skipUnless(REAL_KEYS, "Real keys need xdotool and DISPLAY=:9 or :10")
    def test_escape_resets_filters_but_editing_and_popover_escape_do_not(self):
        window = self.board()
        self.focus(window)
        # Filters alone, All cards alone, and Drawer alone also make Escape reset.
        for field, value in (("pending", True), ("states", {"working"}), ("profiles", {"|codex"}),
                             ("archived", True), ("show_all_cards", True), ("drawer_view", True)):
            with self.subTest(field=field):
                setattr(window, field, value)
                window.drawer_only.set_active(window.drawer_view)
                window.filter_changed(); self.drain(.2)
                self.assertFalse(window.search.get_text() or window.search_expanded)
                with patch.object(window, "render", wraps=window.render) as rendered:
                    self.keys("key", "Escape")
                    rendered.assert_called_once_with()
                self.assertFalse(window.filters_active() or window.show_all_cards or window.drawer_view)
                self.assertFalse(window.drawer_only.get_active())
        window.pending, window.archived, window.show_all_cards = True, True, True
        window.states, window.profiles = {"waiting"}, {"|codex"}
        window.open_search()
        self.keys("key", "a")
        self.keys("key", "BackSpace")
        self.assertEqual(window.search.get_text(), "")
        self.assertTrue(window.pending and window.archived and window.show_all_cards)
        self.assertEqual((window.states, window.profiles), ({"waiting"}, {"|codex"}))
        self.assertTrue(window.search_expanded)
        self.keys("key", "a")
        window.open_filters_popover(); self.drain(.2)
        self.keys("key", "Escape")
        self.assertFalse(window.filter_popover.get_visible())
        self.assertEqual(window.search.get_text(), "a")
        self.assertTrue(window.pending and window.archived and window.show_all_cards)
        self.assertEqual((window.states, window.profiles), ({"waiting"}, {"|codex"}))
        for popup in (lambda: window.menu_button.popup(),
                      lambda: window.show_context(window.focus_widgets[window.row_order[0]])):
            popup(); self.drain(.2)
            self.keys("key", "Escape")
            self.assertFalse(window.menu_button.get_popover().get_visible())
            self.assertTrue(window.context_menu is None or not window.context_menu.get_visible())
            self.assertEqual(window.search.get_text(), "a")
            self.assertTrue(window.pending and window.archived and window.show_all_cards)
            self.assertEqual((window.states, window.profiles), ({"waiting"}, {"|codex"}))
        window.open_search(); self.drain(.1)
        with patch.object(window, "render", wraps=window.render) as rendered:
            self.keys("key", "Escape")
            # One render for the filters, and one layout when the hidden search row gives its height back to the board.
            self.assertEqual(rendered.call_args_list, [call(), call(reveal_focus=True)])
        self.assertEqual(window.search.get_text(), "")
        self.assertFalse(window.search_expanded or window.filters_active() or window.show_all_cards)
        self.assertFalse(window.window_key(None, asb.Gdk.KEY_Escape, 0, 0))

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_main_menu_no_grab_escape_focus_inactive_unmap_and_close(self):
        window = self.snapshot_window()
        window.present(); self.drain(.4)
        def opened():
            window.menu_button.popup()
            return window.menu_button.get_popover()
        self.check_popover_lifetime(window, opened, window.menu_button, window.search_button)

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_main_menu_outside_held_click_opens_card_once(self):
        window = self.snapshot_window()
        window.set_default_size(1000, 700)
        window.present(); self.drain(.4)
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        window.menu_button.popup(); self.drain(.3)
        with patch.object(asb, "request_async") as request:
            self.held_popover_click(window, window.focus_widgets[window.row_order[0]])
            self.assertFalse(window.menu_button.get_popover().get_visible())
            request.assert_called_once()
            self.assertTrue(request.call_args.args[1].endswith("/open"))

    @unittest.skipUnless(shutil.which("xdotool") and os.environ.get("DISPLAY") in (":9", ":10"),
                         "Real keys and clicks need xdotool and DISPLAY=:9 or :10")
    def test_main_menu_items_accept_one_held_click(self):
        preferences = self.enterContext(patch.object(asb.SwitchboardWindow, "open_preferences"))
        window = self.snapshot_window()
        window.present(); self.drain(.4)
        subprocess.run(["xdotool", "windowfocus", str(window.get_surface().get_xid())], check=True)
        with patch.object(self.application, "show_activity") as show:
            for name in ("Messages", "Usage", "Preferences"):
                window.menu_button.popup(); self.drain(.3)
                popup = window.menu_button.get_popover()
                item = next(child for child in descendants(popup) if isinstance(child, asb.Gtk.Label) and child.get_text() == name)
                self.held_popover_click(window, item)
                self.assertFalse(popup.get_visible())
                if name == "Preferences":
                    preferences.assert_called_once()
                else:
                    self.assertEqual(show.call_args.args[0], name.lower())

    def test_every_dropdown_and_profile_combo_has_no_grab(self):
        board = self.board()
        board.open_preferences(); self.drain(.3)
        preferences = board.preferences_window
        with patch.object(asb, "request_async"):
            preferences.show_section("profiles"); self.drain(.3)
            editor = preferences.profiles_editor
            editor.set_form()
            editor.loading, editor.loaded = False, True
            # Adw.Dialog holds its content outside the tree until it is presented.
            editor.present_dialog(); self.drain(.3)
        messages = self.application.show_activity("messages")
        usage = self.application.show_activity("usage")
        self.drain(.4)
        roots = (board, preferences, editor.provider.get_ancestor(asb.Adw.PreferencesPage), messages, usage)
        choices = {widget for root in roots
                   for widget in descendants(root) if isinstance(widget, (asb.Gtk.DropDown, asb.Adw.ComboRow))}
        self.assertEqual(len(choices), 7)
        for choice in choices:
            with self.subTest(choice=choice):
                popups = [widget for widget in descendants(choice) if isinstance(widget, asb.Gtk.Popover)]
                self.assertTrue(popups)
                self.assertTrue(all(not popup.get_autohide() for popup in popups))

    def test_menu_actions_and_keys_open_the_windows_in_every_asb_window(self):
        window = self.board()
        application = self.application
        # Closing hides a window; the next open shows the same window.
        shown_kind = lambda kind: kind in application.activity_windows and application.activity_windows[kind].get_visible()
        application.activate_action("messages", None); self.drain(.3)
        messages = application.activity_windows["messages"]
        self.assertIsInstance(messages, asb.MessagesWindow)
        self.assertTrue(messages.get_visible())
        application.activate_action("messages", None); self.drain(.3)
        self.assertIs(application.activity_windows["messages"], messages)
        self.assertEqual(sum(isinstance(item, asb.MessagesWindow) for item in application.get_windows()), 1)
        messages.close(); self.drain(.3)
        self.assertFalse(shown_kind("messages"))
        window.activate_action("win.preferences", None); self.drain(.3)
        self.assertTrue(window.preferences_window.get_visible())
        window.preferences_window.set_visible(False); self.drain(.2)
        if not self.REAL_KEYS:
            self.skipTest("Real keys need xdotool and DISPLAY=:9 or :10")
        opened = []
        window.open_row = lambda _listing, widget: opened.append(widget.asb_thread["id"])

        def opens(kind, key, target):
            self.focus(target)
            self.keys("key", key, wait=.4)
            self.assertTrue(shown_kind(kind), (kind, key, target))
            shown = application.activity_windows[kind]
            self.assertTrue(shown.get_visible())
            return shown
        opens("messages", "ctrl+m", window).close(); self.drain(.3)
        usage = opens("usage", "ctrl+u", window)
        opens("messages", "ctrl+m", usage).close(); self.drain(.3)
        self.focus(usage)
        self.keys("key", "ctrl+w", wait=.4)
        self.assertFalse(shown_kind("usage"))
        # In the search field the keys open the windows too and type nothing; Ctrl+Shift+U stays the Unicode input.
        self.focus(window)
        window.open_search(); self.drain(.3)
        self.keys("key", "ctrl+m", wait=.4)
        self.assertTrue(shown_kind("messages"))
        self.assertEqual(window.search.get_text(), "")
        application.activity_windows["messages"].close(); self.drain(.3)
        self.focus(window)
        window.open_search(); self.drain(.3)
        self.keys("key", "ctrl+u", wait=.4)
        self.assertTrue(shown_kind("usage"))
        application.activity_windows["usage"].close(); self.drain(.3)
        self.focus(window)
        window.open_search(); self.drain(.2)
        self.keys("key", "ctrl+comma", wait=.4)
        self.assertTrue(window.preferences_window.get_visible())
        window.preferences_window.set_visible(False); self.drain(.2)
        self.focus(window)
        window.open_search(); self.drain(.2)
        self.keys("key", "ctrl+shift+u", wait=.3)
        self.keys("key", "Escape", "Escape", wait=.3)
        self.assertFalse(shown_kind("usage"))
        window.clear_search(); self.drain(.2)
        # Ctrl+, opens Preferences, where Ctrl+U works too; Ctrl+W leaves the Board open.
        self.focus(window)
        self.keys("key", "ctrl+comma", wait=.4)
        preferences = window.preferences_window
        self.assertTrue(preferences.get_visible())
        opens("usage", "ctrl+u", preferences).close(); self.drain(.3)
        preferences.set_visible(False); self.drain(.2)
        self.focus(window)
        self.keys("key", "ctrl+w", wait=.4)
        self.assertTrue(window.get_visible() and not window.closed)
        # Holding Ctrl still shows the card numbers, and Ctrl+1 opens the first card.
        window.focus_widgets[window.row_order[0]].grab_focus(); self.drain(.1)
        self.keys("keydown", "Control_L", wait=.5)
        self.assertTrue(window.numbers_shown)
        self.keys("key", "1", wait=.2)
        self.keys("keyup", "Control_L", wait=.2)
        self.assertEqual(opened, [window.number_keys[0]])
        self.assertFalse(window.numbers_shown)

    def test_closing_a_window_hides_it_and_the_next_open_shows_it_again(self):
        board = self.board()
        streams = []
        stream = lambda *_args: streams.append(Mock()) or streams[-1]
        with patch.object(asb, "EventStream", side_effect=stream), patch.object(asb, "request_async") as request, \
                patch.dict(asb.ACTIVITY_WINDOW_CLASSES, {"messages": asb.MessagesWindow}):
            self.poll_calls.reset_mock()
            self.poll_calls.return_value = 0
            window = self.application.show_activity("messages", seat="docs", title="Update the install guide"); self.drain(.2)
            self.assertEqual((len(streams), request.call_count), (1, 1))
            request.call_args.args[2](self.fetch("/api/activity/messages?period=24h"), None); self.drain(.1)
            self.assertEqual(window.stack.get_visible_child_name(), "data")
            # The thread read goes through request_async too: Show messages opened the session thread.
            self.assertEqual(request.call_args.args[1], "/api/activity/thread?period=24h&seat=docs")
            self.assertEqual(window.ledger.get_visible_child_name(), "thread")
            self.assertEqual(window.thread["key"], "docs")
            css = window.css
            window.close(); self.drain(.2)
            # Hidden, not closed: no stream, no timers, and the thread is closed.
            self.assertFalse(window.get_visible() or window.closed)
            self.assertIs(self.application.activity_windows["messages"], window)
            self.assertIn(window, self.application.get_windows())
            streams[0].close.assert_called_once()
            self.assertIsNone(window.events)
            self.assertIsNone(window.poll_timer)
            self.assertIsNone(window.event_timer)
            self.assertIsNone(window.thread)
            self.assertIsNone(window.table.tick_id)
            # The menu opens the same window: live again, one read, and its last data until the reply.
            self.application.activate_action("messages", None); self.drain(.2)
            self.assertIs(self.application.activity_windows["messages"], window)
            self.assertTrue(window.get_visible())
            self.assertEqual((len(streams), request.call_count), (2, 3))
            self.assertIsNotNone(window.poll_timer)
            # The poll of each open, and the heap trim after the hide.
            self.assertEqual(self.poll_calls.call_count, 3)
            self.assertIn(call(10, self.application.trim_heap), self.poll_calls.call_args_list)
            self.assertEqual(window.stack.get_visible_child_name(), "data")
            self.assertEqual(window.ledger.get_visible_child_name(), "stats")
            self.assertIsNone(window.thread)
            self.assertIs(window.css, css)
            # The board close destroys a hidden window; no request runs after it.
            window.close(); self.drain(.2)
            board.close(); self.drain(.2)
            self.assertTrue(window.closed)
            self.assertNotIn("messages", self.application.activity_windows)
            self.assertNotIn(window, self.application.get_windows())
            window.refresh(); window.poll_tick(); self.drain(.1)
            self.assertEqual(request.call_count, 3)
            self.assertEqual(len(streams), 2)

    def test_a_window_without_a_board_closes_for_good(self):
        board = self.board()
        usage = self.application.show_activity("usage"); self.drain(.2)
        board.close(); self.drain(.2)
        # A shown window stays when the board closes; its own close then destroys it.
        self.assertTrue(usage.get_visible() and not usage.closed)
        usage.close(); self.drain(.2)
        self.assertTrue(usage.closed)
        self.assertNotIn("usage", self.application.activity_windows)

    def test_row_panel_show_messages_opens_the_thread_of_that_session(self):
        rows = [{"id": "docs", "provider": "claude-desktop-code", "providerLabel": "Claude Desktop Code", "title": "Update the install guide",
                 "cwd": "/example/docs", "projectName": "docs", "state": "idle", "canOpen": True, "updatedAtMs": NOW - 360_000, "unread": True},
                {"id": "parser-review", "provider": "codex", "providerLabel": "Codex", "title": "Review   the parser changes",
                 "cwd": "/example/parser-review", "projectName": "parser-review", "state": "working", "canOpen": False,
                 "updatedAtMs": NOW - 120_000, "remote": True, "machineId": "laptop", "machineName": "Laptop", "sourceLabel": "Codex"}]
        window = self.board({"generatedAtMs": NOW, "providers": [], "threads": rows, "persistentUnread": False})
        custom = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}
        window.set_palette(custom); self.drain(.2)
        for identity in ("docs", "parser-review"):
            with self.subTest(identity=identity):
                window.show_context(window.focus_widgets[identity]); self.drain(.3)
                panel = window.context_menu
                # The header and its background line (hidden with no background work), then the main page of the page stack:
                # Open in, Show messages, and a separator.
                root = panel.get_child().get_child()
                self.assertEqual(board_children(root), [panel.asb_title, panel.asb_background, panel.asb_pages])
                self.assertFalse(panel.asb_background.get_visible())
                order = board_children(panel.asb_pages.get_child_by_name("main"))[:3]
                self.assertEqual(order[:2], [panel.asb_open, panel.asb_messages])
                self.assertIsInstance(order[2], asb.Gtk.Separator)
                messages = panel.asb_messages
                self.assertEqual(messages.asb_label.get_label(), "Show messages")
                self.assert_accessible_label(messages, "Show messages")
                self.assertEqual(messages.asb_icon.get_gicon().get_file().get_basename(), "asb-messages-symbolic.svg")
                self.assertTrue(messages.has_css_class("flat") and messages.has_css_class("asb-panel-action"))
                # Sensitive for every row, also the view-only remote row whose Open row is not.
                self.assertTrue(messages.get_sensitive())
                self.assertEqual(panel.asb_open.get_sensitive(), identity == "docs")
                # The new row is in the focus order of the panel keys, between Open in and the actions.
                if identity == "docs":
                    panel.asb_open.grab_focus()
                    keys = SimpleNamespace(get_widget=lambda: panel)
                    self.assertTrue(window.panel_key(keys, asb.Gdk.KEY_Down, 0, 0))
                    self.assertIs(window.get_focus(), messages)
                    self.assertTrue(window.panel_key(keys, asb.Gdk.KEY_Down, 0, 0))
                    self.assertIs(window.get_focus(), next(button for button in panel.asb_actions.values() if button.get_visible()))
                    self.assertTrue(window.panel_key(keys, asb.Gdk.KEY_Up, 0, 0))
                    self.assertIs(window.get_focus(), messages)
                    # The glyph is drawn in the Board text color, as the other ASB glyphs.
                    data, stride = self.pixels(messages.asb_icon)
                    alpha = max(data[3::4])
                    index = data[3::4].index(alpha) * 4
                    color = messages.asb_label.get_color()
                    ink = [round(channel * 255) for channel in (color.red, color.green, color.blue)]
                    self.assertGreater(alpha, 200)
                    self.assertTrue(all(abs(data[index + channel] - ink[channel]) <= 2 for channel in range(3)), (data[index:index + 4], ink))
                    self.shot(panel, "board-row-panel.png")
                    panel.popdown(); self.drain(.3)
                    continue
                title = panel.asb_title.get_label()
                self.assertEqual(title, "Review the parser changes")
                with patch.object(self.application, "show_activity", wraps=self.application.show_activity) as shown:
                    messages.emit("clicked"); self.drain(.3)
                    shown.assert_called_once_with("messages", seat="parser-review", title=title)
                self.assertFalse(panel.get_visible())
                self.assertIsNone(window.context_menu)
                thread = self.application.activity_windows["messages"]
                thread.refresh(); self.drain(.4)
                self.assertEqual((thread.thread["kind"], thread.thread["key"], thread.thread["title"]), ("session", "parser-review", title))
                self.assertEqual(thread.ledger.get_visible_child_name(), "thread")
                self.assertIn("/api/activity/thread?period=24h&seat=parser-review", self.routes)

    def test_tray_event_opens_the_window_only_on_the_board_that_reported_last(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        ready, done, clients = threading.Event(), threading.Event(), []

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.end_headers()
                self.wfile.flush()
                ready.wait(2)
                board = clients[0]
                for data in ('{"window":"messages","clientId":"another-board"}', '{"window":"board","clientId":"%s"}' % board,
                             '["usage"]', '{"window":"messages"}', '{"window":"usage","clientId":"%s"}' % board):
                    self.wfile.write(f"event: show-window\ndata: {data}\n\n".encode())
                self.wfile.flush()
                done.wait(3)

            def log_message(self, *_args):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
            thread.start()
            self.addCleanup(lambda: (done.set(), server.shutdown(), thread.join(1)))
            base = f"http://127.0.0.1:{server.server_port}"
            patcher = patch.object(asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None)
            patcher.start()
            self.addCleanup(patcher.stop)
            with patch.object(self.application, "show_activity", wraps=self.application.show_activity) as shown:
                window = asb.SwitchboardWindow(self.application, base, mock_dashboard(), theme_path=False, layout_path=False)
                self.addCleanup(window.close)
                window.present(); self.drain(.2)
                # An activity window's stream gets the same events and passes none of them on.
                usage = asb.UsageWindow(self.application, base, fetch=lambda route: copy.deepcopy(self.USAGE[route.rsplit("=", 1)[1]]))
                usage.start_live()
                self.assertIsNone(usage.events.on_show_window)
                self.assertIsNotNone(window.events.on_show_window)
                clients.append(window.ui_client_id)
                ready.set()
                for _attempt in range(40):
                    self.drain(.05)
                    if "usage" in self.application.activity_windows:
                        break
                self.drain(.3)
                shown.assert_called_once_with("usage")
            opened = self.application.activity_windows["usage"]
            self.assertIsNot(opened, usage)
            self.assertTrue(opened.get_visible())
            self.assertNotIn("messages", self.application.activity_windows)
            usage.close()

    def test_open_window_variable_opens_the_board_then_the_window(self):
        original = asb.SwitchboardWindow
        for target, name, value in ((asb.SwitchboardWindow, "refresh", lambda *_args, **_kwargs: None),
                                    (asb, "EventStream", lambda *_args, **_kwargs: SimpleNamespace(close=lambda: None, connected=False))):
            patcher = patch.object(target, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        # The Board of the start reads no layout or theme file of this machine.
        board = lambda application, base, first_load=None: original(application, base, mock_dashboard(), theme_path=False, layout_path=False)
        for value, expected in (("usage", ["usage"]), ("x", []), ("search", []), ("board", [])):
            with self.subTest(value=value), patch.dict(os.environ, {"ASB_OPEN_WINDOW": value}):
                with patch.object(asb, "SwitchboardWindow", board):
                    self.application.on_activate()
                self.assertNotIn("ASB_OPEN_WINDOW", os.environ)
                boards = [item for item in self.application.get_windows() if isinstance(item, original)]
                self.assertEqual(len(boards), 1)
                self.assertEqual(list(self.application.activity_windows), [])
                self.drain(.3)
                self.assertEqual(list(self.application.activity_windows), expected)
                if expected:
                    self.assertTrue(self.application.activity_windows["usage"].get_visible())
                    self.assertTrue(boards[0].get_visible())
                if value in ("board", "search"):
                    window = boards[0]
                    if value == "board":
                        self.assertIsNone(window.get_focus())
                        window.show_window_event("search", window.ui_client_id)
                        self.drain(.3)
                    self.assertTrue(window.search_row.get_reveal_child())
                    self.assertTrue(window.search.has_focus() or window.get_focus().is_ancestor(window.search))
                self.close_windows()

    def test_messages_and_usage_keep_their_own_size(self):
        path = asb.THEME_PATH.with_name("activity-windows.json")
        application = self.application
        messages = application.show_activity("messages"); self.drain(.3)
        self.assertEqual(messages.get_default_size(), (968, 760))
        messages.set_default_size(1000, 700); self.drain(.3)
        self.assertEqual((messages.get_width(), messages.get_height()), (1000, 700))
        messages.close(); self.drain(.3)
        self.assertEqual(json.loads(path.read_text()), {"version": 1, "messages": {"width": 1000, "height": 700, "maximized": False}})
        messages = application.show_activity("messages"); self.drain(.3)
        self.assertEqual(messages.get_default_size(), (1000, 700))
        self.assertEqual((messages.get_width(), messages.get_height()), (1000, 700))
        messages.close(); self.drain(.3)
        # Usage keeps its own size.
        usage = application.show_activity("usage"); self.drain(.3)
        self.assertEqual(usage.get_default_size(), (948, 760))
        usage.close(); self.drain(.3)
        self.assertEqual(asb.read_window_sizes(path), {"messages": (1000, 700, False), "usage": (948, 760, False)})
        # A broken file gives the defaults and no exception; the next close writes a valid file.
        path.write_text("{")
        messages = application.show_activity("messages"); self.drain(.3)
        self.assertEqual(messages.get_default_size(), (968, 760))
        messages.close(); self.drain(.3)
        self.assertEqual(json.loads(path.read_text()), {"version": 1, "messages": {"width": 968, "height": 760, "maximized": False}})
        # A saved maximized window opens maximized.
        asb.write_window_size(path, "usage", 900, 600, True)
        usage = application.show_activity("usage"); self.drain(.5)
        self.assertEqual(usage.get_default_size(), (900, 600))
        self.assertTrue(usage.is_maximized())


if __name__ == "__main__":
    unittest.main()
