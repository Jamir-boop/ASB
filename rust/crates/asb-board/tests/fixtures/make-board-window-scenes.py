#!/usr/bin/env python3
"""Makes board-window-scenes.json: the baseline board window with a fake engine, step by step.

Use, on a hidden display and with the fonts of the comparison:
    FONTCONFIG_FILE=<fonts> ASB_BASELINE=<folder of ASB 1.26.0> python3 hidden_x.py python3 make-board-window-scenes.py [<part of a scene name>]
The Rust test `window_scenes` does the same steps. `ASB_WIDGET_PICTURES=<folder>` writes each picture, here and in the Rust test.
Each step has the HTTP requests since the last step (sorted, because each one has its own thread), a line for each widget with all its properties that are not
the default and with its controllers, and a hash of the window picture.
The clock of the board stands still at NOW, because the cards show times. The chat pane and the Messages and Usage windows are parts of their own."""
import ctypes
import hashlib
import importlib.util
import json
import os
import re
import resource
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from types import SimpleNamespace

if os.environ.get("DISPLAY") not in [f":{number}" for number in range(9, 14)]:
    sys.exit("Run on a hidden display.")
HOME = tempfile.TemporaryDirectory(prefix="asb-board-window-")
os.environ.update(GTK_A11Y="test", GSK_RENDERER="cairo", GSETTINGS_BACKEND="memory", ADW_DISABLE_PORTAL="1", LC_ALL="C.UTF-8", TZ="America/New_York", GDK_BACKEND="x11", HOME=HOME.name)
for variable in ("XDG_CONFIG_HOME", "XDG_CACHE_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR"):
    os.environ[variable] = HOME.name
for variable in ("DBUS_SESSION_BUS_ADDRESS", "WAYLAND_DISPLAY", "GTK_THEME", "GTK_DEBUG", "GDK_SCALE", "GDK_DPI_SCALE", "ASB_SNAPSHOT", "ASB_OPEN_WINDOW"):
    os.environ.pop(variable, None)
time.tzset()
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
SPEC = importlib.util.spec_from_file_location("asb_native", SOURCE)
asb = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(asb)
Adw, Gdk, Gio, GLib, GObject, Graphene, Gsk, Gtk = asb.Adw, asb.Gdk, asb.Gio, asb.GLib, asb.GObject, asb.Graphene, asb.Gsk, asb.Gtk
LIBRARY = ctypes.CDLL("libgtk-4.so.1")
LIBRARY.gtk_test_accessible_check_property.restype = LIBRARY.gtk_test_accessible_check_state.restype = ctypes.c_char_p
PICTURES = os.environ.get("ASB_WIDGET_PICTURES")
MINUTE = 60_000

NOW = 1_790_000_000_000 + 125 * MINUTE
asb.time = SimpleNamespace(**{**vars(time), "time": lambda: NOW / 1000})


class Engine:
    """A made-up engine. A route gives its reply until it gets another one."""

    def __init__(self):
        self.requests, self.replies, self.stream, self.end, self.events = [], {}, None, threading.Event(), 0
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
                route = self.path.split("?")[0]
                # The board asks again when it got no headers for 30 seconds: that is only the time of a slow run.
                if not (route == "/api/events" and engine.events and engine.stream is None):
                    engine.requests.append(f"{self.command} {self.path} [{headers}] {body.decode()}".replace(f":{engine.server.server_port}", ":<port>"))
                if route == "/api/events":
                    engine.events += 1
                    if engine.stream is not None:
                        self.send_response(200)
                        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                        self.end_headers()
                        self.wfile.write(engine.stream)
                        self.wfile.flush()
                    # Without a stream, the board waits for the headers.
                    engine.end.wait(60)
                    return
                status, reply, tag = engine.replies.get(route, (200, {}, None))
                if tag and self.headers.get("If-None-Match") == tag:
                    status, reply = 304, None
                content = b"" if reply is None else json.dumps(reply).encode()
                self.send_response(status)
                if tag:
                    self.send_header("ETag", tag)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(content)))
                self.end_headers()
                self.wfile.write(content)
        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.server.daemon_threads = True
        self.base = f"http://127.0.0.1:{self.server.server_port}"
        threading.Thread(target=self.server.serve_forever, kwargs={"poll_interval": .01}, daemon=True).start()

    def say(self, route, reply, status=200, tag=None):
        self.replies[route] = status, reply, tag

    def close(self):
        self.end.set()
        self.server.shutdown()
        self.server.server_close()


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


def run_idle_work():
    has_run = []
    GLib.idle_add(lambda: has_run.append(True) and None)
    wait_until(lambda: has_run)


RENDERER = Gsk.CairoRenderer()
RENDERER.realize_for_display(Gdk.Display.get_default())
pictures = [0]


def picture(window):
    snapshot = Gtk.Snapshot()
    Gtk.WidgetPaintable.new(window).snapshot(snapshot, window.get_width(), window.get_height())
    node = snapshot.to_node()
    # A card outside the view has no drawing.
    png = b"" if node is None else RENDERER.render_texture(node, Graphene.Rect().init(0, 0, window.get_width(), window.get_height())).save_to_png_bytes().get_data()
    if PICTURES:
        Path(PICTURES, f"{pictures[0]:05}.png").write_bytes(png)
        pictures[0] += 1
    return hashlib.sha256(png).hexdigest()[:16]


def accessible_text(widget, kind, function):
    # A text that no widget has gives the real one back.
    text = LIBRARY.gtk_test_accessible_check_property(ctypes.c_void_p(hash(widget)), int(kind), b"\x01")
    return "" if text is None or text == b"undefined" else f" {function}={json.dumps(text.decode(), ensure_ascii=False)}"


# The name of a class, what the pointer or the time changes, and a second name of another property
SKIPPED = {"name", "css-name", "scale-factor", "is-active", "cursor-position", "handle", "seat", "has-focus", "state-flags", "invisible-char"}


def shown(kind, value):
    if kind == GObject.TYPE_BOOLEAN:
        return str(int(value))
    if kind in (GObject.TYPE_FLOAT, GObject.TYPE_DOUBLE):
        return f"{value:.4f}"
    if kind == GObject.TYPE_STRING:
        return json.dumps(value or "", ensure_ascii=False)
    return str(int(value))


def properties(item):
    parts = []
    for spec in sorted(item.list_properties(), key=lambda spec: spec.name):
        kind = spec.value_type.fundamental
        if spec.name in SKIPPED or not spec.flags & GObject.ParamFlags.READABLE or kind not in (
                GObject.TYPE_BOOLEAN, GObject.TYPE_FLOAT, GObject.TYPE_DOUBLE, GObject.TYPE_STRING, GObject.TYPE_INT, GObject.TYPE_UINT,
                GObject.TYPE_ENUM, GObject.TYPE_FLAGS):
            continue
        if spec.name == "opacity" and isinstance(item, Gtk.Scrollbar):
            # The time since the last scroll
            continue
        value = shown(kind, GObject.Object.get_property(item, spec.name))
        if value != shown(kind, spec.default_value):
            parts.append(f" {spec.name}={value}")
    return "".join(parts)


def short_name(item):
    """The class of GTK or Adwaita that the item is or extends"""
    kind = item.__gtype__
    while not kind.name.startswith(("Gtk", "Adw")):
        kind = kind.parent
    return kind.name


def tree(root):
    lines = []

    def add(widget, depth):
        found, bounds = widget.compute_bounds(root)
        place = ",".join(f"{value:.2f}" for value in (bounds.origin.x, bounds.origin.y, bounds.size.width, bounds.size.height)) if found else "-"
        line = f"{depth} {short_name(widget)} {widget.get_css_name()}.{'.'.join(sorted(widget.get_css_classes()))} {place}{properties(widget)}"
        line += accessible_text(widget, Gtk.AccessibleProperty.LABEL, "label") + accessible_text(widget, Gtk.AccessibleProperty.DESCRIPTION, "description")
        if isinstance(widget, Gtk.Image) and isinstance(widget.get_gicon(), Gio.FileIcon):
            line += f" file={widget.get_gicon().get_file().get_basename()}"
        lines.append(line)
        for controller in widget.observe_controllers():
            lines.append(f"{depth} + {short_name(controller)}{properties(controller)}")
        # A hidden tooltip keeps the look of the last one in the program, also of another window.
        is_old_tooltip = short_name(widget) == "GtkTooltipWindow" and not widget.get_mapped()
        child = None if is_old_tooltip else widget.get_first_child()
        while child:
            add(child, depth + 1)
            child = child.get_next_sibling()
    add(root, 0)
    return lines


Gtk.init()
STYLE = Adw.StyleManager.get_default()
STYLE.set_color_scheme(Adw.ColorScheme.FORCE_DARK)
Gtk.Settings.get_default().set_property("gtk-enable-animations", False)
Gtk.Settings.get_default().set_property("gtk-cursor-blink", False)
asb.SOURCE_TOKEN = "ab" * 32


class Application(Adw.Application):
    launcher, activity_windows, shown = None, {}, []

    def show_activity(self, kind, seat=None, title=None):
        self.shown.append(f"{kind} {seat} {title}")


APPLICATION = Application(application_id="local.asb.WindowScenes", flags=Gio.ApplicationFlags.NON_UNIQUE)
APPLICATION.register()
WANTED = sys.argv[1] if len(sys.argv) > 1 else ""
scenes = {}


class Scene:
    def __init__(self, name, engine=True, theme=None, layout=None, prepare=None):
        self.name, self.steps, self.engines = name, [], [Engine()] if engine else []
        self.folder = tempfile.TemporaryDirectory(dir=HOME.name)
        # The name of a file is in the error texts, so it must not change with the folder.
        os.chdir(self.folder.name)
        self.theme, self.layout = Path("theme.json"), Path("layout.json")
        for path, text in ((self.theme, theme), (self.layout, layout)):
            if text is not None:
                path.write_text(text)
        if prepare:
            prepare(self)

    @property
    def engine(self):
        return self.engines[-1]

    def open(self):
        base = self.engine.base if self.engines else "http://127.0.0.1:1"
        self.window = asb.SwitchboardWindow(APPLICATION, base, theme_path=self.theme, layout_path=self.layout)
        self.window.present()
        self.window.set_focus(None)

    def is_idle(self):
        window = self.window
        # Each column has its cards.
        is_filling = window.side_fill_tick or window.side_fill_frame or window.side_fill_idle
        return not (is_filling or window.loading or window.refresh_queued or window.palette_sending or window.ui_report_sending) and all(engine.events for engine in self.engines)

    def step(self, name, requests=0):
        """Waits for the end of all requests, at least for this number, and takes the state."""
        window = self.window
        wait_until(lambda: self.is_idle() and sum(len(engine.requests) for engine in self.engines) >= requests)
        settle(window)
        wait_until(self.is_idle)
        # The tick would send more requests in a slow run.
        if window.timer:
            GLib.source_remove(window.timer)
            window.timer = None
        self.take(name, window)

    def take(self, name, window):
        requests = []
        for engine in self.engines:
            requests += sorted(line.replace(self.window.ui_client_id, "<client>") for line in engine.requests)
            engine.requests.clear()
        lines = [*requests, *tree(window), *(f"action {name}" for name in sorted(self.window.list_actions())),
                 f"picture {picture(window)}"]
        self.steps.append([name, lines])

    def close(self):
        self.window.close()
        wait_until(lambda: all(any('"closed"' in line for line in engine.requests) for engine in self.engines[-1:]))
        requests = [line.replace(self.window.ui_client_id, "<client>") for engine in self.engines for line in sorted(engine.requests)]
        self.steps.append(["close", requests])
        self.window.destroy()
        for engine in self.engines:
            engine.close()
        os.chdir(HOME.name)
        scenes[self.name] = self.steps


def scene(name, **options):
    """Runs the function with a new scene, when it is wanted."""
    def run(function):
        if WANTED in name:
            this = Scene(name, **options)
            function(this)
            this.close()
    return run


def dashboard(**fields):
    return {"generatedAtMs": 1_790_000_000_000, "persistentUnread": True, "providers": [{"id": "codex", "provider": "codex", "label": "Codex", "message": ""}],
            "threads": [], "messages": [], "sourcesRevision": "ab" * 32, "refreshIntervalMs": 5000, **fields}


now_ms = lambda: NOW


@scene("no engine", engine=False)
def _(this):
    this.open()
    this.step("start")


@scene("empty list, no change, and a forced read")
def _(this):
    this.engine.say("/api/dashboard", dashboard(), tag='"one"')
    this.open()
    this.step("start")
    this.window.refresh()
    this.step("304")
    this.engine.say("/api/dashboard", dashboard(refreshIntervalMs=2000, sourcesRevision="no revision"), tag='"two"')
    this.window.refresh(True)
    this.window.refresh(True)
    this.step("force")


@scene("a saved list and then a fresh one")
def _(this):
    this.engine.say("/api/dashboard", dashboard(stale=True, savedAtMs=now_ms() - 5.5 * MINUTE))
    this.open()
    this.step("saved")
    this.engine.say("/api/dashboard", {"error": "The session files do not open."}, 500)
    this.window.refresh()
    this.step("error")
    this.engine.say("/api/dashboard", dashboard(stale=True, savedAtMs=now_ms() - 30_000))
    this.window.refresh()
    this.step("young")
    this.engine.say("/api/dashboard", dashboard(), tag='"fresh"')
    this.window.refresh()
    this.step("fresh")


@scene("an error and then a good reply")
def _(this):
    this.engine.say("/api/dashboard", {"error": "The session files do not open."}, 500)
    this.open()
    this.step("error")
    this.engine.say("/api/dashboard", dashboard())
    this.window.refresh()
    this.step("good")


@scene("a reconnect")
def _(this):
    this.engine.say("/api/dashboard", dashboard(), tag='"one"')
    this.open()
    this.step("first engine")
    this.engines.append(Engine())
    this.engine.say("/api/dashboard", dashboard(), tag='"one"')
    this.window.reconnect(this.engine.base)
    this.step("second engine")


def without_new_threads(work):
    """Runs the work while the system gives this user no new thread. The baseline then ends it with an exception."""
    before = resource.getrlimit(resource.RLIMIT_NPROC)
    resource.setrlimit(resource.RLIMIT_NPROC, (1, before[1]))
    try:
        work()
    except RuntimeError as error:
        assert str(error) == "can't start new thread"
    else:
        raise AssertionError("The limit of threads does not count for this user.")
    finally:
        resource.setrlimit(resource.RLIMIT_NPROC, before)


@scene("no free thread for the engine")
def _(this):
    this.engine.say("/api/dashboard", dashboard(), tag='"one"')
    this.open()
    this.step("start")
    window = this.window
    # The report of a new list
    new_list = dashboard(providers=[{"id": "codex", "message": "The Codex sessions do not open."}], sourcesRevision="cd" * 32)
    without_new_threads(lambda: window.apply_dashboard(new_list, None, ['"one"']))
    settle(window)
    this.take("a list", window)
    window.reconnect(this.engine.base)
    this.step("the same engine")
    window.ui_report_last = None
    without_new_threads(window.tick)
    window.source_changed()
    wait_until(lambda: this.engine.requests and not window.loading)
    settle(window)
    this.take("a tick and then an event", window)
    this.engines.append(Engine())
    this.engine.say("/api/dashboard", dashboard(), tag='"one"')
    without_new_threads(lambda: window.reconnect(this.engine.base))
    settle(window)
    this.take("another engine", window)
    window.tick()
    wait_until(lambda: this.engine.requests and not window.loading)
    settle(window)
    this.take("the next tick", window)


def account(label, app, app_name, title, waiting, age_ms, *senders):
    return {"label": label, "app": app, "appName": app_name, "title": title, "waiting": waiting, "oldestAtMs": now_ms() - age_ms, "from": senders}


@scene("an inbox")
def _(this):
    this.engine.say("/api/dashboard", dashboard())
    this.open()
    this.step("start")
    this.engine.say("/api/connector/inbox", {"accounts": [
        account("duet", "claude-duet", "Claude Duet", "Team", 1, 180.5 * MINUTE, "one", "two"), account("work", "chatgpt", "ChatGPT", "Work", 2, 12.5 * MINUTE, "one"),
        account("old", "other", "Other", "A title that does not fit in the width of its line", 3, 0, "a session with a long name", "two"),
        account("empty", "chatgpt", "ChatGPT", "Empty", 0, 0)]})
    this.window.refresh_inbox()
    wait_until(lambda: this.window.inbox_button.get_visible())
    this.step("three accounts")
    this.window.inbox_button.popup()
    wait_until(this.window.inbox_button.get_popover().get_mapped)
    this.step("open")
    this.window.inbox_key(None, Gdk.KEY_Escape, 0, 0)
    this.window.set_focus(None)
    this.engine.say("/api/connector/inbox", {"accounts": []})
    this.window.refresh_inbox()
    wait_until(lambda: not this.window.inbox_button.get_visible())
    this.step("empty")


@scene("a notice")
def _(this):
    providers = [{"id": "codex", "provider": "codex", "label": "Codex", "message": "The Codex sessions do not open."},
                 {"id": "opencode", "provider": "opencode", "label": "OpenCode", "message": ""},
                 {"id": "claude", "provider": "claude-desktop-code", "label": "Claude", "message": "Claude has no session folder, so its sessions are not here."}]
    this.engine.say("/api/dashboard", dashboard(providers=providers))
    this.open()
    this.step("two providers")
    this.window.refresh()
    this.step("the same again")
    this.window.set_notice("A line that stays")
    this.step("a fixed line")
    this.engine.say("/api/dashboard", dashboard())
    this.window.refresh()
    this.step("no message")
    this.engine.say("/api/dashboard", dashboard(providers=[{"id": "codex", "message": "\0"}]))
    this.window.refresh()
    this.step("a NUL")


def show_pages(this):
    window = Adw.Window(title="Preferences", default_width=460, default_height=1400)
    window.add_css_class("asb-column-flow")
    window.add_css_class("asb-preferences")
    pages = Gtk.Box(spacing=20)
    for page in this.window.preference_pages:
        pages.append(page)
    window.set_content(pages)
    window.present()
    window.set_focus(None)
    settle(window)
    return window


CUSTOM = {"background": "#171c22", "text": "#f0f2f5", "accent": "#f3c66b", "muted": "#b8c0cc", "divider": "#586372"}


@scene("the pages of Preferences")
def _(this):
    this.engine.say("/api/dashboard", dashboard())
    this.open()
    this.step("start")
    pages = show_pages(this)
    this.take("GNOME colors", pages)
    window = this.window
    window.theme_mode.set_selected(1)
    window.apply_theme()
    this.step("refused colors")
    this.take("refused", pages)
    for key, color in CUSTOM.items():
        window.color_buttons[key].set_rgba(asb.rgba(color))
    settle(pages)
    this.take("changed", pages)
    window.apply_theme()
    this.step("custom colors")
    pages.add_css_class("asb-custom")
    settle(pages)
    this.take("custom", pages)
    this.steps.append(["theme.json", this.theme.read_text().splitlines()])
    window.reset_theme()
    this.step("reset")
    this.take("reset pages", pages)
    this.steps.append(["theme.json", [str(this.theme.exists())]])
    pages.destroy()


def no_thread_for_the_colors(name, theme=None):
    @scene(f"no free thread for the colors: {name}", theme=theme)
    def _(this):
        this.engine.say("/api/dashboard", dashboard())
        this.open()
        this.step("start")
        window, pages = this.window, show_pages(this)
        if name == "apply":
            window.theme_mode.set_selected(1)
            for key, color in CUSTOM.items():
                window.color_buttons[key].set_rgba(asb.rgba(color))
            without_new_threads(window.apply_theme)
        else:
            without_new_threads(window.reset_theme)
        settle(window)
        settle(pages)
        this.take("window", window)
        this.take("pages", pages)
        this.steps.append(["theme.json", this.theme.read_text().splitlines() if this.theme.exists() else ["False"]])
        pages.destroy()


no_thread_for_the_colors("apply")
no_thread_for_the_colors("reset", json.dumps({"mode": "custom", "colors": CUSTOM}))


@scene("custom colors and options from the files", theme=json.dumps({"mode": "custom", "colors": {**CUSTOM, "accent": "#F3C66B"}}), layout=json.dumps({
        "version": 1, "columnWidth": 300, "view": "comfortable", "cardLimit": 0, "copyKind": "name", "pet": "cat", "muteFor": "2h", "drawerFor": "1h", "zoom": 125,
        "backgroundCounts": True, "sounds": False, "foldedMachines": ["one"]}))
def _(this):
    this.engine.say("/api/dashboard", dashboard())
    this.open()
    this.step("start")
    pages = show_pages(this)
    pages.add_css_class("asb-custom")
    settle(pages)
    this.take("pages", pages)
    pages.destroy()


for name, theme, layout in (("no JSON", "{", "[1,"), ("other values", '{"mode": "light"}', '{"version": 1, "columnWidth": 100}'),
                            ("other colors", json.dumps({"mode": "custom", "colors": {**CUSTOM, "text": "#333333"}}), '{"version": 2, "columnWidth": 240}'),
                            ("other keys", json.dumps({"mode": "custom", "colors": {"text": "#ffffff"}}), '{"version": 1, "columnWidth": 240, "view": "wide"}')):
    @scene(f"damaged files: {name}", theme=theme, layout=layout)
    def _(this):
        this.engine.say("/api/dashboard", dashboard())
        this.open()
        this.step("start")
        pages = show_pages(this)
        this.take("pages", pages)
        pages.destroy()


def without_files(this):
    this.theme.mkdir()
    this.layout.mkdir()


@scene("folders in the place of the files", prepare=without_files)
def _(this):
    this.engine.say("/api/dashboard", dashboard())
    this.open()
    this.step("start")
    pages = show_pages(this)
    this.take("pages", pages)
    this.window.apply_theme()
    settle(pages)
    this.take("apply", pages)
    this.window.reset_theme()
    settle(pages)
    this.take("reset", pages)
    pages.destroy()


@scene("another system style")
def _(this):
    this.engine.say("/api/dashboard", dashboard())
    this.open()
    this.step("dark")
    STYLE.set_color_scheme(Adw.ColorScheme.FORCE_LIGHT)
    count = len(this.engine.requests)
    wait_until(lambda: len(this.engine.requests) > count)
    this.step("light")
    STYLE.set_color_scheme(Adw.ColorScheme.FORCE_DARK)
    wait_until(lambda: len(this.engine.requests) > 0)
    this.step("dark again")


@scene("a stream that holds the board")
def _(this):
    connected = {"version": 0, "reason": "connected", "sources": {}, "uiClient": True, "listEvents": True}
    this.engine.stream = f"event: connected\ndata: {json.dumps(connected)}\n\n".encode()
    this.engine.say("/api/dashboard", dashboard())
    this.engine.say("/api/connector/inbox", {"accounts": [account("work", "chatgpt", "ChatGPT", "Work", 2, 12.5 * MINUTE, "one")]})
    this.open()
    # The stream sends each list change and holds the board, so the tick stops.
    wait_until(lambda: this.window.inbox_button.get_visible() and this.window.timer is None and this.window.events.connected)
    this.step("no tick")


# The controls of the board: the sizes, the filters, the scroll, the keys, and the hold of the order


SETTINGS = Gtk.Settings.get_default()
animate = lambda is_on: SETTINGS.set_property("gtk-enable-animations", is_on)


def number(value):
    return f"{value:.4f}"


def note(this, name):
    """What the window keeps, without its widgets"""
    window, folder = this.window, str(Path.cwd())
    focus = window.get_focus()
    errors = [part.get_label() for part in (window.layout_error, window.card_limit_error, window.notice)]
    lines = [
        f"card heights {list(window.card_heights)} pocket {window.pocket_bottom} row {window.row_height} geometry {list(window.geometry or ())}",
        f"width {window.column_width} view {window.view} limit {window.card_limit} copy {window.copy_kind} pet {window.pet} mute {window.mute_for} "
        f"drawer {window.drawer_for} zoom {window.board_zoom} folded {' '.join(sorted(window.folded_machines))}",
        f"pending {int(window.pending)} states {' '.join(sorted(window.states))} profiles {' '.join(sorted(window.profiles))} archived {int(window.archived)} "
        f"drawer {int(window.drawer_view)} all {int(window.show_all_cards)}",
        f"rows {' '.join(row['id'] for row in window.visible_rows()) if window.dashboard else ''}",
        # A file in work has a random name.
        *(f"error {re.sub(r'[.]asb-[a-z0-9_]+', '<new>', error.replace(folder, '<folder>'))}" for error in errors),
        f"focus {'.'.join((focus.get_css_name(), *sorted(focus.get_css_classes()))) if focus else ''}{accessible_text(focus, Gtk.AccessibleProperty.LABEL, 'label') if focus else ''}"
        f" card {window.focus_key()}",
        f"layout.json {this.layout.read_text() if this.layout.is_file() else ''}"]
    this.steps.append([name, lines])


def threads(count, **fields):
    states = ("working", "waiting", "idle", "blocked")
    return [{"id": f"s{index}", "provider": ("codex", "claude-desktop-code")[index % 2], "title": f"Session {index} with a title that needs a second line", "state": states[index % 4],
             "pending": index % 3 == 0, "drawer": index % 5 == 1, "archived": index % 7 == 6, "canOpen": index % 4 != 3, "updatedAtMs": 1_790_000_000_000 - index * 1000,
             **fields} for index in range(count)]


def group():
    remote = (("laptop", "Laptop", "codex", "codex", "Codex", "#8296b4"), ("laptop", "Laptop", "claude-desktop-code", "work", "Work", "#d97757"),
              ("laptop", "Laptop", "claude-desktop-code", "home", "A profile with a long name", "#000; } window { opacity: 0; } .x {"),
              ("laptop", "Laptop", "opencode", "opencode", "OpenCode", ""), ("studio", "Studio", "codex", "codex", "Codex", "#10a37f"))
    rows = [{"id": f"r{index}", "provider": provider, "title": f"Remote {index}", "state": "idle", "updatedAtMs": 1_790_000_000_000 - index, "remote": True,
             "machineId": machine, "machineName": name, "sourceId": source, "sourceLabel": label, "sourceColor": color}
            for index, (machine, name, provider, source, label, color) in enumerate(remote)]
    providers = [{"id": "codex", "provider": "codex", "label": "Codex", "color": "#8296b4", "message": ""},
                 {"id": "claude", "provider": "claude-desktop-code", "label": "Claude", "message": ""},
                 {"id": "second", "provider": "claude-desktop-code", "label": "Second", "color": "#abcdef", "message": ""}]
    return dashboard(providers=providers, threads=[*threads(8), *rows])


def resize(this, width):
    this.window.set_default_size(width, 500)
    wait_until(lambda: this.window.get_width() == width)
    this.step(f"width {width}")


def rest_badge(window):
    """Ends the time of the zoom badge: it is not the work of a scene."""
    if window.zoom_badge_timer:
        GLib.source_remove(window.zoom_badge_timer)
        window.rest_zoom_badge()


@scene("the sizes of the window")
def _(this):
    this.engine.say("/api/dashboard", dashboard(threads=threads(8)))
    this.open()
    this.window.set_pending(True)
    for width in (300, 600, 900, 679, 319):
        resize(this, width)
        note(this, "state")


@scene("the zoom and the text scale")
def _(this):
    this.engine.say("/api/dashboard", dashboard(threads=threads(8)))
    this.open()
    resize(this, 900)
    window = this.window
    dpi = SETTINGS.get_property("gtk-xft-dpi")
    for view in (0, 1):
        window.view_filter.set_selected(view)
        for scale in (1, 1.25):
            SETTINGS.set_property("gtk-xft-dpi", int(96 * 1024 * scale))
            this.step(f"scale {scale}, view {view}")
            note(this, "state")
            for zoom in (80, 125, 200, 100):
                assert window.set_board_zoom(zoom) and not window.set_board_zoom(zoom)
                # The time of the ring is not the work of a scene.
                GLib.source_remove(window.zoom_badge_timer)
                window.zoom_badge_timer = None
                this.step(f"zoom {zoom}, scale {scale}, view {view}")
                note(this, "state")
                window.rest_zoom_badge()
                this.step("rest")
    window.set_board_zoom(110)
    window.zoom_badge.emit("clicked")
    window.zoom_badge.grab_focus()
    rest_badge(window)
    this.step("reset with the focus")
    note(this, "state")
    SETTINGS.set_property("gtk-xft-dpi", dpi)


def change_options(this):
    """Each saved option, with the state after it"""
    window = this.window
    mute, drawer = SimpleNamespace(asb_thread={}), SimpleNamespace(asb_thread=OFFER)
    for name, change in {
            "width": lambda: window.width_control.set_value(300), "reset": window.reset_width, "view": lambda: window.view_filter.set_selected(1),
            "limit": lambda: window.card_limit_setting.set_selected(3), "same limit": lambda: window.card_limit_setting.set_selected(3), "pet": lambda: window.change_pet("cat"),
            "same pet": lambda: window.change_pet("cat"), "copy": lambda: window.change_copy_kind("name"), "copy step": window.step_copy_kind,
            "copy step back": lambda: window.step_copy_kind(-1), "mute": lambda: window.change_mute_for("8h"), "mute step": lambda: window.step_mute_for(mute, 1),
            "drawer": lambda: window.change_mute_for("1h", drawer=True), "drawer step": lambda: window.step_drawer_for(drawer, 1),
            "no mute step": lambda: window.step_mute_for(SimpleNamespace(asb_thread={"muted": True}), 1),
            "no drawer step": lambda: window.step_drawer_for(mute, 1), "zoom": lambda: window.set_board_zoom(125), "reset again": window.reset_width}.items():
        change()
        settle(window)
        note(this, name)


OFFER = {"id": "s0", "state": "idle", "unread": True, "alert": True, "drawer": False, "pending": True}


@scene("the saved options")
def _(this):
    this.engine.say("/api/dashboard", dashboard(threads=threads(8)))
    this.open()
    this.step("start")
    change_options(this)
    rest_badge(this.window)
    this.step("end")


@scene("a folder that takes no file")
def _(this):
    this.engine.say("/api/dashboard", group())
    this.open()
    # The path of a file in work is on one line of the notice.
    resize(this, 900)
    this.window.show_all_cards = True
    this.step("start")
    os.chmod(this.folder.name, 0o500)
    change_options(this)
    this.window.open_filters_popover()
    this.window.filter_machine_clicked(this.window.filter_machine_heads[1])
    settle(this.window)
    note(this, "fold")
    this.window.close_filters_popover()
    os.chmod(this.folder.name, 0o700)


def open_popover(this, name):
    this.window.open_filters_popover()
    wait_until(this.window.filter_popover.get_mapped)
    show_popover(this, name)


def show_popover(this, name):
    this.step(name)
    this.take("popover", this.window.filter_popover)
    note(this, "state")


def chips_settle(this):
    """Waits for the end of the slide of the chips, and ends the animations: a picture must not have the time in it."""
    box, window = this.window.chip_box, this.window

    def is_done():
        child, count = box.get_first_child(), 0
        while child:
            count += 1
            if isinstance(child, Gtk.Revealer) and not child.get_child_revealed():
                return False
            child = child.get_next_sibling()
        return count == len(window.filter_chip_widgets)
    wait_until(is_done)
    animate(False)
    settle(window)


def filter_rows(this, is_animated):
    window = this.window
    rows = window.filter_popover_rows
    for action in ("pending", "state:working", "state:idle", "profile:|codex", "profile:laptop|work", "app:laptop:claude-desktop-code", "app:laptop:claude-desktop-code",
                   "profile:laptop|home", "app::claude-desktop-code", "profile:|second", "state:idle"):
        if action in rows:
            rows[action].set_active(not rows[action].get_active())
            settle(window)
            show_popover(this, action)
    rows["archive"].asb_filter_switch.set_active(True)
    show_popover(this, "archive")
    animate(is_animated)
    window.close_filters_popover()
    chips_settle(this)
    this.step("chips")
    note(this, "chips state")


for is_group in (False, True):
    for is_animated in (False, True):
        @scene(f"the Filters popover, {'three machines' if is_group else 'one machine'}, {'with' if is_animated else 'without'} animations")
        def _(this):
            this.engine.say("/api/dashboard", group() if is_group else dashboard(threads=threads(8)))
            this.open()
            resize(this, 700)
            window = this.window
            open_popover(this, "open")
            filter_rows(this, is_animated)
            value = window.toolbar_scroll.get_hadjustment().get_value
            for dx, dy in ((0, -1), (0, -100), (0, .5), (1, -5), (0, 100), (0, 1)):
                this.steps.append([f"wheel {dx} {dy}", [str(window.scroll_toolbar(None, dx, dy)), number(value())]])
            animate(is_animated)
            window.filter_chip_widgets["state:working"][0].emit("clicked")
            chips_settle(this)
            this.step("a click on a chip")
            chip = next(iter(window.filter_chip_widgets.values()))[0]
            chip.grab_focus()
            animate(is_animated)
            keys = list(window.filter_chip_widgets)
            assert not window.chip_key(None, Gdk.KEY_a, 0, 0, keys[0]) and window.chip_key(None, Gdk.KEY_Delete, 0, 0, keys[0])
            chips_settle(this)
            this.step("a key on a chip")
            note(this, "state after the key")
            if is_group:
                open_popover(this, "open again")
                window.filter_popover_rows["profile:studio|codex"].get_parent().asb_only.emit("clicked")
                show_popover(this, "only")
                for index in (1, 2, 1):
                    window.filter_machine_heads[index].emit("clicked")
                    show_popover(this, f"fold {index}")
                # A profile that left the model stays in the open popover, and adds nothing.
                this.engine.say("/api/dashboard", dashboard(threads=threads(8)))
                window.refresh()
                this.step("a smaller model")
                note(this, "state of the smaller model")
                window.filter_popover_rows["profile:laptop|home"].set_active(True)
                show_popover(this, "a gone profile")
                window.filter_popover_rows["app:laptop:claude-desktop-code"].set_active(False)
                show_popover(this, "a gone app")
                window.close_filters_popover()
            open_popover(this, "the last open")
            this.engine.say("/api/dashboard", group())
            animate(is_animated)
            window.filter_popover_rows["clear"].emit("clicked")
            chips_settle(this)
            this.step("clear")
            note(this, "cleared")


@scene("the focus leaves the Filters popover for a chip that goes")
def _(this):
    this.engine.say("/api/dashboard", dashboard(threads=threads(8)))
    this.open()
    resize(this, 700)
    window = this.window

    def tab():
        # With no animations the baseline does not end here: the chip goes in the middle of the move of the focus.
        for _index in range(20):
            if window.filter_popover.get_visible():
                window.filter_popover.emit("move-focus", Gtk.DirectionType.TAB_FORWARD)
    for name, leave in (("Tab", tab), ("a focus on the chip", lambda: window.filter_chip_widgets["state:idle"][0].grab_focus())):
        for is_on in (True, False):
            animate(True)
            window.open_filters_popover()
            wait_until(window.filter_popover.get_mapped)
            settle(window)
            window.filter_popover_rows["state:idle"].set_active(is_on)
            if is_on:
                window.close_filters_popover()
                chips_settle(this)
        leave()
        this.steps.append([f"{name}: open", [str(window.filter_popover.get_visible())]])
        note(this, f"{name}: state")
        chips_settle(this)
        this.step(f"{name}: the chip is gone")
        note(this, f"{name}: state with no chip")


@scene("the keys of the Filters popover")
def _(this):
    this.engine.say("/api/dashboard", group())
    this.open()
    resize(this, 700)
    window = this.window
    open_popover(this, "open")
    for name, key, modifiers in (("down", Gdk.KEY_Down, 0), ("down", Gdk.KEY_Down, 0), ("up", Gdk.KEY_Up, 0), ("up", Gdk.KEY_Up, 0), ("up", Gdk.KEY_Up, 0),
                                 ("control", Gdk.KEY_Down, Gdk.ModifierType.CONTROL_MASK), ("other", Gdk.KEY_a, 0)):
        taken = window.filter_popover_key(None, key, 0, modifiers)
        this.steps.append([name, [str(taken)]])
        note(this, f"after {name}")
    # The focus is not in the popover.
    window.set_focus(None)
    this.steps.append(["no focus", [str(window.filter_popover_key(None, Gdk.KEY_Down, 0, 0))]])
    note(this, "after no focus")
    window.filter_popover.popup()
    this.steps.append(["Escape", [str(window.filter_popover_key(None, Gdk.KEY_Escape, 0, 0)), str(window.filter_popover.get_visible())]])
    note(this, "after Escape")
    window.open_filters_popover()
    window.open_filters_popover()
    note(this, "after two clicks")
    this.step("closed")


@scene("the search and the drawer")
def _(this):
    this.engine.say("/api/dashboard", group())
    this.open()
    resize(this, 700)
    window = this.window
    for is_animated in (False, True):
        def change(work, name):
            animate(is_animated)
            work()
            chips_settle(this)
            is_open = window.search_row.get_reveal_child()
            wait_until(lambda: window.search_row.get_child_revealed() == is_open)
            this.step(name)
            note(this, f"{name}: state")

        def type_text():
            window.search.set_text("session")
            window.set_pending(True)

        def choose():
            window.set_pending(True)
            window.states.add("waiting")
            window.show_all_cards = True
            window.filter_changed()

        def clear():
            assert window.clear_search() and not window.clear_search()
        change(window.open_search, "open")
        change(type_text, "a text")
        change(lambda: window.set_focus(None), "no focus")
        change(lambda: window.drawer_only.set_active(True), "the drawer")
        change(choose, "pending again")
        change(clear, "clear")
    window.make_preferences().present()
    window.open_search_from_preferences()
    this.steps.append(["preferences", [str(window.preferences_window.get_visible())]])
    note(this, "from Preferences")
    window.search.set_text("")
    window.set_focus(None)
    window.sync_search_visibility()
    window.set_drawer_peek(True)
    window.tiny_controls = True
    window.clear_search()
    note(this, "tiny")
    window.drawer_only.set_active(True)
    window.set_drawer_peek(False)
    this.step("end")


def shortcut(widget):
    return accessible_text(widget, Gtk.AccessibleProperty.KEY_SHORTCUTS, "shortcut")


def cards_note(this, name):
    """The scroll, the glide, and the numbers"""
    window, strip = this.window, this.window.list_body
    adjustment, spring, glide = window.scroll.get_hadjustment(), window.scroll_animation, window.motion_animation
    target = "" if window.scroll_target is None else (
        f"{number(window.scroll_target)} direction {number(window.scroll_direction)} from {number(spring.get_value_from())} "
        f"to {number(spring.get_value_to())} speed {number(spring.get_initial_velocity())} end {spring.get_epsilon():.8f}")
    columns = window.list_columns
    bounds = sorted((columns.index(column), " ".join(map(number, box))) for column, box in getattr(window, "motion_bounds", {}).items())
    this.steps.append([name, [
        f"scroll {number(adjustment.get_value())} target {target}",
        f"glide {number(strip.motion_progress)} end {glide.get_epsilon():.8f} columns {sorted(map(columns.index, window.motion_columns))}",
        *(f"motion {identity} {' '.join(map(number, way))}" for identity, way in sorted(strip.motion.items())),
        *(f"bounds {index} {box}" for index, box in bounds),
        *(f"place {identity} {' '.join(map(number, place))}" for identity, place in sorted(window.painted_places().items())),
        f"numbers {' '.join(window.number_keys)}",
        *(f"card {identity}{shortcut(card)} {'.'.join(sorted(card.get_css_classes()))}" for identity, card in window.focus_widgets.items()),
        f"hover {'' if strip.hover_rect is None else ' '.join(map(number, strip.hover_rect))} {number(strip.hover_alpha)}",
        f"blocked {int(getattr(window, "scroll_hover_blocked", False))} press {window.order_press_guard}"]])


def pinned(ids):
    """These sessions in this order"""
    rows = {row["id"]: row for row in threads(200, archived=False, drawer=False)}
    # The board shows no blocked session.
    state = lambda row: "unknown" if row["state"] == "blocked" else row["state"]
    return dashboard(threads=[{**rows[identity], "state": state(rows[identity]), "pinned": True, "pinIndex": index} for index, identity in enumerate(ids)])


def place_cards(this, ids):
    this.engine.say("/api/dashboard", pinned(ids))
    this.window.refresh()
    wait_until(this.is_idle)
    settle(this.window)


def open_cards(this, view, count=12):
    this.engine.say("/api/dashboard", pinned([f"s{index}" for index in range(count)]))
    this.open()
    resize(this, 620)
    this.window.view_filter.set_selected(view)
    this.step("cards")


@scene("the wheel over the cards")
def _(this):
    open_cards(this, 0, count=100)
    window = this.window

    def wheel(name, delta, dx=0):
        assert window.scroll_horizontal(None, dx, delta)
        window.scroll_animation.pause()
        cards_note(this, name)
    animate(True)
    wheel("one", 1)
    wheel("two", 1)
    window.advance_scroll(20)
    cards_note(this, "on the way")
    wheel("three", 1)
    wheel("back", -.5)
    window.advance_scroll(window.scroll_target)
    cards_note(this, "there")
    wheel("nothing", 0)
    wheel("sideways", 1, dx=2)
    for index in range(40):
        wheel(f"to the end {index}", 3)
    window.advance_scroll(window.scroll_target)
    wheel("at the end", 1)
    window.scroll.get_hadjustment().set_value(window.scroll.get_hadjustment().get_value() - .3)
    wheel("less than half a pixel", 1)
    wheel("to the start", -200)
    window.cancel_scroll()
    cards_note(this, "cancel")
    animate(False)
    wheel("a jump", -4)
    wheel("a far jump", -400)
    wheel("no way", -1)
    wait_until(lambda: window.number_scroll is None)
    this.step("the end of the scroll")
    cards_note(this, "numbers after the scroll")


for view in (0, 1):
    @scene(f"a glide of the cards, view {view}")
    def _(this):
        count = (50, 12)[view]
        open_cards(this, view, count)
        window = this.window
        old = window.painted_places()
        del old["s9"]
        place_cards(this, [f"s{index * 7 % count}" for index in range(count)])
        cards_note(this, "no motion")
        window.late_cards = {"s8"}
        animate(True)
        for name in ("glide", "again"):
            window.motion_from = old
            window.start_motion()
            window.motion_animation.pause()
            cards_note(this, name)
            for value in (.75, .2):
                window.advance_motion(value)
                settle(window)
                this.take(f"{name} {value}", window)
                cards_note(this, f"{name} {value}")
            old = {**window.painted_places(), "s8": (700, 0, 0)}
        window.cancel_motion()
        cards_note(this, "cancel")
        window.motion_from = window.painted_places()
        window.start_motion()
        cards_note(this, "no way to go")
        animate(False)
        this.step("end")


@scene("the numbers and the keys on the cards")
def _(this):
    open_cards(this, 1)
    window, control = this.window, Gdk.ModifierType.CONTROL_MASK

    def key(name, value, modifiers=0):
        taken = window.window_key(None, value, 0, modifiers)
        rest_badge(window)
        # GTK hides the focus some seconds after the last key.
        window.set_focus_visible(window.get_focus_visible())
        this.steps.append([f"key {name}", [str(bool(taken))]])
        settle(window)
        cards_note(this, f"after {name}")
        note(this, f"state after {name}")
    window.focus_widgets["s2"].grab_focus()
    key("control", Gdk.KEY_Control_L)
    assert window.number_hold and not window.numbers_shown
    wait_until(lambda: window.numbers_shown)
    this.step("numbers")
    cards_note(this, "shown numbers")
    key("control 2", Gdk.KEY_2, control)
    this.step("a pressed number")
    key("control 9", Gdk.KEY_9, control)
    window.window_key_released(None, Gdk.KEY_a, 0, 0)
    cards_note(this, "another key up")
    window.window_key_released(None, Gdk.KEY_Control_R, 0, 0)
    this.step("control up")
    key("plus", Gdk.KEY_plus, control | Gdk.ModifierType.SHIFT_MASK)
    key("minus", Gdk.KEY_minus, control)
    key("zero", Gdk.KEY_0, control)
    key("pending", Gdk.KEY_n, Gdk.ModifierType.ALT_MASK)
    key("pending again", Gdk.KEY_n, Gdk.ModifierType.ALT_MASK)
    key("a letter", Gdk.KEY_a, Gdk.ModifierType.ALT_MASK)
    window.set_focus_visible(True)
    window.focus_widgets["s2"].grab_focus()
    this.step("key focus")
    window.focus_widgets["s2"].asb_mute_button.grab_focus()
    this.step("the focus on a button")
    this.steps.append(["focus key", [str(window.focus_key()), str(window.copy_focus_button is window.focus_widgets["s2"].asb_mute_button)]])
    key("escape", Gdk.KEY_Escape)
    this.step("a card with no controls")
    window.focus_widgets["s3"].grab_focus()
    this.step("another card")
    window.focus_widgets["s2"].grab_focus()
    key("escape again", Gdk.KEY_Escape)
    window.focus_widgets["s2"].asb_copy_button.grab_focus()
    this.step("a button of a card with no controls")
    window.set_drawer_peek(True)
    this.step("the drawer")
    window.set_drawer_peek(False)
    key("x", Gdk.KEY_x)
    key("space", Gdk.KEY_space)
    this.step("typed")
    window.menu_button.popup()
    settle(window)
    key("control in a popover", Gdk.KEY_Control_L)
    key("zoom in a popover", Gdk.KEY_plus, control)
    key("number in a popover", Gdk.KEY_1, control)
    key("escape in a popover", Gdk.KEY_Escape)
    window.close_window_popovers()
    wait_until(lambda: not window.menu_button.get_popover().get_visible())
    window.set_focus(None)
    key("the last escape", Gdk.KEY_Escape)
    window.set_focus_visible(False)
    this.step("end")


@scene("cards with no controls that become Compact")
def _(this):
    open_cards(this, 1)
    window = this.window
    identity_of = lambda card: card and card.asb_focus_key

    def controls_note(name):
        dismissed = sorted(map(identity_of, getattr(window, "dismissed_cards", ())))
        lines = [f"key focus {identity_of(window.key_focus_row)} dismissed {' '.join(dismissed)}"]
        for identity in ("s0", "s1", "s2", "s3"):
            card = window.focus_widgets[identity]
            corner = [getattr(card, f"asb_{part}_button", None) for part in ("copy", "mute", "drawer", "pin")]
            lines.append(f"{identity} {'.'.join(sorted(card.get_css_classes()))} {' '.join(str(button.get_can_target()) for button in corner if button)}")
        this.steps.append([name, lines])

    def change_view(view):
        window.view_filter.set_selected(view)
        settle(window)

    def focus(identity):
        window.set_focus_visible(True)
        window.focus_widgets[identity].grab_focus()
        controls_note(f"focus {identity}")

    def escape(name):
        this.steps.append([f"escape {name}", [str(bool(window.window_key(None, Gdk.KEY_Escape, 0, 0)))]])
        controls_note(f"after escape {name}")

    def restore(name, card=None):
        try:
            window.restore_card_controls(card)
            is_done = True
        except AttributeError:
            is_done = False
        this.steps.append([f"restore {name}", [str(is_done)]])
        controls_note(f"after restore {name}")
    focus("s0")
    escape("in Comfortable")
    change_view(0)
    controls_note("Compact")
    focus("s1")
    focus("s2")
    restore("another card", window.focus_widgets["s1"])
    restore("the card", window.focus_widgets["s0"])
    restore("each card")
    escape("in Compact")
    change_view(1)
    controls_note("Comfortable")
    escape("in Comfortable again")
    escape("for the second time")
    change_view(0)
    focus("s3")
    change_view(1)
    focus("s2")
    escape("on another card")
    window.focus_widgets["s2"].asb_mute_button.grab_focus()
    controls_note("a button")
    focus("s0")
    this.step("end")


@scene("the pointer over the cards")
def _(this):
    open_cards(this, 1)
    window = this.window
    for x, y in ((20, 10), (20, 90), (300, 20), (246, 20), (30, 480)):
        window.hover_motion(None, x, y)
        cards_note(this, f"hover {x} {y}")
        this.steps.append([f"card {x} {y}", [str(window.card_at(x, y)), str(window.divider_at(x))]])
        if not getattr(window, "scroll_hover_blocked", False):
            settle(window)
            this.take("hover", window)
    window.scroll_hover_blocked = False
    window.hover_motion(None, 20, 10)
    settle(window)
    this.take("hover without a scroll", window)
    window.hover_motion(None, 246, 20)
    settle(window)
    this.take("no hover", window)
    for zoom in (100, 125):
        window.set_board_zoom(zoom)
        rest_badge(window)
        this.step(f"zoom {zoom}")
        place_cards(this, ["s0", "s1", "s2", "s3", "s4"])
        divider = window.column_pixel_width + 12 - 6
        this.steps.append([f"dividers {zoom}", [" ".join(str(x) for x in range(0, 1000) if window.divider_at(x))]])
        window.column_drag_begin(None, 10, 10)
        window.column_drag_update(None, 50, 0)
        window.column_drag_end()
        note(this, "no drag")
        window.column_drag_begin(None, divider, 10)
        for offset in (33, 47.5, 1000, -1000, 12.5):
            window.column_drag_update(None, offset, 0)
            note(this, f"drag {offset}")
        window.hover_motion(None, 20, 10)
        cards_note(this, "no hover in a drag")
        window.column_drag_end()
        note(this, "end")
        this.step("after the drag")
        window.reset_width()


def hold_scene(this):
    window = this.window
    fields = (frozenset(), "compact")
    rows = {row["id"]: row for row in window.dashboard["threads"]}

    def show(name, parts, inputs=fields, pins=(), order_now=False):
        held = window.hold_board_parts([rows[identity] for part in parts for identity in part], [[rows[identity] for identity in part] for part in parts], inputs, list(pins), order_now)
        window.column_parts = held
        this.steps.append([name, [" ".join(f"{row['id']}+{row.get('asbOrderGap', 0)}" for row in part) for part in held]
                           + [f"pending {int(window.order_pending)} timer {int(window.order_hold_timer is not None)} started {int(window.order_hold_started is not None)}"]])
    first, other = [["s0", "s1", "s2"], ["s3", "s4"]], [["s4", "s0", "s1"], ["s2", "s3"]]
    show("first", first)
    show("no pointer", other)
    window.board_pointer_motion(None, 50, 10)
    show("held", first)
    window.dashboard = {**window.dashboard, "threads": [row for row in window.dashboard["threads"] if row["id"] not in ("s4", "s1")]}
    show("held with gaps", first)
    show("a second gap", first)
    show("now", first, order_now=True)
    show("changed filter", first, inputs=(frozenset({"idle"}), "compact"))
    show("a new pin", other, inputs=(frozenset({"idle"}), "compact"), pins=("s0",))
    show("two pins", first, inputs=(frozenset({"idle"}), "compact"), pins=("s0", "s2"))
    show("a pin move", first, inputs=(frozenset({"idle"}), "compact"), pins=("s2", "s0"))
    window.window_key(None, Gdk.KEY_F5, 0, 0)
    show("after a key", other, inputs=(frozenset({"idle"}), "compact"), pins=("s2", "s0"))
    window.board_pointer_motion(None, 60, 10)
    show("held again", first, inputs=(frozenset({"idle"}), "compact"), pins=("s2", "s0"))
    window.release_order_hold()
    this.steps.append(["released", [str(window.order_press_guard), str(window.order_pending)]])
    window.board_pointer_motion(None, 60, 10)
    this.steps.append(["the same place", [str(window.order_press_guard)]])
    window.board_pointer_motion(None, 246, 10)
    show("held at a divider", other, inputs=(frozenset({"idle"}), "compact"), pins=("s2", "s0"))
    window.order_hold_seconds = .05
    window.cancel_order_hold()
    show("a short hold", first if window.column_parts != first else other, inputs=(frozenset({"idle"}), "compact"), pins=("s2", "s0"))
    wait_until(lambda: window.order_hold_timer is None)
    this.steps.append(["over", [repr(window.order_press_guard), str(window.order_pending)]])
    window.board_pointer_leave()
    this.steps.append(["left", [str(window.order_press_guard), str(window.order_pointer_inside)]])


@scene("the hold of the order")
def _(this):
    open_cards(this, 0, count=5)
    hold_scene(this)


# The content of the cards. `data` in the file has the sessions, so the Rust test has the same ones.


LAUGH = "\U0001f600"
UNTIL = 4_102_489_800_000


def card(name, **fields):
    return {"id": name, "provider": "codex", "providerLabel": "Codex", "title": f"The card with {name}", "cwd": "/example/field-notes", "projectName": "field-notes",
            "state": "idle", "canOpen": True, "reference": f"asb:1/0123456789abcdef/codex/{name}", **fields}


CARDS = [
    card("a working task", state="working", workingSinceMs=NOW - 185 * MINUTE), card("a working task to keep", state="working", discardResult=True, workingSinceMs=NOW - 20_000), card("an unread working task", state="working", unread=True, pending=True),
    card("a read result"), card("an unread result", unread=True, pending=True), card("a failed task", alert=True, pending=True, unread=True, lastOutcome="failed"),
    card("a stopped task", lastOutcome="stopped"), card("a limit", lastOutcome="limit", limitResetsAtMs=NOW + 135.5 * MINUTE), card("a limit that is over", lastOutcome="limit", limitResetsAtMs=1),
    card("a result to keep", discardResult=True), card("a question", state="waiting", questionAttention=True, pending=True), card("a read question", state="waiting", questionPending=True),
    card("a permission", state="waiting", actionRequired=True, actionAttention=True, pending=True), card("a read permission", state="waiting", actionRequired=True),
    card("no state", state="unknown", provider="strange"), card("a mute", muted=True, unread=True), card("a mute with an end", muted=True, mutedUntilMs=NOW + 25 * MINUTE),
    card("a pin", pinned=True, pinIndex=1), card("an unread pin", pinned=True, pinIndex=0, unread=True, pending=True),
    card("a remote session", remote=True, machineName="Studio", canOpen=False), card("a remote task", remote=True, machineName="A machine with a very long name", state="working", canOpen=False, workingSinceMs=NOW - 47 * MINUTE),
    card("an unread remote session", remote=True, unread=True, pending=True, canOpen=False, provider="claude-desktop-code"), card("a CLI session", surface="cli", canOpen=False, canResume=True),
    card("a view-only CLI session", surface="cli", canOpen=False, provider="antigravity", state="working"), card("a terminal", provider="opencode", inTerminal=True),
    card("Rune", provider="opencode", inRune=True, opensInRune=True), card("a choice", provider="opencode", openChoice=True, opensInRune=True),
    card("background work", state="working", backgroundCommands=1, backgroundAgents=12), card("one agent", backgroundAgents=1, provider="claude-code-cli"),
    card("a profile", provider="claude-desktop-code", sourceCount=2, sourceColor="#10a37f"), card("no reference", reference=None, referenceUnavailable="not-ready", provider="pi"),
    card("a long title", title="A title that does not fit on the two lines of a card, because it has many more words than a card has room for", projectName="a-project-with-a-very-long-name-that-ends-early"),
    card("odd letters", title=f"Größe\n  {LAUGH} \u202eabc\u202c x\0y", projectName="שלום"), card("nothing", title="", projectName="", cwd="", provider="mcode"),
    card("a drawer row", drawer=True), card("a question in the drawer", drawer=True, state="waiting", questionPending=True, muted=True),
    card("a permission in the drawer", drawer=True, state="waiting", actionRequired=True, drawerUntilMs=NOW + 160 * MINUTE), card("a pin in the drawer", drawer=True, pinned=True, pinIndex=2),
    card("an archived row", archived=True)]
for index, row in enumerate(CARDS):
    row["updatedAtMs"] = 1_790_000_000_000 - index * 60_000
card_board = lambda rows, **fields: dashboard(threads=rows, **fields)


TALLER = {"odd letters", "a long title", "a permission in the drawer"}


def take_cards(this, name, only=None):
    """A line for each card on the board (or only for one): its widgets and its picture. ASB_SCENE_TREES=<folder> writes the widgets of the cards, here and in the Rust test."""
    window = this.window
    # A column can get its cards late.
    count = None
    while count != len(window.focus_widgets):
        wait_until(this.is_idle)
        count = len(window.focus_widgets)
        settle(window)
        wait_until(this.is_idle)
    if window.timer:
        GLib.source_remove(window.timer)
        window.timer = None
    lines = []
    for engine in this.engines:
        lines += sorted(line.replace(window.ui_client_id, "<client>") for line in engine.requests)
        engine.requests.clear()
    for number, column in enumerate(window.list_columns):
        lines.append(f"column {number} {'shown' if column.get_parent() else 'hidden'} {column.get_width()} {' | '.join(card.asb_focus_key for card in asb.column_cards(column))}")
    for identity, shown_card in window.focus_widgets.items():
        if only in (None, identity):
            lines.append(f"card {identity} {digest(this, name, identity, tree(shown_card))} {picture(shown_card)}")
    lines.append(f"texts {window.layout_error.get_label()!r} {window.unread_setting_error.get_label()!r} {window.quit_engine_error.get_label()!r}")
    if not only:
        # A card that gets the focus scrolls into the view, and the time then decides how much of the scrollbar shows.
        lines.append(f"picture {picture(window)}")
    this.steps.append([name, lines])


def digest(this, step, name, lines):
    # A card can get a number for one frame of a new layout. The hidden label then keeps an empty name.
    text = re.sub(r'(asb-number .* visible=0) label=""', r"\1", "\n".join(lines))
    if folder := os.environ.get("ASB_SCENE_TREES"):
        Path(folder, re.sub("[^A-Za-z0-9.]+", "-", f"{this.name} {step} {name}")).write_text(text)
    return hashlib.sha256(text.encode()).hexdigest()[:16]


def open_board(this, rows, view, width=1000, height=800, **fields):
    this.engine.say("/api/dashboard", card_board(rows, **fields))
    this.open()
    # The pointer of the display can be over a card.
    this.window.set_can_target(False)
    this.window.set_default_size(width, height)
    wait_until(lambda: this.window.get_width() == width and getattr(this.window, "row_order", None) and this.is_idle())
    settle(this.window)
    this.window.view_filter.set_selected(view)


def zoom_to(this, zoom):
    this.window.set_board_zoom(zoom)
    rest_badge(this.window)


def scheme(this, value):
    STYLE.set_color_scheme(value)
    wait_until(lambda: any("/api/palette" in line for line in this.engine.requests))


def custom_theme(window):
    window.theme_mode.set_selected(1)
    for key, color in CUSTOM.items():
        window.color_buttons[key].set_rgba(asb.rgba(color))
    window.apply_theme()


for view in (0, 1):
    @scene(f"the content of the cards, view {view}")
    def _(this):
        open_board(this, CARDS, view)
        window = this.window
        take_cards(this, "start")
        for zoom in (80, 125, 200, 100):
            zoom_to(this, zoom)
            take_cards(this, f"zoom {zoom}")
        for width in (160, 200, 330, 240):
            window.width_control.set_value(width)
            take_cards(this, f"width {width}")
        window.background_counts_setting.set_active(True)
        take_cards(this, "background counts")
        zoom_to(this, 125)
        take_cards(this, "background counts, zoom 125")
        zoom_to(this, 100)
        window.background_counts_setting.set_active(False)
        take_cards(this, "no background counts")
        scheme(this, Adw.ColorScheme.FORCE_LIGHT)
        take_cards(this, "light")
        scheme(this, Adw.ColorScheme.FORCE_DARK)
        custom_theme(window)
        take_cards(this, "custom colors")
        window.reset_theme()
        window.drawer_only.set_active(True)
        take_cards(this, "the drawer")
        window.drawer_only.set_active(False)
        window.set_drawer_peek(True)
        take_cards(this, "a peek into the drawer")
        window.set_drawer_peek(False)
        window.archived = True
        window.filter_changed()
        take_cards(this, "archived")


BUTTONS = ("copy", "mute", "drawer", "read", "pin")
button_of = lambda card, name: getattr(card, f"asb_{name}_button", None)


def hover_scene(this, names, tags=BUTTONS):
    """The hover of each card with each tag open, and then the key focus on the card and on its buttons"""
    window = this.window
    for name in names:
        shown_card = window.card_for(name)
        assert window.set_row_hover(shown_card, True) is None
        take_cards(this, f"hover {name}", name)
        for part in tags[:3]:
            button = button_of(shown_card, part)
            if button and button.get_visible():
                window.show_copy_tag(button, True)
                take_cards(this, f"hover {name}, {part}", name)
                window.show_copy_tag(button, False)
        window.set_row_hover(shown_card, False)
        window.set_focus_visible(True)
        shown_card.grab_focus()
        take_cards(this, f"focus {name}", name)
        for part in tags:
            button = button_of(shown_card, part)
            if button and button.get_visible() and button.get_sensitive() and button.get_focusable():
                window.set_focus_visible(True)  # GTK ends it after three seconds.
                button.grab_focus()
                take_cards(this, f"focus {name}, {part}", name)
        window.set_focus(None)
        window.set_focus_visible(False)


def hover_board(this, width):
    # The baseline renders without an end when a taller card is not in the first columns of the view, so the board has no such cards.
    open_board(this, [row for row in CARDS if row["id"] not in TALLER], 1, width=700, height=700)
    this.window.width_control.set_value(width)
    take_cards(this, "start")


@scene("the hover and the key focus of the cards")
def _(this):
    hover_board(this, 300)
    hover_scene(this, ["an unread working task", "a read result", "a failed task", "a limit", "a permission", "a mute", "a pin", "a remote task", "an unread remote session",
                       "a view-only CLI session", "Rune", "background work", "no reference", "nothing"], tags=("copy", "mute", "drawer"))


for width, zoom in ((240, 125), (200, 100), (160, 100), (240, 80)):
    @scene(f"the hover and the key focus at the width {width} and the zoom {zoom}")
    def _(this):
        hover_board(this, width)
        zoom_to(this, zoom)
        hover_scene(this, ["an unread result", "a question", "a mute with an end", "a choice", "a remote session"])
        this.window.view_filter.set_selected(0)
        hover_scene(this, ["an unread result", "a choice"])


@scene("the feedback on the cards")
def _(this):
    open_board(this, CARDS, 1, width=700, height=700)
    window = this.window
    take_cards(this, "start")
    names = ("an unread result", "a read result", "a working task", "a remote session", "a question", "no reference")
    cards = [window.card_for(name) for name in names]
    wait = lambda: GLib.timeout_add(1_000_000, lambda: False)

    def update(name):
        for shown_card in cards:
            window.update_card_actions(shown_card)
        take_cards(this, name)
    for shown_card in cards:
        window.set_row_hover(shown_card, True)
        shown_card.asb_read_timer = wait()
    update("the check of a Read")
    for shown_card in cards:
        window.clear_read_feedback(shown_card)
        shown_card.asb_copy_timer = timer = wait()
        GLib.source_remove(timer)
    update("a copy")
    window.change_copy_kind("name")
    update("a copy of the name")
    window.show_copy_tag(cards[1].asb_copy_button, True)
    take_cards(this, "the tag of the copy")
    window.change_copy_kind("absolute")
    take_cards(this, "the other kind")
    window.show_copy_tag(cards[1].asb_copy_button, False)
    for shown_card in cards:
        shown_card.asb_mute_done = "Muted for 30 minutes"
    update("a mute")
    for shown_card in cards:
        shown_card.asb_copy_timer = shown_card.asb_mute_done = None
        window.session_actions.add(shown_card.asb_focus_key)
    update("requests that run")
    window.session_actions.clear()
    update("nothing")
    for choice in ("8h", "always"):
        window.change_mute_for(choice)
        window.change_mute_for(choice, drawer=True)
        update(f"the time {choice}")
    # A new mark ends the check of a Read.
    for shown_card in cards:
        shown_card.asb_read_timer = wait()
    this.engine.say("/api/dashboard", card_board([{**row, "title": row["title"] + "!", "alert": row["id"] == "a read result"} for row in CARDS]))
    window.refresh()
    take_cards(this, "a new list")
    this.steps.append(["the checks", [f"{shown_card.asb_focus_key} {bool(shown_card.asb_read_timer)}" for shown_card in cards]])
    for shown_card in cards:
        window.clear_read_feedback(shown_card)


@scene("the More card")
def _(this):
    open_board(this, [{**card(f"s{index}"), "updatedAtMs": 1_790_000_000_000 - index * MINUTE} for index in range(130)], 1)
    window = this.window
    for view in (1, 0):
        window.view_filter.set_selected(view)
        take_cards(this, f"view {view}")
        more = window.card_for(asb.MORE_ID)
        window.set_row_hover(more, True)
        take_cards(this, f"hover, view {view}")
        window.set_row_hover(more, False)
        window.set_focus_visible(True)
        more.grab_focus()
        take_cards(this, f"focus, view {view}")
        window.set_focus(None)
        # Else GTK ends it after three seconds, and a later render can give the focus back.
        window.set_focus_visible(False)
    window.view_filter.set_selected(1)
    window.card_limit_setting.set_selected(0)
    take_cards(this, "another limit")
    window.show_all_cards = True
    window.filter_changed()
    take_cards(this, "all")


@scene("the tooltips of the cards")
def _(this):
    open_board(this, CARDS, 1, width=700, height=300)
    window = this.window
    host = Gtk.Window(decorated=False)
    host.present()

    def take(name):
        lines = []
        for index, row in enumerate(CARDS):
            error = ("", "", "Could not open the session window. Try it again.")[index % 3]
            model = asb.tooltip_model(row, NOW, "/example", error, index % 4 == 1, index % 2 == 0)
            content = window.tooltip_content(row, model)
            host.set_child(content)
            settle(host)
            lines.append(f"{row['id']} {digest(this, name, row['id'], tree(content))} {picture(content)}")
        this.steps.append([name, lines])
    this.step("start")
    take("dark")
    for zoom in (80, 125, 200, 100):
        zoom_to(this, zoom)
        take(f"zoom {zoom}")
    scheme(this, Adw.ColorScheme.FORCE_LIGHT)
    settle(window)
    take("light")
    scheme(this, Adw.ColorScheme.FORCE_DARK)
    custom_theme(window)
    settle(window)
    take("custom colors")
    window.reset_theme()
    host.destroy()
    this.step("end")


for view in (0, 1):
    @scene(f"the changes of the cards, view {view}")
    def _(this):
        rows = [dict(row) for row in CARDS if not row.get("drawer") and not row.get("archived")]
        open_board(this, rows, view)
        window = this.window
        take_cards(this, "start")

        def change(name, **fields):
            this.engine.say("/api/dashboard", card_board(rows, **fields))
            window.refresh()
            wait_until(this.is_idle)
            take_cards(this, name)
        by_id = {row["id"]: row for row in rows}
        by_id["a view-only CLI session"].update(pinned=True, pinIndex=0)
        by_id["a read result"].update(updatedAtMs=1_790_000_900_000, unread=True, pending=True)
        change("a new order")
        rows.remove(by_id["a stopped task"])
        rows[3:5] = []
        change("removed rows")
        rows.append(card("a new session", updatedAtMs=1_790_001_000_000))
        change("a new row")
        by_id["a profile"]["sourceColor"] = "#ff0000"
        change("a new profile color")
        by_id["a profile"]["sourceCount"] = 1
        change("one profile")
        by_id["a question"].update(questionAttention=False, questionPending=False, state="working", pending=False)
        by_id["a mute"]["muted"] = False
        by_id["a pin"]["pinned"] = False
        by_id["a CLI session"].update(surface="", canOpen=True)
        by_id["a choice"].update(openChoice=False)
        by_id["a remote session"].update(machineName="Laptop")
        by_id["a limit"].pop("limitResetsAtMs")
        change("other states")
        change("the same again", messages=[{}])
        window.view_filter.set_selected(1 - view)
        take_cards(this, "the other view")
        window.view_filter.set_selected(view)
        take_cards(this, "back")
        zoom_to(this, 150)
        take_cards(this, "zoom 150")
        zoom_to(this, 100)
        window.set_pending(True)
        take_cards(this, "only pending")
        window.set_pending(False)
        window.search.set_text("no such session")
        wait_until(lambda: not window.row_order)
        take_cards(this, "nothing found")
        window.search.set_text("")
        wait_until(lambda: window.row_order)
        take_cards(this, "found again")
        window.background_counts_setting.set_active(True)
        take_cards(this, "background counts")
        os.chmod(this.folder.name, 0o500)
        window.background_counts_setting.set_active(False)
        window.sounds_setting.set_active(False)
        os.chmod(this.folder.name, 0o700)
        error = re.sub(r"[.]asb-[a-z0-9_]+", "<new>", window.layout_error.get_label().replace(str(Path.cwd()), "<folder>"))
        this.steps.append(["a failed save", [error, str(window.background_counts_setting.get_active()), str(window.sounds_setting.get_active())]])
        window.sounds_setting.set_active(False)
        this.steps.append(["a good save", [this.layout.read_text(), window.layout_error.get_label()]])
        rows[:] = []
        change("no session")


@scene("the settings that ask the engine")
def _(this):
    rows = CARDS[:4]
    open_board(this, rows, 1)
    window = this.window
    take_cards(this, "start")

    def ask(name, reply, status=200):
        this.engine.say("/api/settings/unread", reply, status)
        window.persistent_unread.set_active(not window.persistent_unread.get_active())
        is_sensitive = window.persistent_unread.get_sensitive()
        wait_until(lambda: not window.unread_setting_loading)
        take_cards(this, name)
        this.steps.append([f"{name}: state", [str(value) for value in (is_sensitive, window.persistent_unread.get_sensitive(), window.persistent_unread.get_active())]])
    ask("off", {"changed": True, "persistentUnread": False, "dashboard": card_board(CARDS[4:7], persistentUnread=False)})
    ask("an error", {"error": "The setting does not change."}, 500)
    ask("no value", {"changed": True, "dashboard": card_board(rows)})
    ask("no list", {"changed": True, "persistentUnread": True})
    ask("an odd value", {"changed": True, "persistentUnread": 0, "dashboard": card_board(rows)})
    this.engine.say("/api/engine/stop", {"error": "The engine does not stop."}, 500)
    window.quit_engine()
    this.steps.append(["a stop", [str(window.quit_engine_button.get_sensitive())]])
    wait_until(window.quit_engine_button.get_sensitive)
    take_cards(this, "no stop")
    this.engine.say("/api/engine/stop", {"stopping": True})
    window.quit_engine()
    wait_until(lambda: window.closed)
    this.steps.append(["stopped", [repr(window.quit_engine_error.get_label()), str(window.quit_engine_button.get_sensitive())]])


@scene("the columns that fill after a render")
def _(this):
    rows = [{**card(f"s{index}"), "updatedAtMs": 1_790_000_000_000 - index * MINUTE} for index in range(700)]
    open_board(this, rows, 1)
    window = this.window
    window.card_limit_setting.set_selected(4)
    # The tick would send more requests in a slow run.
    GLib.source_remove(window.timer)
    window.timer = None
    # The widths are not the ones of Preferences: the screen has no room for 12 of those columns.
    # The board is longer than the view at each place, also with no card in its columns: at its end, the time decides if the place moves before a fill
    # makes the board longer.
    for name, view, column, far in (("1 column", 1, 600, 1500), ("5 columns", 1, 180, 1500), ("12 columns", 1, 70, 1500), ("1 Compact column", 0, 600, 1500),
                                    ("5 Compact columns", 0, 180, 1500), ("12 Compact columns", 0, 70, 700)):
        window.view_filter.set_selected(view)
        window.column_width = column
        window.render()
        wait_until(this.is_idle)
        settle(window)
        # The render puts the board back to its old place in an idle.
        run_idle_work()
        for place in (0, far):
            window.scroll.get_hadjustment().set_value(place)
            wait_until(this.is_idle)
            window.layout_signature = None
            window.render()
            clock = window.get_frame_clock()
            fills = [sorted(window.filled_columns)]
            handler = clock.connect("after-paint", lambda _clock: fills.append(sorted(window.filled_columns)))
            wait_until(this.is_idle)
            # A second render can follow the first frame, and it starts the fill again.
            for _ in range(2):
                settle(window)
                wait_until(lambda: not window.side_columns)
            settle(window)
            clock.disconnect(handler)
            fills = [fill for index, fill in enumerate(fills) if index == 0 or fill != fills[index - 1]]
            this.steps.append([f"{name} at {place}", [f"columns {window.actual_columns} in view {window.fill_view} capacity {window.capacity}", *(" ".join(map(str, fill)) for fill in fills)]])


# The row panel, the actions of a session, the toast, and the open


def set_states(widget):
    """The busy, disabled, and checked state"""
    states = (("busy", Gtk.AccessibleState.BUSY, 2), ("disabled", Gtk.AccessibleState.DISABLED, 2), ("checked", Gtk.AccessibleState.CHECKED, 3))
    is_set = lambda state, value: LIBRARY.gtk_test_accessible_check_state(ctypes.c_void_p(hash(widget)), int(state), value) is None
    return " ".join(f"{name}={value}" for name, state, count in states for value in range(1, count) if is_set(state, value))


def panel_buttons(panel):
    return [("open", panel.asb_open), ("cli", panel.asb_cli), ("messages", panel.asb_messages), *panel.asb_actions.items(), *panel.asb_copies.items(), ("back", panel.asb_times_back),
            *panel.asb_times.items()]


def panel_lines(this, step, name):
    """The place of the panel, its rows, its widgets, and its picture"""
    window, panel = this.window, this.window.context_menu
    if panel:
        # The pointer of the display can be over the panel.
        panel.set_can_target(False)
        wait_until(panel.get_mapped)
    settle(window)
    if window.context_menu is None:
        return [f"{name} no panel"]
    settle(panel)
    _found, place = panel.get_pointing_to()
    focus = window.get_focus()
    focused = [slot for slot, button in panel_buttons(panel) if button is focus]
    texts = [f"{slot}{' shown' if button.get_mapped() else ''} {set_states(button)}{shortcut(button)}" for slot, button in panel_buttons(panel)]
    lines = [*texts, *tree(panel)]
    return [f"{name} at {place.x},{place.y} {int(panel.get_position())} size {panel.get_width()}x{panel.get_height()} focus {' '.join(focused)} "
            f"{digest(this, step, name, lines)} {picture(panel)}"]


def take_panel(this, step):
    this.steps.append([step, panel_lines(this, step, "panel")])


def close_panel(this):
    if this.window.context_menu:
        this.window.context_menu.popdown()
    # The pointer of the display leaves the panel now, and not in a later step.
    this.window.get_display().sync()
    settle(this.window)
    run_idle_work()
    this.window.set_focus(None)


def take_panels(this, step, names):
    """The panel of each of these cards, one after the other"""
    lines = []
    for name in names:
        this.window.show_context(this.window.card_for(name))
        lines += panel_lines(this, step, name)
        close_panel(this)
    this.steps.append([step, lines])


def panel_board(this, rows, width=1000, height=800):
    open_board(this, rows, 1, width, height)
    this.step("start")


def end(this):
    """The requests and the closed panel. The cards have their own scenes: the pointer of the display can stay on a card when a panel closes."""
    wait_until(this.is_idle)
    requests = sorted(line.replace(this.window.ui_client_id, "<client>") for line in this.engine.requests)
    this.engine.requests.clear()
    this.steps.append(["end", [*requests, f"closed {this.window.context_menu is None}"]])


def take_row_states(this, step):
    """A row under the pointer, a pressed row, and a row with the key focus"""
    window, flags = this.window, Gtk.StateFlags
    window.show_context(window.card_for("a pin"))
    panel = window.context_menu
    row = panel.asb_copies["name"]
    lines = panel_lines(this, step, "rest")
    for name, state in (("hover", flags.PRELIGHT), ("press", flags.ACTIVE)):
        row.set_state_flags(state, False)
        lines += panel_lines(this, step, name)
        row.unset_state_flags(state)
    window.set_focus_visible(True)
    panel.asb_actions["pin"].grab_focus()
    lines += panel_lines(this, step, "key focus")
    window.set_focus_visible(False)
    close_panel(this)
    this.steps.append([step, lines])


FEW = ("a working task", "a limit", "a permission in the drawer", "a mute with an end", "a pin", "an unread remote session", "a CLI session", "a choice", "background work",
       "a long title", "no reference")


@scene("the row panel of each kind of card")
def _(this):
    panel_board(this, CARDS)
    window = this.window
    shown_ids = lambda: [row["id"] for row in window.visible_rows()]
    window.background_counts_setting.set_active(True)
    take_panels(this, "the board", shown_ids())
    window.change_copy_kind("name")
    window.change_mute_for("always")
    window.change_mute_for("1d", drawer=True)
    take_panels(this, "other choices", shown_ids())
    window.drawer_only.set_active(True)
    settle(window)
    take_panels(this, "the drawer", shown_ids())
    window.drawer_only.set_active(False)
    window.archived = True
    window.filter_changed()
    settle(window)
    take_panels(this, "archived", ["an archived row"])
    end(this)


@scene("the row panel in each zoom and color scheme")
def _(this):
    panel_board(this, [{**row, "drawer": False} for row in CARDS if row["id"] in FEW])
    window = this.window
    for zoom in (80, 200, 100):
        zoom_to(this, zoom)
        settle(window)
        wait_until(this.is_idle)
        settle(window)
        take_panels(this, f"zoom {zoom}", FEW)
    scheme(this, Adw.ColorScheme.FORCE_LIGHT)
    settle(window)
    take_panels(this, "light", FEW)
    scheme(this, Adw.ColorScheme.FORCE_DARK)
    custom_theme(window)
    settle(window)
    take_panels(this, "custom colors", FEW)
    take_row_states(this, "the rows in custom colors")
    window.reset_theme()
    settle(window)
    take_row_states(this, "the rows in the colors of GNOME")
    # A zoom change fits an open panel again.
    window.show_context(window.card_for("a mute with an end"))
    for zoom in (125, 80, 100):
        zoom_to(this, zoom)
        take_panel(this, f"open panel, zoom {zoom}")
    close_panel(this)
    end(this)


@scene("the place of the row panel")
def _(this):
    panel_board(this, [row for row in CARDS if not row.get("drawer")])
    window = this.window
    for width, height in ((1000, 800), (420, 500), (300, 420)):
        window.set_default_size(width, height)
        wait_until(lambda: window.get_width() == width and window.get_height() == height)
        settle(window)
        wait_until(this.is_idle)
        settle(window)
        # The columns that are not in the view get their cards at different times.
        ids = [[row["id"] for row in part] for part in window.column_parts if part]
        for name in dict.fromkeys((ids[0][0], ids[0][-1], ids[-1][0], ids[-1][-1], ids[len(ids) // 2][len(ids[0]) // 2])):
            lines = []
            shown_card = window.card_for(name)
            settle(window)
            for x, y in ((None, None), (0, 0), (shown_card.get_width(), shown_card.get_height()), (30.4, 20.6)):
                window.show_context(shown_card, x, y)
                lines += panel_lines(this, f"{width}x{height}", f"{name} {x} {y}")
                close_panel(this)
            this.steps.append([f"{width}x{height} {name}", lines])
    end(this)


@scene("the time list of the row panel")
def _(this):
    panel_board(this, [{**row, "drawer": False} for row in CARDS], 700, 900)
    window = this.window
    for name in ("an unread result", "a failed task"):
        for y in (None, "above"):
            shown_card = window.card_for(name)
            if y is None:
                window.show_context(shown_card)
            else:
                # A point near the bottom of the window opens the panel above it.
                _found, point = window.compute_point(shown_card, Graphene.Point().init(200, 870))
                window.show_context(shown_card, point.x, point.y)
            panel = window.context_menu
            take_panel(this, f"{name}, {y}: open")
            for slot in ("mute", "drawer", "mute"):
                window.show_mute_times(panel, True, slot)
                take_panel(this, f"{name}, {y}: the times of {slot}")
                window.show_mute_times(panel, False)
                take_panel(this, f"{name}, {y}: back from {slot}")
            for choice in ("1h", "always"):
                window.change_mute_for(choice)
                window.change_mute_for(choice, drawer=True)
                window.show_mute_times(panel, True, "drawer")
                take_panel(this, f"{name}, {y}: the time {choice}")
                window.show_mute_times(panel, False)
            window.change_mute_for("30m")
            close_panel(this)
    # A mute that comes while the list is open closes the list.
    window.show_context(window.card_for("a read result"))
    settle(window)
    window.show_mute_times(window.context_menu, True, "mute")
    rows = [{**row, "drawer": False, **({"muted": True} if row["id"] == "a read result" else {})} for row in CARDS]
    this.engine.say("/api/dashboard", card_board(rows))
    window.refresh()
    wait_until(this.is_idle)
    take_panel(this, "a mute with an open list")
    for slot in ("mute", "drawer"):
        window.show_mute_times(window.context_menu, True, slot)
        take_panel(this, f"no list for {slot}")
    close_panel(this)
    end(this)


class NoClipboard:
    def set(self, _text):
        raise TypeError("the clipboard is away")


@scene("the changes of an open row panel")
def _(this):
    rows = [{**row, "drawer": False} for row in CARDS]
    by_id = {row["id"]: row for row in rows}
    panel_board(this, rows)
    window = this.window
    window.copy_feedback_ms = 1_000_000

    def change(name, identity=None, **fields):
        if identity:
            by_id[identity].update(fields)
            this.engine.say("/api/dashboard", card_board(rows))
            window.refresh()
            wait_until(this.is_idle)
        window.sync_row_panel()
        take_panel(this, name)
    window.show_context(window.card_for("a pin"))
    panel = window.context_menu
    for kind in asb.COPY_KINDS:
        window.panel_copy(panel.asb_copies[kind], kind)
        change(f"a copy of the {kind}")
    window.clear_copy_feedback(panel)
    change("the end of the check")
    real_clipboard, window.get_clipboard = window.get_clipboard, NoClipboard
    for kind in asb.COPY_KINDS:
        window.panel_copy(panel.asb_copies[kind], kind)
        change(f"no copy of the {kind}")
    window.get_clipboard = real_clipboard
    window.panel_copy(panel.asb_copies["name"], "name")
    change("a copy after an error")
    change("a new title ends the check", "a pin", title="Another title")
    window.open_errors["a pin"] = "Could not change this session. Try it again."
    change("an error of an action")
    window.session_actions.add("a pin")
    change("a running request")
    change("a change during the request", "a pin", unread=True, pending=True, state="waiting", questionAttention=True, reference=None)
    window.session_actions.clear()
    change("the end of the request")
    # A row that gets insensitive loses the focus, and the panel closes with it.
    panel.asb_messages.grab_focus()
    window.opening.add("a pin")
    change("it opens")
    window.opening.clear()
    window.open_errors.pop("a pin", None)
    change("it has opened")
    window.change_copy_kind("name")
    change("another copy choice")
    window.change_mute_for("8h")
    change("another time")
    change("a mute", "a pin", muted=True, mutedUntilMs=NOW + 125 * MINUTE)
    change("the only pin", "an unread pin", pinned=False)
    change("the first pin", "a permission", pinned=True, pinIndex=7)
    change("no pin", "a pin", pinned=False)
    change("a pin again", "a pin", pinned=True)
    change("it works", "a pin", muted=False, state="working", questionAttention=False, unread=False, pending=False)
    change("a result", "a pin", state="idle", unread=True, pending=True, alert=True)
    change("it goes in the drawer", "a pin", discardResult=True)
    change("it cannot open", "a pin", canOpen=False, provider="pi")
    change("a choice", "a pin", canOpen=True, provider="opencode", openChoice=True, opensInRune=True)
    change("no choice", "a pin", openChoice=False)
    rows.remove(by_id["a pin"])
    this.engine.say("/api/dashboard", card_board(rows))
    window.refresh()
    wait_until(this.is_idle)
    change("the session is gone")
    end(this)


@scene("the keys of the row panel")
def _(this):
    panel_board(this, [{**row, "drawer": False} for row in CARDS], 700, 900)
    window = this.window
    shift, control, alt = Gdk.ModifierType.SHIFT_MASK, Gdk.ModifierType.CONTROL_MASK, Gdk.ModifierType.ALT_MASK
    names = {"Down": Gdk.KEY_Down, "Up": Gdk.KEY_Up, "Left": Gdk.KEY_Left, "Right": Gdk.KEY_Right, "Tab": Gdk.KEY_Tab, "back Tab": Gdk.KEY_ISO_Left_Tab, "Escape": Gdk.KEY_Escape,
             "a": Gdk.KEY_a}

    def press(name, modifiers=0):
        panel = window.context_menu
        taken = window.panel_key(SimpleNamespace(get_widget=lambda: panel), names[name], 0, modifiers)
        focus = window.get_focus()
        focused = [slot for slot, button in panel_buttons(panel) if button is focus]
        this.steps.append([f"key {name} {int(modifiers)}", [f"{bool(taken)} {' '.join(focused)} {panel.asb_pages.get_visible_child_name()} {window.mute_for} {window.drawer_for}"]])
    window.show_context(window.card_for("a failed task"))
    settle(window)
    press("Up")
    for _index in range(9):
        press("Down")
    press("Tab", shift)
    press("back Tab", shift)
    press("Tab")
    press("Down", control)
    for slot in ("mute", "drawer"):
        window.context_menu.asb_actions[slot].grab_focus()
        for name in ("Right", "Right", "Left"):
            press(name)
        press("Left", alt)
    press("Escape")
    window.show_mute_times(window.context_menu, True, "drawer")
    for name in ("Down", "Down", "Tab", "Up", "a", "Right"):
        press(name)
    press("Escape", control)
    press("Escape")
    take_panel(this, "the panel at the end")
    close_panel(this)
    window.set_focus_visible(False)
    end(this)


@scene("the actions of the cards")
def _(this):
    rows = [{**row, "drawer": False} for row in CARDS[:20]]
    by_id = {row["id"]: row for row in rows}
    panel_board(this, rows)
    window = this.window
    window.copy_feedback_ms = 1_000_000
    renders, render_board = [0], window.render_board

    def counted_render(*args, **kwargs):
        renders[0] += 1
        return render_board(*args, **kwargs)
    window.render_board = counted_render

    def values(row):
        return f"{row['title']!r} {' '.join(str(bool(row.get(key))) for key in ('unread', 'pending', 'muted', 'drawer', 'discardResult', 'pinned'))}"

    def session_state(identity):
        """The session in the list of the board and on its card, and all pins"""
        shown_card, threads = window.focus_widgets.get(identity), window.dashboard["threads"]
        pins = [f"{row['id']} {row['pinIndex']}" for row in threads if row.get("pinned")]
        return (f"list {values(next(row for row in threads if row['id'] == identity))} card {values(shown_card.asb_thread) if shown_card else None} "
                f"check {bool(shown_card and getattr(shown_card, 'asb_read_timer', None))} pins {', '.join(pins)} renders {renders[0]}")

    def act(name, identity, reply=None, status=200, focus=None, **fields):
        by_id[identity].update(fields)
        if reply is None:
            # The next list has the title without the mark, so the row of the answer shows only until then.
            reply = {"changed": True, "marked": True, "thread": {**by_id[identity], "title": by_id[identity]["title"] + "!"}}
        this.engine.say(f"/api/threads/{asb.quote(identity, safe='')}/{'move-pin' if name.startswith('pin-') else name}", reply, status)
        this.engine.say("/api/dashboard", card_board(rows))
        if focus:
            window.ensure_card_controls(window.card_for(identity))
            window.set_focus_visible(True)
            getattr(window.card_for(identity), f"asb_{focus}_button").grab_focus()
        renders[0] = 0
        window.row_action(None, GLib.Variant("s", identity), name)
        running = sorted(window.session_actions)
        wait_until(lambda: not window.session_actions)
        answered = session_state(identity)
        shown_card = window.focus_widgets.get(identity)
        if shown_card and getattr(shown_card, "asb_read_timer", None):
            GLib.source_remove(shown_card.asb_read_timer)
            shown_card.asb_read_timer = GLib.timeout_add(1_000_000, lambda: False)
        wait_until(this.is_idle)
        settle(window)
        run_idle_work()
        this.steps.append([f"{name} {identity}: state", [f"running {running} errors {sorted(window.open_errors.items())} place {getattr(window, 'read_place', None)}", f"answer: {answered}",
                                                         f"next list: {session_state(identity)}", f"focus {window.focus_key()} {getattr(window.get_focus(), 'asb_card_action', None)}"]])
        window.set_focus(None)
        window.set_focus_visible(False)
        take_cards(this, f"{name} {identity}")

    def pins(*order):
        """The answer with this order. The next list has it too."""
        for row in rows:
            row.update(pinned=row["id"] in order, pinIndex=order.index(row["id"]) if row["id"] in order else -1)
        return {"changed": True, "pinnedOrder": order}
    act("mark-read", "an unread result", focus="read", unread=False, pending=False)
    act("mark-unread", "a read result", unread=True, pending=True, manualUnread=True)
    # Only `marked` counts for this action.
    act("mark-unread", "a stopped task", {"changed": True})
    act("pin", "a stopped task", pins("an unread pin", "a pin", "a stopped task"), focus="pin")
    act("pin-up", "a stopped task", pins("an unread pin", "a stopped task", "a pin"))
    act("pin-down", "an unread pin", pins("a stopped task", "an unread pin", "a pin"), focus="pin")
    act("unpin", "a pin", {"error": "The pin does not change."}, 500, focus="pin")
    act("unpin", "a pin", pins("a stopped task", "an unread pin"), focus="pin")
    for choice in ("30m", "always"):
        window.change_mute_for(choice)
        window.change_mute_for("8h" if choice == "30m" else choice, drawer=True)
        act("mute", "a working task", focus="mute", muted=True)
        act("drawer-in", "a failed task", focus="drawer", drawer=True)
        act("drawer-out", "a failed task", drawer=False)
        act("unmute", "a working task", muted=False)
    act("discard-result", "a limit that is over", discardResult=True)
    act("discard-result", "a working task", discardResult=True)
    act("keep-result", "a working task", discardResult=False)
    # The card leaves the board with the answer.
    window.pending = True
    window.filter_changed()
    act("mark-read", "a failed task", focus="read", unread=False, pending=False)
    for card_id in window.focus_widgets:
        window.cancel_card_copy(window.focus_widgets[card_id])
        window.clear_read_feedback(window.focus_widgets[card_id])
    this.step("end")


@scene("the open of the cards and the toast")
def _(this):
    rows = [row for row in CARDS if not row.get("drawer")]
    panel_board(this, rows, 700, 700)
    window = this.window
    for name in ("a CLI session", "Rune", "a read result", "odd letters"):
        for via in (None, "cli"):
            status, reply = (200, {"opened": True}) if via else (500, {"error": "Could not open the session."})
            this.engine.say(f"/api/threads/{asb.quote(name, safe='')}/open", reply, status)
            window.open_row(None, window.card_for(name), via)
            title = window.card_for(name).asb_title_label.get_label()
            busy = set_states(window.card_for(name))
            wait_until(lambda: not window.opening)
            take_cards(this, f"open {name} {via}", name)
            this.steps.append([f"open {name} {via}: state", [f"{title!r} {busy} {set_states(window.card_for(name))} errors {sorted(window.open_errors.items())}"]])
    for width in (700, 420, 300):
        window.set_default_size(width, 700)
        wait_until(lambda: window.get_width() == width)
        for name in ("a remote session", "a view-only CLI session", "no state", "nothing"):
            shown_card = window.card_for(name)
            shown_card.asb_thread["canOpen"] = False
            window.open_row(None, shown_card)
            settle(window)
            toast = window.no_open_toast
            lines = tree(window.toast_overlay)
            this.steps.append([f"toast {name}, width {width}", [f"{toast.asb_identity} {digest(this, f'toast {width}', name, lines)} {picture(window.toast_overlay)}"]])
            for identity in (name, "a read result", None):
                this.steps.append(["dismiss", [f"{window.dismiss_no_open_toast(identity)} {window.no_open_toast is None}"]])
    window.open_row(None, window.card_for("a remote session"))
    window.no_open_toast.emit("button-clicked")
    window.show_context(window.card_for("a long title"))
    window.context_menu.asb_messages.emit("clicked")
    run_idle_work()
    this.steps.append(["messages", APPLICATION.shown[:]])
    APPLICATION.shown.clear()
    window.dismiss_no_open_toast()
    window.set_focus(None)
    this.step("end")


@scene("Show all in a narrow window")
def _(this):
    open_board(this, [{**card(f"s{index}"), "updatedAtMs": 1_790_000_000_000 - index * MINUTE} for index in range(130)], 1, 420, 500)
    window = this.window
    for has_focus in (True, False):
        window.show_all_cards = False
        window.filter_changed()
        wait_until(this.is_idle)
        more = window.card_for(asb.MORE_ID)
        window.set_focus_visible(has_focus)
        if has_focus:
            more.grab_focus()
        else:
            window.set_focus(None)
            window.cancel_scroll()
            window.scroll.get_hadjustment().set_value(300)
        settle(window)
        window.open_row(None, more)
        wait_until(this.is_idle)
        settle(window)
        run_idle_work()
        settle(window)
        window.cancel_scroll()
        this.steps.append([f"all, focus {has_focus}", [f"{window.focus_key()} {number(window.scroll.get_hadjustment().get_value())} {len(window.row_order)}"]])
        window.set_focus(None)
        window.set_focus_visible(False)
    this.step("end")


# Most lines are in many steps, so a step has the numbers of its lines.
numbers = {}
steps_of = lambda steps: [[name, [numbers.setdefault(line, len(numbers)) for line in lines]] for name, lines in steps]
output = ",\n".join(f"{json.dumps(name)}: {json.dumps(steps_of(steps), separators=(',', ':'))}" for name, steps in scenes.items())
print(f'{{"scenes": {{\n{output}\n}}, "lines": [\n' + ",\n".join(json.dumps(line, ensure_ascii=False) for line in numbers) + f'\n], "cards": {json.dumps(CARDS, ensure_ascii=False)}}}')
