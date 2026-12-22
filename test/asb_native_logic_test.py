"""Native data, scheduling, and row reuse checks, without GTK or a display."""
import ast
import copy
from datetime import datetime, timezone
import io
import itertools
import json
import os
import random
import re
import sys
from pathlib import Path, PureWindowsPath
from tempfile import TemporaryDirectory
import threading
import time
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch


SOURCE = Path(__file__).parents[1] / "scripts" / "asb-native.py"
TREE = ast.parse(SOURCE.read_text())
NODES = TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))]
WINDOW = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardWindow"))
WINDOW.bases = []
SOURCES = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "AppSourcesEditor"))
SOURCES.bases = []
PREFERENCES = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "PreferencesWindow"))
PREFERENCES.bases = []
PHONE = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "PhoneEditor"))
PHONE.bases = []
ACCOUNTS = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "AIAccountsEditor"))
ACCOUNTS.bases = []
MACHINES = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "MachinesEditor"))
MACHINES.bases = []
BACKUPS = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "UsageBackupEditor"))
BACKUPS.bases = []
MARKER = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SourceMarker"))
MARKER.bases = []
APPLICATION = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardApplication"))
APPLICATION.bases = []
STRIP = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SessionStrip"))
STRIP.bases = []
USAGE_CHART = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "UsageChart"))
USAGE_CHART.bases = []
COLUMN = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SessionColumn"))
COLUMN.bases = []
# The signal helper follows the GI import block, so it is not in NODES.
SIGNAL = next(node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name == "unix_signal_add")
# The color helpers of the Board and the activity windows, and the row panel label helper, also follow the GI import block.
COLORS = [node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name in ("rgba", "hex_color", "native_colors", "set_panel_label")]
NODES.extend(node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name in ("tunnel_origin", "tunnel_state", "tunnel_plan"))
SCOPE = {"__file__": str(SOURCE)}
exec(compile(ast.Module(body=NODES + [SIGNAL] + COLORS + [USAGE_CHART, STRIP, COLUMN, MARKER, SOURCES, PHONE, ACCOUNTS, MACHINES, BACKUPS, PREFERENCES, WINDOW, APPLICATION],
                        type_ignores=[]), str(SOURCE), "exec"), SCOPE)
SCOPE["SessionColumn"] = lambda **kwargs: SCOPE["Gtk"].ListBox(**kwargs)
Window = SCOPE["SwitchboardWindow"]
# GDK key constants used by the card Alt-key handler, without importing GTK for logic checks.
SCOPE.update(CARD_KEY_MASK=4 | 8 | 1 | (1 << 26) | (1 << 28), CARD_KEY_ALT=8,
             CARD_KEY_SLOTS={ord(letter): slot for letter, slot in (("r", "read"), ("d", "drawer"), ("m", "mute"), ("p", "pin"), ("c", "copy"), ("w", "discard"))})
# The Gtk.Window base is not in this scope: a window here is in the foreground, as a board that is active.
Window.is_active = lambda _self: True
# It is also shown: the GTK suite checks board_shown() with a real surface.
Window.board_shown = lambda _self: True
# Layout-only windows have no GTK search entry. Tests that edit the search set their own.
Window.search = SimpleNamespace(get_text=lambda: "")
SourcesEditor = SCOPE["AppSourcesEditor"]
Preferences = SCOPE["PreferencesWindow"]
PhoneEditor = SCOPE["PhoneEditor"]
REQUEST_ASYNC = SCOPE["request_async"]
# The real set_icon() loads a Gio.FileIcon; the GTK suite checks the files.
SCOPE["set_icon"] = Mock()
SCOPE["CardTitle"] = lambda: SCOPE["label"]("")
SCOPE["CompactTitle"] = lambda: SCOPE["label"]("", "asb-title")
SCOPE["FolderCaption"] = lambda **_kwargs: SCOPE["label"]("")
# The heap trim test sets its own malloc_trim; the GLib stubs of the other tests have no timers for it.
SCOPE["MALLOC_TRIM"] = None
asb = SimpleNamespace(**SCOPE)
FIXTURE_PATH = Path(__file__).with_name("asb_native_test.py")
FIXTURE_TREE = ast.parse(FIXTURE_PATH.read_text())
FIXTURE_NODES = [node for node in FIXTURE_TREE.body
                 if isinstance(node, ast.Assign) and any(isinstance(target, ast.Name)
                    and target.id in ("NOW", "FIXTURE", "CUSTOM") for target in node.targets)
                 or isinstance(node, ast.FunctionDef) and node.name == "mock_dashboard"]
exec(compile(ast.Module(body=FIXTURE_NODES, type_ignores=[]), str(FIXTURE_PATH), "exec"), globals())


class Reply(io.BytesIO):
    """A urllib reply: the body and its headers."""
    def __init__(self, body, headers=None):
        super().__init__(body)
        self.headers = headers or {}


class Box:
    def __init__(self, **_kwargs):
        self.children, self.parent = [], None
        self.label = ""

    def get_margin_start(self):
        return 4

    def get_spacing(self):
        return 12

    def set_margin_top(self, value):
        self.margin_top = value

    def add_tick_callback(self, *_args):
        return 1

    def remove_tick_callback(self, _handler):
        pass

    def append(self, child):
        self.children.append(child)
        child.parent = self

    def insert(self, child, position):
        self.children.insert(position, child)
        child.parent = self

    def remove(self, child):
        self.children.remove(child)
        child.parent = None

    def get_parent(self):
        return self.parent

    def is_ancestor(self, other):
        parent = self.parent
        while parent is not None and parent is not other:
            parent = parent.parent
        return parent is not None

    def get_first_child(self):
        return self.children[0] if self.children else None

    def get_row_at_index(self, index):
        return self.children[index] if index < len(self.children) else None

    def get_next_sibling(self):
        siblings = self.parent.children
        index = siblings.index(self) + 1
        return siblings[index] if index < len(siblings) else None

    def has_css_class(self, _value):
        return False

    def has_focus(self):
        return False

    def is_focus(self):
        return False

    def add_css_class(self, _value):
        pass

    def connect(self, *_args):
        return 1

    def disconnect(self, _handler):
        pass

    def set_label(self, value):
        self.label = value

    def set_size_request(self, width, height):
        self.size_request = (width, height)

    def get_visible(self):
        return True

    def get_sensitive(self):
        return True

    def clear_hover(self, **_kwargs):
        pass

    def clear_flights(self):
        pass


class FakeMarker:
    def __init__(self, _owner, color=""):
        self.configured_color, self.set_valign, self.add_css_class = color, Mock(), Mock()

    def set_color(self, color):
        self.configured_color = color


class ActivityHelperChecks(unittest.TestCase):
    def setUp(self):
        # Local times are checked in UTC, so the expected strings do not depend on the machine.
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

    @staticmethod
    def utc(*parts):
        return int(datetime(*parts, tzinfo=timezone.utc).timestamp() * 1000)

    def test_number_formats(self):
        self.assertEqual(asb.format_count(1234), "1,234")
        self.assertEqual(asb.format_count(0), "0")
        self.assertEqual(asb.format_cost(2148.62), "$2,148.62")
        self.assertEqual(asb.format_cost(0.074), "$0.07")
        self.assertEqual(asb.format_cost(None), "Unpriced")
        for value, expected in ((0, "0"), (999, "999"), (1000, "1.0K"), (412_340, "412.3K"), (412_350, "412.4K"), (999_950, "1.0M"),
                                (845_200_000, "845.2M"), (999_950_000, "1.00B"), (1_940_000_000, "1.94B"), (1_945_000_000, "1.95B")):
            with self.subTest(value=value):
                self.assertEqual(asb.format_tokens(value), expected)
        self.assertEqual(asb.format_share(.384), "38.4%")
        self.assertEqual(asb.format_share(0), "0.0%")
        self.assertEqual(asb.format_share(1), "100.0%")

    def test_time_formats_and_day_lines(self):
        self.assertEqual(asb.format_clock(self.utc(2026, 10, 24, 16, 38, 59)), "16:38")
        self.assertEqual(asb.format_clock(self.utc(2026, 10, 24, 9, 5)), "09:05")
        self.assertEqual(asb.format_day(self.utc(2026, 10, 24, 12)), "Oct 24")
        self.assertEqual(asb.format_day(self.utc(2026, 10, 4, 12)), "Oct 4")
        self.assertEqual(asb.format_day(self.utc(2026, 1, 31)), "Jan 31")
        now = self.utc(2026, 10, 26, 0, 5)
        self.assertEqual(asb.day_line(self.utc(2026, 10, 26, 0, 0), now), "Today")
        self.assertEqual(asb.day_line(self.utc(2026, 10, 25, 23, 59), now), "Yesterday")
        self.assertEqual(asb.day_line(self.utc(2026, 10, 25, 0, 0), now), "Yesterday")
        self.assertEqual(asb.day_line(self.utc(2026, 10, 24, 23, 59), now), "Oct 24")
        # The day comes from the local calendar. The POSIX form of UTC-3 needs no tzdata files (the Ubuntu 22.04 image has none).
        os.environ["TZ"] = "<-03>3"
        time.tzset()
        self.assertEqual(asb.day_line(self.utc(2026, 10, 24, 23, 0), now), "Yesterday")

    def test_month_names_do_not_follow_the_locale(self):
        source = SOURCE.read_text()
        body = source[source.index("def format_day(ms):"):source.index("def day_line(")]
        self.assertNotIn("strftime", body)
        self.assertEqual([asb.format_day(self.utc(2026, month, 1)) for month in range(1, 13)],
                         [f"{name} 1" for name in "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split()])

    # Machado, Oliveira, and Fernandes (2009), severity 1.0, on linear sRGB.
    MACHADO = {
        "normal": ((1, 0, 0), (0, 1, 0), (0, 0, 1)),
        "protan": ((0.152286, 1.052583, -0.204868), (0.114503, 0.786281, 0.099216), (-0.003882, -0.048116, 1.051998)),
        "deutan": ((0.367322, 0.860646, -0.227968), (0.280085, 0.672501, 0.047413), (-0.011820, 0.042940, 0.968881)),
        "tritan": ((1.255528, -0.076749, -0.178779), (-0.078411, 0.930809, 0.147602), (0.004733, 0.691367, 0.303900)),
    }

    def test_machines(self):
        self.assertEqual([asb.machine_hue(index) for index in (0, 1, 2, 5, 6, 13)],
                         ["#b692c3", "#7cc48a", "#00898a", "#b4b86c", "#b692c3", "#7cc48a"])
        self.assertEqual([asb.machine_state_text({"state": state}) for state in ("local", "online", "offline")], ["Local", "Connected", "Offline"])
        at = self.utc(2026, 10, 25, 14, 30)
        self.assertEqual(asb.machine_last_report({"state": "online", "lastReportAtMs": at}), "")
        self.assertEqual(asb.machine_last_report({"state": "offline", "lastReportAtMs": 0}), "")
        self.assertEqual(asb.machine_last_report({"state": "offline", "lastReportAtMs": at}), "Last report Oct 25, 14:30")

    def test_buckets(self):
        hours = {"unit": "hour", "startsMs": [self.utc(2026, 10, 26, hour) for hour in range(9, 13)]}
        self.assertEqual([asb.bucket_label(hours, index) for index in range(4)], ["09:00", "10:00", "11:00", "Now"])
        days = {"unit": "day", "startsMs": [self.utc(2026, 10, day) for day in range(23, 27)]}
        self.assertEqual([asb.bucket_label(days, index) for index in range(4)], ["Oct 23", "Oct 24", "Oct 25", "Today"])

    def test_message_time(self):
        now = self.utc(2026, 10, 26, 16, 40)
        self.assertEqual(asb.message_time(self.utc(2026, 10, 26, 16, 28), now, "24h"), "16:28")
        self.assertEqual(asb.message_time(self.utc(2026, 10, 25, 23, 5), now, "24h"), "23:05")
        for period in ("7d", "30d"):
            self.assertEqual(asb.message_time(self.utc(2026, 10, 26, 9, 12), now, period), "09:12")
            self.assertEqual(asb.message_time(self.utc(2026, 10, 26, 9, 12) - 86_400_000, now, period), "Sun 09:12")
            self.assertEqual(asb.message_time(self.utc(2026, 10, 20, 9, 12), now, period), "Tue 09:12")
            self.assertEqual(asb.message_time(self.utc(2026, 10, 19, 9, 12), now, period), "Oct 19 09:12")


class ProfileSyncChecks(unittest.TestCase):
    REV_A, REV_B, REV_C = "a" * 64, "b" * 64, "c" * 64

    def setUp(self):
        class Row(Box):
            def __init__(self, **kwargs):
                super().__init__(**kwargs)
                self.title, self.subtitle = kwargs.get("title", ""), kwargs.get("subtitle", "")

            def set_title(self, value):
                self.title = value

            def set_subtitle(self, value):
                self.subtitle = value

            def __getattr__(self, name):
                value = Mock()
                setattr(self, name, value)
                return value

            def set_child(self, child):
                self.child = child

            def update_property(self, *_args):
                pass

            def grab_focus(self):
                self.focused = True

        class Table(Box):
            def set_sensitive(self, value):
                self.sensitive = value

            def update_state(self, *_args):
                pass

        self.Table = Table
        self.request = Mock()
        self.gtk = SimpleNamespace(Box=Mock(), Image=Mock(), ListBoxRow=Row, Align=SimpleNamespace(CENTER=0),
                                   NaturalWrapMode=SimpleNamespace(NONE=0), Justification=SimpleNamespace(RIGHT=0),
                                   AccessibleState=SimpleNamespace(BUSY=0),
                                   AccessibleProperty=SimpleNamespace(LABEL=0, DESCRIPTION=1, KEY_SHORTCUTS=3))
        self.patcher = patch.dict(SCOPE, {"Gtk": self.gtk, "Adw": SimpleNamespace(ActionRow=Row, Dialog=Mock()),
            "Pango": SimpleNamespace(EllipsizeMode=SimpleNamespace(END=0), WrapMode=SimpleNamespace(WORD=0)),
            "SourceMarker": FakeMarker,
            "label": Mock(), "request_async": self.request, "GLib": SimpleNamespace(idle_add=Mock())})
        self.patcher.start()
        self.addCleanup(self.patcher.stop)

    def control(self, value, getter, setter):
        control = Mock()
        control.value = value
        getattr(control, getter).side_effect = lambda: control.value
        getattr(control, setter).side_effect = lambda updated: setattr(control, "value", updated)
        return control

    def editor(self):
        editor = object.__new__(SourcesEditor)
        editor.owner = SimpleNamespace(closed=False, base="http://127.0.0.1:1", rgba=lambda color: color,
                                       hex_color=lambda color: color, refresh=Mock(), report_ui=Mock())
        editor.preferences, editor.base = Mock(), editor.owner.base
        editor.preferences.get_focus.return_value = None
        editor.closed = editor.loading = editor.saving = editor.choosing = editor.editing = False
        editor.refresh_queued = editor.setting_form = editor.conflict = False
        editor.loaded = editor.active = True
        editor.editing_id, editor.max_sources = "", 8
        editor.revision = editor.observed_revision = self.REV_A
        editor.edit_revision = editor.form_baseline = editor.baseline_source = None
        editor.sources = [self.source(), self.source(id="other", label="Other", enabled=False)]
        editor.transcript_widgets, editor.preset_markers, editor.table_markers = [], [], []
        editor.choose_buttons, editor.fixed_provider = [Mock(), Mock()], ""
        editor.table = self.Table()
        editor.table.editor = editor
        editor.dialog, editor.dialog_title = Mock(), Mock()
        editor.ensure_dialog = Mock()
        editor.cancellable = Mock()
        editor.bridge_apps, editor.installing = None, ""
        editor.bridge_loading, editor.bridge_generation, editor.bridge_refresh = False, 0, False
        editor.bridge_queued, editor.feedback = None, False
        editor.header_tick = editor.focus_after_close = None
        editor.request_bridge = Mock()
        for name in ("dialog_message", "install_result", "bridge_header", "bridge_group", "bridge_row", "bridge_icon",
                     "install_button", "files_group", "color_row", "provider_fixed", "provider_fixed_name", "launcher_fixed", "count"):
            setattr(editor, name, Mock())
        editor.provider = self.control(0, "get_selected", "set_selected")
        for name in ("name", "data_dir", "launcher", "projects_dir"):
            setattr(editor, name, self.control("", "get_text", "set_text"))
        editor.enabled = self.control(True, "get_active", "set_active")
        editor.show_marker = self.control(True, "get_active", "set_active")
        editor.source_color = self.control("#8296b4", "get_rgba", "set_rgba")
        editor.remote_claude, editor.remote_claude_note = self.control(0, "get_selected", "set_selected"), Mock()
        for name in ("message", "form", "source_id", "source_status",
                     "add_button", "save_button", "remove_button", "cancel_button", "reload_button"):
            setattr(editor, name, Mock())
        editor.render_sources()
        editor.open_source(editor.sources[0])
        return editor

    def source(self, **changes):
        return {"id": "main", "provider": "codex", "label": "Main", "dataDir": "/example/main",
                "launcher": "/example/app", "enabled": True, "color": "#8296b4", "showMarker": True,
                "status": "ok", "sessionCount": 2, **changes}

    def reply(self, sources, revision, error=None):
        callback = self.request.call_args.args[2]
        callback(None if error else {"sources": sources, "revision": revision, "maxSources": 8}, error)

    def edit_all_fields(self, editor):
        editor.provider.set_selected(1)
        editor.name.set_text("  draft \t")
        editor.data_dir.set_text("~/draft/../exact ")
        editor.launcher.set_text(" /draft/app ")
        editor.projects_dir.set_text(" ~/draft/transcripts ")
        editor.enabled.set_active(False)
        editor.show_marker.set_active(False)
        editor.source_color.set_rgba("#404040")
        editor.remote_claude.set_selected(2)
        return editor.form_values()

    def test_external_add_reuses_selection_and_keeps_every_raw_dirty_field(self):
        editor = self.editor()
        row = next((row for row in editor.table.children if row.asb_source["id"] == "main"), None)
        baseline = editor.baseline_source
        raw = self.edit_all_fields(editor)
        self.assertTrue(editor.is_dirty())
        editor.observe_revision(self.REV_B)
        self.assertTrue(editor.table.sensitive)
        editor.form.set_sensitive.assert_called_with(True)
        updated = [self.source(sessionCount=3), editor.sources[1], self.source(id="new", label="Added")]
        self.reply(updated, self.REV_B)
        self.assertEqual(editor.sources, updated)
        self.assertEqual(len(editor.table.children), 3)
        self.assertIs(next((row for row in editor.table.children if row.asb_source["id"] == "main"), None), row)
        self.assertEqual(editor.form_values(), raw)
        self.assertIs(editor.baseline_source, baseline)
        self.assertEqual(editor.edit_revision, self.REV_B)
        self.assertFalse(editor.conflict)
        editor.observe_revision(self.REV_B)
        self.request.assert_called_once()

    def test_remote_claude_choice_loads_clean_makes_the_form_dirty_and_is_saved(self):
        editor = self.editor()
        editor.open_source(editor.sources[0])
        claude = self.source(id="claude", provider="claude-desktop-code", label="Claude", remoteClaude="bridge")
        editor.set_form(claude)
        self.assertEqual(editor.remote_claude.get_selected(), 1)
        self.assertFalse(editor.is_dirty())
        editor.remote_claude.set_selected(2)
        self.assertTrue(editor.is_dirty())
        editor.provider.set_selected(1)
        editor.save_source()
        self.assertEqual(self.request.call_args.args[5]["source"]["remoteClaude"], "native")

    def test_clean_selected_source_syncs_and_get_can_finish_after_selection_changes(self):
        editor = self.editor()
        row = next((row for row in editor.table.children if row.asb_source["id"] == "main"), None)
        editor.reload_sources()
        changed = self.source(label="Saved elsewhere", color="#404040", showMarker=False)
        self.reply([changed, editor.sources[1]], self.REV_B)
        self.assertIs(next((row for row in editor.table.children if row.asb_source["id"] == "main"), None), row)
        self.assertEqual((editor.name.get_text(), editor.source_color.get_rgba(), editor.show_marker.get_active()),
                         ("Saved elsewhere", "#404040", False))
        self.assertFalse(editor.is_dirty())
        self.assertEqual(editor.edit_revision, self.REV_B)
        editor.reload_sources()
        other_row = editor.table.children[1]
        editor.open_source(other_row.asb_source)
        self.reply([changed, self.source(id="other", label="Other updated", enabled=False)], self.REV_C)
        self.assertEqual(editor.editing_id, "other")
        self.assertEqual((editor.editing_id, editor.name.get_text()), ("other", "Other updated"))

    def test_dirty_changed_or_deleted_source_keeps_old_baseline_and_blocks_overwrite(self):
        for deleted in (False, True):
            with self.subTest(deleted=deleted):
                editor = self.editor()
                raw, baseline = self.edit_all_fields(editor), editor.baseline_source
                editor.reload_sources()
                updated = [editor.sources[1]] if deleted else [self.source(label="External edit"), editor.sources[1]]
                self.reply(updated, self.REV_B)
                self.assertEqual(editor.form_values(), raw)
                self.assertIs(editor.baseline_source, baseline)
                self.assertEqual(editor.edit_revision, self.REV_A)
                self.assertTrue(editor.conflict)
                self.assertIn("Your edits are kept", editor.dialog_message.set_label.call_args.args[0])
                self.request.reset_mock()
                editor.save_source()
                editor.remove_source()
                self.request.assert_not_called()
                editor.cancel_form()
                self.assertFalse(editor.conflict)
                self.assertFalse(editor.is_dirty())
                self.assertIsNone(editor.edit_revision)
                self.assertFalse(editor.editing)
                editor.open_source(editor.sources[0])
                self.assertEqual(editor.name.get_text(), "Other" if deleted else "External edit")

    def test_if_match_failure_keeps_edits_and_own_success_updates_baseline(self):
        editor = self.editor()
        editor.name.set_text("My edit")
        raw = editor.form_values()
        editor.save_source()
        self.assertEqual(self.request.call_args.kwargs, {"headers": {"If-Match": '"' + self.REV_A + '"'}})
        self.reply([], self.REV_B, "App sources changed. Refresh the source list and try again.")
        self.assertEqual(editor.form_values(), raw)
        self.assertTrue(editor.is_dirty())
        self.assertEqual(editor.edit_revision, self.REV_A)
        editor.reload_sources()
        self.reply(editor.sources, self.REV_B)
        editor.save_source()
        self.assertEqual(self.request.call_args.kwargs["headers"]["If-Match"], '"' + self.REV_B + '"')
        self.reply([self.source(label="My edit"), editor.sources[1]], self.REV_C)
        self.assertFalse(editor.is_dirty())
        self.assertEqual((editor.edit_revision, editor.baseline_source, editor.editing), (None, None, False))
        editor.message.set_label.assert_called_with("Saved.")
        editor.owner.refresh.assert_called_once_with(True)

    def test_revision_changes_during_a_mutation_coalesce_and_are_not_lost(self):
        editor = self.editor()
        editor.name.set_text("My edit")
        editor.save_source()
        editor.observe_revision(self.REV_B)
        editor.observe_revision(self.REV_C)
        editor.reload_sources()
        self.request.assert_called_once()
        self.reply([self.source(label="My edit"), editor.sources[1]], self.REV_B)
        self.assertEqual(self.request.call_count, 2)
        self.assertEqual(self.request.call_args.args[4], "GET")
        self.assertTrue(editor.loading)
        self.reply([*editor.sources, self.source(id="added-later")], self.REV_C)
        self.assertEqual((editor.revision, len(editor.sources)), (self.REV_C, 3))
        self.assertFalse(editor.loading or editor.refresh_queued)
        editor.reload_sources()
        editor.observe_revision(self.REV_A)
        self.reply(editor.sources, self.REV_C)
        self.assertEqual(self.request.call_count, 4)
        self.assertTrue(editor.loading)
        self.reply(editor.sources, self.REV_A)
        self.assertFalse(editor.loading or editor.refresh_queued)

    def test_failed_revision_refresh_retries_once_on_the_next_304(self):
        editor = self.editor()
        raw = self.edit_all_fields(editor)
        editor.observe_revision(self.REV_B)
        editor.reload_sources()
        self.assertTrue(editor.refresh_queued)
        self.reply([], self.REV_B, "Cannot load app sources.")
        self.request.assert_called_once()
        self.assertIsNone(editor.observed_revision)
        self.assertFalse(editor.loading or editor.refresh_queued)
        self.assertEqual(editor.form_values(), raw)
        editor.message.set_label.assert_called_with("Cannot load app sources.")

        window = object.__new__(Window)
        window.closed = window.refresh_queued = window.refresh_force_queued = False
        window.preferences_window = SimpleNamespace(profiles_editor=editor)
        window.sources_revision = self.REV_B
        window.report_ui = Mock()
        window.apply_dashboard(None, None)
        self.assertEqual(self.request.call_count, 2)
        self.assertEqual(self.request.call_args.args[1], "/api/sources")
        self.assertEqual(self.request.call_args.args[4], "GET")
        self.assertTrue(editor.loading)
        self.reply([*editor.sources, self.source(id="added-later")], self.REV_B)
        self.assertEqual((editor.revision, len(editor.sources)), (self.REV_B, 3))
        self.assertEqual(editor.form_values(), raw)
        self.assertFalse(editor.loading or editor.refresh_queued)
        window.apply_dashboard(None, None)
        self.assertEqual(self.request.call_count, 2)
        self.assertEqual(window.report_ui.call_count, 2)

    def test_legacy_and_invalid_revision_response_keeps_form_and_omits_if_match(self):
        editor = self.editor()
        editor.name.set_text("Draft")
        for revision in (None, 1, "invalid", "A" * 64):
            editor.reload_sources()
            self.reply(editor.sources, revision)
            self.assertIsNone(editor.revision)
            self.assertEqual(editor.name.get_text(), "Draft")
            self.assertFalse(editor.conflict)
        editor.save_source()
        self.assertEqual(self.request.call_args.kwargs, {})

    def test_ui_reports_exact_fields_coalesce_and_heartbeat_on_304(self):
        window = object.__new__(Window)
        editor = self.editor()
        editor.observed_revision = self.REV_B
        preferences = SimpleNamespace(closed=False, profiles_editor=editor, get_visible=lambda: True,
                                      get_mapped=lambda: True, stack=Mock(get_visible_child_name=Mock(return_value="profiles")),
                                      pages=Mock(get_visible_child_name=Mock(return_value="section")))
        window.closed, window.base, window.preferences_window = False, editor.base, preferences
        window.ui_client_id = str(SCOPE["uuid"].uuid4())
        window.sources_revision = self.REV_B
        window.ui_report_last, window.ui_report_at, window.ui_report_sending = None, 0, False
        window.events = SimpleNamespace(connected=False, holds_ui=False, connections=0)
        window.sync_tick = Mock()
        window.refresh_queued = window.refresh_force_queued = False
        clock = Mock(return_value=0)
        with patch.dict(SCOPE, {"SOURCE_TOKEN": "ab" * 32, "time": SimpleNamespace(monotonic=clock)}):
            window.report_ui()
            payload = self.request.call_args.args[5]
            self.assertEqual(payload, {"clientId": window.ui_client_id, "sourcesRevision": self.REV_B,
                "profilesRevision": self.REV_A, "profilesVisible": True, "dirty": False})
            self.assertEqual(str(SCOPE["uuid"].UUID(payload["clientId"])), window.ui_client_id)
            callback = self.request.call_args.args[2]
            editor.name.set_text("Draft")
            window.report_ui()
            self.request.assert_called_once()
            callback({}, None)
            self.assertEqual(self.request.call_count, 2)
            self.assertTrue(self.request.call_args.args[5]["dirty"])
            self.request.call_args.args[2](None, "An old server has no UI endpoint.")
            self.assertEqual(self.request.call_count, 2)
            clock.return_value = 24
            window.report_ui()
            self.assertEqual(self.request.call_count, 2)
            clock.return_value = 25
            window.apply_dashboard(None, None)
            self.assertEqual(self.request.call_count, 3)
            self.request.call_args.args[2]({}, None)
            preferences.pages.get_visible_child_name.return_value = "list"
            window.report_ui()
            self.assertEqual(self.request.call_count, 4)
            self.assertFalse(self.request.call_args.args[5]["profilesVisible"])
            self.request.call_args.args[2]({}, None)
            preferences.pages.get_visible_child_name.return_value = "section"
            preferences.stack.get_visible_child_name.return_value = "sessions"
            editor.loaded = False
            window.report_ui()
            self.assertEqual(self.request.call_count, 5)
            self.assertEqual(self.request.call_args.args[5], {"clientId": window.ui_client_id,
                "sourcesRevision": self.REV_B, "profilesRevision": None, "profilesVisible": False, "dirty": True})
            window.closed = True
            self.request.call_args.args[2]({}, None)
            self.assertEqual(self.request.call_count, 5)
            window.closed = False
            with patch.dict(SCOPE, {"SOURCE_TOKEN": ""}):
                window.report_ui()
            self.assertEqual(self.request.call_count, 5)

    def test_ui_report_has_no_repeat_while_the_event_stream_holds_the_client(self):
        window = object.__new__(Window)
        editor = self.editor()
        window.closed, window.base, window.preferences_window = False, editor.base, None
        window.ui_client_id = str(SCOPE["uuid"].uuid4())
        window.sources_revision = self.REV_B
        window.ui_report_last, window.ui_report_at, window.ui_report_sending = None, 0, False
        window.events = SimpleNamespace(connected=True, holds_ui=True, connections=1)
        window.sync_tick = Mock()
        clock = Mock(return_value=100)
        with patch.dict(SCOPE, {"SOURCE_TOKEN": "ab" * 32, "time": SimpleNamespace(monotonic=clock)}):
            window.report_ui()
            self.assertEqual(self.request.call_count, 1)
            self.request.call_args.args[2]({}, None)
            # No repeat of the same report on the same connection.
            for seconds in (110, 200, 1000):
                clock.return_value = seconds
                window.report_ui()
            self.assertEqual(self.request.call_count, 1)
            # A change, and a new connection, each send one report.
            window.sources_revision = self.REV_A
            window.report_ui()
            self.assertEqual(self.request.call_count, 2)
            self.request.call_args.args[2]({}, None)
            window.events.connections = 2
            window.report_ui()
            self.assertEqual(self.request.call_count, 3)
            self.request.call_args.args[2]({}, None)
            window.report_ui()
            self.assertEqual(self.request.call_count, 3)
            # A failed report goes again at the next call; no stream, or an engine that does not hold the client: every 25 s.
            clock.return_value = 1010
            window.sources_revision = self.REV_B
            window.report_ui()
            self.request.call_args.args[2](None, "Cannot load or change the native UI status.")
            self.assertEqual(self.request.call_count, 4)
            window.report_ui()
            self.assertEqual(self.request.call_count, 5)
            self.request.call_args.args[2]({}, None)
            for events in (SimpleNamespace(connected=False, holds_ui=False, connections=2),
                           SimpleNamespace(connected=True, holds_ui=False, connections=3)):
                window.events = events
                if events.connected:
                    window.report_ui()
                    self.request.call_args.args[2]({}, None)
                count = self.request.call_count
                clock.return_value += 24
                window.report_ui()
                self.assertEqual(self.request.call_count, count)
                clock.return_value += 1
                window.report_ui()
                self.assertEqual(self.request.call_count, count + 1)
                self.request.call_args.args[2]({}, None)

    def test_final_ui_report_has_a_bounded_wait_and_uses_the_shared_request_path(self):
        window = object.__new__(Window)
        window.base, window.ui_client_id = "http://127.0.0.1:1", str(SCOPE["uuid"].uuid4())
        request = Mock()
        with patch.dict(SCOPE, {"request_async": request, "SOURCE_TOKEN": "fake-token"}):
            window.report_ui_closed()
            request.assert_called_once()
            base, route, callback, dispatch, method, body = request.call_args.args
            self.assertEqual((base, route, method, body), (window.base, "/api/agent/ui", "POST",
                             {"clientId": window.ui_client_id, "closed": True}))
            self.assertIsNone(callback({}, None))
            self.assertIsNone(dispatch(callback, {}, None))
            request.return_value.join.assert_called_once_with(.75)
            request.reset_mock()
            with patch.dict(SCOPE, {"SOURCE_TOKEN": ""}):
                window.report_ui_closed()
            request.assert_not_called()
            del window.ui_client_id
            window.report_ui_closed()
            request.assert_not_called()

    def test_engine_stop_sends_the_token_and_keeps_the_server_error(self):
        import io
        token = "ef" * 32
        transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"stopping": true}')))
        with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
            self.assertEqual(asb.request_json("http://127.0.0.1:1", "/api/engine/stop", "POST", {}), {"stopping": True})
        request = transport.open.call_args.args[0]
        self.assertEqual(request.get_header("X-asb-source-token"), token)
        self.assertEqual(request.get_header("Origin"), "http://127.0.0.1:1")
        self.assertEqual(request.data, b"{}")
        failure = SCOPE["HTTPError"]("http://127.0.0.1:1/api/engine/stop", 403, "Forbidden", {},
                                      io.BytesIO(b'{"error":"Use the current ASB source token to stop ASB."}'))
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=failure)), "SOURCE_TOKEN": token}):
            with self.assertRaisesRegex(RuntimeError, "^Use the current ASB source token to stop ASB\\.$"):
                asb.request_json("http://127.0.0.1:1", "/api/engine/stop", "POST", {})
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=OSError())), "SOURCE_TOKEN": token}):
            with self.assertRaisesRegex(RuntimeError, "^Cannot load or change ASB\\. Check that ASB is running, then try again\\.$"):
                asb.request_json("http://127.0.0.1:1", "/api/engine/stop", "POST", {})

    def test_remote_chat_android_constants(self):
        folder = SOURCE.parents[1] / "android/app/src/main/java/local/asb/companion/ui"
        android = "\n".join((folder / file).read_text() for file in ("ChatScreen.kt", "Composer.kt"))
        names = """CHAT_NONE CHAT_FAILED CHAT_REFRESH_FAILED CHAT_EMPTY CHAT_OLDER CHAT_TURN_CUT
            SEND_ONLY_NOTE CHAT_POLL_MS CHAT_POLL_FAST_MS CHAT_HISTORY_LIMIT MESSAGE_LIMIT
            AGY_MESSAGE_LIMIT DRAFT_LIMIT DRAFT_CUT_NOTICE MESSAGE_SENT MESSAGE_SENT_WORKING MESSAGE_SENT_AT_PROMPT
            MESSAGE_FAILED MESSAGE_REFUSED_NOT_LIVE MESSAGE_SENDING JUMP_TO_LATEST JUMP_TO_LATEST_NEW_REPLY"""
        for name in names.split():
            literal = re.search(rf"const val {name} = (.+)", android)[1].removesuffix("L")
            self.assertEqual(getattr(asb, name), ast.literal_eval(literal), name)
        self.assertEqual(asb.draft_notes(3599, 4000), ("", ""))
        self.assertEqual(asb.draft_notes(3600, 4000), ("3,600 / 4,000", ""))
        self.assertEqual(asb.draft_notes(4000, 4000), ("4,000 / 4,000 · Limit reached", ""))
        self.assertEqual(asb.draft_notes(4001, 4000), ("4,001 / 4,000", "Shorten to 4,000 characters to send."))

    def test_chat_markdown_blocks(self):
        android = (SOURCE.parents[1] / "android/app/src/main/java/local/asb/companion/ui/ChatMarkdown.kt").read_text()
        for name in ("CODE_FOLD_THRESHOLD", "CODE_FOLD_PREVIEW"):
            self.assertEqual(getattr(asb, name), int(re.search(rf"const val {name} = (\d+)", android)[1]), name)
        self.assertEqual(list(asb.MD_HEADING_PX), [int(n) for n in re.search(r"listOf\(([\d, ]+)\)\[level", android)[1].split(",")])
        text = "\n".join([
            "## Plan ##", "#Not a heading", "First line", "second line", "",
            "```py", "x < 1", "```", "~~~", "open fence",
            ])
        self.assertEqual(asb.md_blocks(text), [("heading", 2, "Plan"), ("paragraph", "#Not a heading\nFirst line\nsecond line"),
                                               ("code", "py", "x < 1"), ("code", "", "open fence")])
        text = "\n".join(["- one", "  * [x] done", "      + [ ] deep", "        - deeper", "12) twelve", "-nope", "",
                          "> quote", ">> inner", "***", "| a | b | c |", "|:--|--:|:-:|", "| 1 | 2 \\| x |", "| only |", "- list"])
        self.assertEqual(asb.md_blocks(text), [
            ("items", [(0, "-", None, "one"), (1, "*", True, "done"), (3, "+", False, "deep"), (3, "-", None, "deeper"),
                       (0, "12)", None, "twelve")]),
            ("paragraph", "-nope"),
            ("quote", [("paragraph", "quote"), ("quote", [("paragraph", "inner")])]),
            ("rule",),
            ("table", ["a", "b", "c"], ["start", "end", "center"], [["1", "2 | x", ""], ["only", "", ""]]),
            ("items", [(0, "-", None, "list")])])
        self.assertEqual(asb.md_blocks("| a | b |\n|---|\nrow"), [("paragraph", "| a | b |\n|---|\nrow")])
        nested = asb.md_blocks(">" * 20 + " deep")
        for _level in range(asb.MD_MAX_QUOTE_DEPTH + 1):
            self.assertEqual(nested[0][0], "quote")
            nested = nested[0][1]
        self.assertEqual(nested, [("paragraph", ">" * 11 + " deep")])
        self.assertEqual(asb.md_blocks(""), [])

    def test_chat_markdown_inline(self):
        def kinds(text):
            plain, spans = asb.md_inline(text)
            return plain, [(plain[start:end], sorted(names), href) for start, end, names, href in spans]
        self.assertEqual(kinds("**bold** *it* _it_ ~~gone~~ ***both*** __strong__"), (
            "bold it it gone both strong", [("bold", ["bold"], None), ("it", ["italic"], None), ("it", ["italic"], None),
                                            ("gone", ["strike"], None), ("both", ["bold", "italic"], None), ("strong", ["bold"], None)]))
        self.assertEqual(kinds("snake_case_name a__b__c `` x"), ("snake_case_name a__b__c `` x", []))
        self.assertEqual(kinds("` a ` `**no**` \\*lit\\*"), ("a **no** *lit*", [("a", ["code"], None), ("**no**", ["code"], None)]))
        self.assertEqual(kinds("**a *b* c**"), ("a b c", [("b", ["italic"], None), ("a b c", ["bold"], None)]))
        self.assertEqual(kinds("[site](https://example.test/a b) ![logo](x.png) <https://example.test> <b>&<span>"), (
            "site [logo] https://example.test <b>&<span>",
            [("site", ["link"], "https://example.test/a"), ("https://example.test", ["link"], "https://example.test")]))
        self.assertEqual(kinds("[a](javascript:x) <mailto:a@example.test>")[1],
                         [("a", ["link"], "javascript:x"), ("mailto:a@example.test", ["link"], "mailto:a@example.test")])
        for href, target in (("https://example.test", "https://example.test"), ("HTTP://example.test", "HTTP://example.test"),
                             ("javascript:x", None), ("mailto:a@example.test", None), ("file:///etc", None), ("", None), (None, None)):
            self.assertEqual(asb.md_link_target(href), target, href)
        self.assertEqual(asb.md_inline("*" * 5000)[0], "*" * 5000)
        self.assertEqual(asb.md_inline("<" * 3000 + ">")[0], "<" * 3000 + ">")
        code = "\n".join(f"line {n}" for n in range(30))
        self.assertEqual((asb.code_line_count(code), asb.code_line_count("")), (30, 0))
        self.assertEqual(asb.folded_code_text(code, False), "\n".join(f"line {n}" for n in range(10)))
        self.assertEqual(asb.folded_code_text(code, True), code)
        self.assertEqual(asb.folded_code_text("a\n" * 23 + "a", False), "a\n" * 23 + "a")
        self.assertEqual((asb.code_fold_button_text(30, False), asb.code_fold_button_text(30, True)), ("Show all 30 lines", "Show fewer lines"))

    def test_remote_chat_history_and_runs(self):
        turns = [{"role": "assistant", "text": str(i)} for i in range(301)]
        tools = [{"role": "tool", "state": "failed"}, {"role": "tool", "state": "stopped"}, {"role": "tool", "more": 3}]
        self.assertEqual(asb.chat_run_label(tools), "5 tool calls, 1 failed, 1 stopped")
        self.assertEqual(asb.chat_entries(turns[:1] + tools + turns[1:2]), [turns[0], tools, turns[1]])
        self.assertEqual(asb.chat_moved(turns[:30], turns[2:32]), turns[:2])
        self.assertEqual(asb.fit_chat_history(turns[:271], turns[271:], "cursor", False), (turns[1:271], None, True))
        self.assertFalse(asb.chat_new_reply(turns, turns[-1:] + tools + [{"role": "peer", "fromPhone": True}]))
        self.assertTrue(asb.chat_new_reply(turns, turns[-1:] + [{"role": "peer"}]))

    def test_remote_chat_body_cuts_only_the_owner_line(self):
        body = lambda text, **turn: asb.chat_body({"role": "peer", "text": text, **turn})
        self.assertEqual(body("One line", fromPhone=True), "One line")
        self.assertEqual(body("First\nSecond", fromPhone=True), "First\nSecond")
        self.assertEqual(body("[Sent from the owner's phone (Pixel) through ASB.]\nHello", fromPhone=True), "Hello")
        self.assertEqual(body("[Sent from the owner's phone (Pixel) through ASB.]\nHello"), "[Sent from the owner's phone (Pixel) through ASB.]\nHello")

    def test_remote_chat_responses(self):
        base, path = "http://127.0.0.1:1", "/api/threads/member/"
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(return_value=Reply(b'{"sent":true}')))}):
            self.assertTrue(asb.request_json(base, path + "message", "POST", {})["sent"])
        retry = asb.MESSAGE_FAILED
        for action, status, expected in [("message", 503, retry), ("message", None, retry), ("message", 409, "Member error"),
                                         ("chat", 404, asb.CHAT_NONE), ("chat", 503, "Cannot load the chat. Retrying.")]:
            failure = SCOPE["HTTPError"](base + path, status, "Error", {}, io.BytesIO(b'{"error":"Member error"}')) if status else OSError()
            with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=failure))}), self.assertRaises(RuntimeError) as caught:
                asb.request_json(base, path + action, "POST" if action == "message" else "GET")
            self.assertEqual(str(caught.exception), expected)

    def test_session_routes_show_the_reason_of_the_engine(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        replies = {
            "/api/threads/a/open": (500, b'{"error":"Failed to open thread","detail":"The app launcher must be an existing executable app file."}'),
            "/api/threads/b/open": (404, b'{"error":"Thread not found"}'),
            "/api/threads/c/discard": (400, b'{"error":"Mark read when done does not work on a session on another machine."}'),
            "/api/threads/d/open": (500, b""),
            "/api/threads/e/open": (500, b'{"error":"Failed to open thread","detail":7}'),
            "/api/threads/f/discard": (400, b'{"detail":"x"}'),
            "/api/threads/g/open": (500, b'{"detail":""}'),
            "/api/threads/h/discard": (500, b'{"error":"Not this text."}'),
        }

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                self.rfile.read(int(self.headers.get("Content-Length") or 0))
                code, body = replies[self.path]
                self.send_response(code)
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 1)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f"http://127.0.0.1:{server.server_port}"
        for route, text in (
                ("/api/threads/a/open", "Cannot open this session: The app launcher must be an existing executable app file."),
                ("/api/threads/b/open", "Cannot open this session. Refresh the session list, then try again."),
                ("/api/threads/c/discard", "Mark read when done does not work on a session on another machine."),
                ("/api/threads/d/open", "Cannot open this session. Check the app link handler, then try again."),
                ("/api/threads/e/open", "Cannot open this session. Check the app link handler, then try again."),
                ("/api/threads/f/discard", "Cannot change this session. Refresh the session list, then try again."),
                ("/api/threads/g/open", "Cannot open this session. Check the app link handler, then try again."),
                ("/api/threads/h/discard", "Cannot change this session. Refresh the session list, then try again.")):
            with self.subTest(route=route):
                with self.assertRaises(RuntimeError) as caught:
                    asb.request_json(base, route, "POST")
                self.assertEqual(str(caught.exception), text)

    def test_requests_ask_for_gzip_and_read_a_gzip_reply(self):
        import gzip as gzip_module
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        body = json.dumps({"threads": [{"id": "made-up", "title": "Made-up session"}]}).encode()
        asked = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                asked.append(self.headers.get("Accept-Encoding"))
                zipped = self.path.startswith("/api/dashboard")
                data = gzip_module.compress(body) if zipped else body
                if self.path.endswith("?broken=1"):
                    data = data[:-12]
                self.send_response(200)
                if zipped:
                    self.send_header("Content-Encoding", "gzip")
                self.send_header("ETag", '"made-up"')
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 1)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f"http://127.0.0.1:{server.server_port}"
        etag = [None]
        self.assertEqual(asb.request_json(base, "/api/dashboard", etag=etag), json.loads(body))
        self.assertEqual(etag, ['"made-up"'])
        self.assertEqual(asb.request_json(base, "/api/sources"), json.loads(body))
        with self.assertRaisesRegex(RuntimeError, "^Cannot load sessions\\."):
            asb.request_json(base, "/api/dashboard?broken=1")
        self.assertEqual(asked, ["gzip", "gzip", "gzip"])

    def test_answer_route_gives_the_code_and_engine_text(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        replies = [(200, {"answered": True}), (409, {"error": "Replaced by a newer request."}), (404, {"error": "Route is not available."}),
                   (200, {"answered": False})]
        bodies = []

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_POST(self):
                bodies.append(json.loads(self.rfile.read(int(self.headers["Content-Length"]))))
                status, reply = replies.pop(0)
                data = json.dumps(reply).encode()
                self.send_response(status)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 1)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        base = f"http://127.0.0.1:{server.server_port}"
        body = {"requestId": "a" * 32, "decision": "allow"}
        self.assertEqual(asb.request_json(base, "/api/threads/m%3Ax/answer", "POST", body), {"answered": True})
        self.assertEqual(bodies, [body])
        for expected in ("409:Replaced by a newer request.", "404:Route is not available.", "0:"):
            with self.assertRaises(RuntimeError) as caught:
                asb.request_json(base, "/api/threads/m%3Ax/answer", "POST", body)
            self.assertEqual(str(caught.exception), expected)
        self.assertEqual(asb.answer_outcome("0:"), ("error", asb.ANSWER_NOT_TAKEN))

    def test_question_answers_follow_the_android_rules(self):
        items = [{"question": "Q1", "multiSelect": True, "options": [{"label": "A"}, {"label": "B"}]},
                 {"question": "Q2", "options": [{"label": "C"}]},
                 {"question": "Q3", "allowOther": False, "options": [{"label": "D"}]}]
        question = {"requestId": "a" * 32, "questions": items}
        answer = asb.question_answers
        self.assertEqual(answer(question, [["A", "B"], ["C"], ["D"]], ["", "", ""]),
                         [{"selected": ["A", "B"]}, {"selected": ["C"]}, {"selected": ["D"]}])
        # Multi select: Other alone answers; single select: one of a choice or the text; no Other where it is off.
        self.assertEqual(answer(question, [[], [], ["D"]], ["x\x07y", "own", "ignored"]),
                         [{"selected": [], "other": "xy"}, {"selected": [], "other": "own"}, {"selected": ["D"]}])
        self.assertIsNone(answer(question, [["A"], ["C"], ["D"]], ["", "also", ""]))
        self.assertIsNone(answer(question, [["A"], [], ["D"]], ["", "   ", ""]))
        self.assertIsNone(answer(question, [["A"], ["C"], []], ["", "", "text"]))
        self.assertEqual(asb.approval_labels({"kind": "tool", "allowLabel": "Always allow matching actions"}),
                         ("Deny", "Always allow matching actions"))
        color = asb.selected_option_color("#000000", "#ffffff")
        self.assertGreaterEqual(asb.contrast(color, "#000000"), 1.7)
        self.assertLess(asb.contrast(color, "#000000"), 1.8)

    def test_quit_engine_posts_the_stop_and_closes_only_on_success(self):
        window = object.__new__(Window)
        window.base, window.closed = "http://127.0.0.1:1", False
        window.quit_engine_button, window.quit_engine_error, window.close = Mock(), Mock(), Mock()
        requests = []
        with patch.dict(SCOPE, {"request_async": lambda *args: requests.append(args)}):
            window.quit_engine()
            base, route, finished, _dispatch, method, body = requests.pop()
            self.assertEqual((base, route, method, body), ("http://127.0.0.1:1", "/api/engine/stop", "POST", {}))
            window.quit_engine_button.set_sensitive.assert_called_once_with(False)
            window.quit_engine_error.set_label.assert_called_once_with("")
            self.assertFalse(finished(None, "Cannot load or change ASB."))
            window.close.assert_not_called()
            window.quit_engine_button.set_sensitive.assert_called_with(True)
            window.quit_engine_error.set_label.assert_called_with("Cannot load or change ASB.")
            window.quit_engine()
            self.assertFalse(requests.pop()[2]({"stopping": True}, None))
            window.close.assert_called_once_with()
            self.assertEqual(window.quit_engine_button.set_sensitive.call_args_list[-1].args, (False,))
            window.quit_engine()
            window.closed = True
            self.assertFalse(requests.pop()[2](None, "late"))
            window.close.assert_called_once_with()
            self.assertEqual(window.quit_engine_error.set_label.call_args_list[-1].args, ("",))

    def test_agent_token_routing_and_optional_conditional_headers(self):
        import io
        token = "ab" * 32
        for route, method in (("/api/agent/status", "GET"), ("/api/agent/ui", "POST"),
                              ("/api/agent/status?fresh=1", "GET"), ("/api/agentx/status", "GET")):
            transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{}')))
            with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
                asb.request_json("http://127.0.0.1:1", route, method, {})
            request = transport.open.call_args.args[0]
            self.assertEqual(request.get_header("X-asb-source-token"), token if "/agent/" in route else None)
            self.assertEqual(request.get_header("Origin"), "http://127.0.0.1:1" if method == "POST" else None)
        transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"changed": true}')))
        with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
            received = []
            REQUEST_ASYNC("http://127.0.0.1:1", "/api/sources", None, lambda *args: received.append(args),
                          "POST", {}, headers={"If-Match": '"' + self.REV_A + '"'}).join(1)
        self.assertEqual(received, [(None, {"changed": True}, None)])
        self.assertEqual(transport.open.call_args.args[0].get_header("If-match"), '"' + self.REV_A + '"')
        self.assertEqual(transport.open.call_args.args[0].get_header("X-asb-source-token"), token)


class UsageLogicChecks(unittest.TestCase):
    """The Usage window numbers over the preview's sample data (test/fixtures/activity/usage-sample.json, UTC buckets)."""
    REPLIES = json.loads((Path(__file__).parent / "fixtures" / "activity" / "usage-sample.json").read_text())
    ALL = {"desk", "laptop", "studio"}
    utc = staticmethod(ActivityHelperChecks.utc)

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

    def view(self, period="30d", on=None, metric="cost", reply=None):
        return asb.usage_view(reply or self.REPLIES[period], self.ALL if on is None else on, metric)

    def assert_consistent(self, view, metric):
        total = view["total"]
        self.assertAlmostEqual(total, view["cost"] if metric == "cost" else view["tokens"], delta=.01)
        self.assertAlmostEqual(sum(machine["value"] for machine in view["machines"]), total, delta=.01)
        self.assertAlmostEqual(sum(app["value"] for app in view["apps"]), total, delta=.01)
        self.assertAlmostEqual(sum(model["value"] for model in view["models"] if model["value"] is not None), total, delta=.01)
        self.assertEqual(sum(maker["tokens"] for maker in view["makers"]), sum(app["tokens"] for app in view["apps"]))
        self.assertAlmostEqual(sum(maker["cost"] for maker in view["makers"]), sum(app["cost"] for app in view["apps"]), delta=1e-9)
        self.assertAlmostEqual(sum(maker["value"] or 0 for maker in view["makers"]), total, delta=1e-9)
        self.assertEqual(sum(view["parts"].values()), view["tokens"])
        self.assertAlmostEqual(sum(sum(bar["app"].values()) for bar in view["bars"]), total, delta=.01)
        self.assertAlmostEqual(sum(sum(bar["machine"].values()) for bar in view["bars"]), total, delta=.01)
        for machine in view["machines"]:
            self.assertAlmostEqual(sum(app["value"] for app in machine["apps"].values()), machine["value"], delta=.01)
        if metric == "cost":
            self.assertAlmostEqual(sum(view["cost_parts"].values()), total, delta=.01)

    def test_every_period_and_metric_is_consistent(self):
        for period in ("24h", "7d", "30d", "90d", "all"):
            for metric in ("cost", "tokens"):
                with self.subTest(period=period, metric=metric):
                    view = self.view(period, metric=metric)
                    self.assertEqual(len(view["bars"]), {"24h": 24, "7d": 7, "30d": 30, "90d": 90, "all": 4}[period])
                    self.assert_consistent(view, metric)
                    records = self.REPLIES[period]["records"]
                    self.assertEqual(view["tokens"], sum(sum(record["tokens"].values()) for record in records))

    def test_month_bucket_labels_and_tooltip_titles_are_english(self):
        starts = [int(datetime(year, month, 1, tzinfo=timezone.utc).timestamp() * 1000)
                  for year, month in ((2026, 11), (2026, 12), (2027, 1), (2027, 2))]
        buckets = {"unit": "month", "startsMs": starts}
        self.assertEqual([asb.bucket_label(buckets, index) for index in range(4)],
                         ["Nov 2026", "Dec", "Jan 2027", "This month"])
        chart = SimpleNamespace(buckets=buckets)
        self.assertEqual([asb.UsageChart.full_label(chart, index) for index in range(4)],
                         ["November 2026", "December 2026", "January 2027", "February 2027"])
        self.assertEqual(asb.bucket_label({"unit": "month", "startsMs": starts[:1]}, 0), "This month")
        fixture = self.REPLIES["all"]["buckets"]
        self.assertEqual([asb.bucket_label(fixture, index) for index in range(4)], ["Jul 2026", "Aug", "Sep", "This month"])
        self.assertEqual(asb.UsageChart.full_label(SimpleNamespace(buckets=fixture), 3), "October 2026")

    def test_week_labels_titles_and_a_partial_first_bucket(self):
        utc = lambda *date: int(datetime(*date, tzinfo=timezone.utc).timestamp() * 1000)
        weeks = {"unit": "week", "startsMs": [utc(2026, 7, 13), utc(2026, 7, 20), utc(2026, 7, 27)], "firstMs": utc(2026, 7, 13, 9)}
        self.assertEqual([asb.bucket_label(weeks, index) for index in range(3)], ["Jul 13", "Jul 20", "This week"])
        chart = SimpleNamespace(buckets=weeks)
        self.assertEqual([asb.UsageChart.full_label(chart, index) for index in range(3)], ["Week of Jul 13", "Week of Jul 20", "Week of Jul 27"])
        self.assertFalse(asb.usage_partial_first(weeks))
        measure = lambda text: 7 * len(text)
        self.assertEqual([text for _index, text, _left in asb.usage_axis_labels(weeks, [0, 300, 600], 600, 1, measure)], ["Jul 13", "Jul 20", "Jul 27"])
        # The first record is on Thursday Jul 16: the first week is partial.
        weeks["firstMs"] = utc(2026, 7, 16, 9)
        self.assertTrue(asb.usage_partial_first(weeks))
        self.assertEqual(asb.UsageChart.full_label(chart, 0), "From Jul 16")
        self.assertEqual([text for _index, text, _left in asb.usage_axis_labels(weeks, [0, 300, 600], 600, 1, measure)],
                         ["From Jul 16", "Jul 20", "Jul 27"])
        # With a step of 4 the first point is not a step point, and its `From` label still shows.
        many = dict(weeks, startsMs=[utc(2026, 7, 13) + index * 7 * 86_400_000 for index in range(10)])
        self.assertEqual([text for _index, text, _left in asb.usage_axis_labels(many, [index * 100 for index in range(10)], 900, 4, measure)],
                         ["From Jul 16", "Aug 17", "Sep 14"])
        months = {"unit": "month", "startsMs": [utc(2024, 7, 1), utc(2024, 8, 1)], "firstMs": utc(2024, 7, 16, 9)}
        self.assertTrue(asb.usage_partial_first(months))
        self.assertEqual(asb.UsageChart.full_label(SimpleNamespace(buckets=months), 0), "From Jul 16, 2024")
        self.assertEqual([text for _index, text, _left in asb.usage_axis_labels(months, [0, 600], 600, 1, measure)], ["From Jul 16, 2024", "Aug"])
        # A day unit, no first time, and a first record on the first day are never partial.
        for buckets in ({"unit": "day", "startsMs": [utc(2026, 7, 13)], "firstMs": utc(2026, 7, 13, 23)},
                        {"unit": "month", "startsMs": [utc(2024, 7, 1)], "firstMs": None},
                        {"unit": "month", "startsMs": [utc(2024, 7, 1)], "firstMs": utc(2024, 7, 1, 20)},
                        {"unit": "month", "startsMs": [utc(2024, 7, 1)]}):
            self.assertFalse(asb.usage_partial_first(buckets))

    @staticmethod
    def axis(unit, starts, chart_width):
        """The axis labels as UsageChart.do_snapshot places them, with a fake font of 7 px per character: the points run from
        the left inset (48 px) to the right edge."""
        count = len(starts)
        centers = [48 + index * (chart_width - 48) / (count - 1) for index in range(count)] if count > 1 else [(48 + chart_width) / 2]
        buckets = {"unit": unit, "startsMs": starts}
        step = asb.UsageChart.label_step(SimpleNamespace(buckets=buckets, bars=[{}] * count))
        return asb.usage_axis_labels(buckets, centers, chart_width, step, lambda text: 7 * len(text))

    @staticmethod
    def months(year, month, count):
        return [int(datetime(year + (month - 1 + index) // 12, (month - 1 + index) % 12 + 1, 1, tzinfo=timezone.utc).timestamp() * 1000)
                for index in range(count)]

    def test_the_current_bucket_names_its_running_part(self):
        hour = self.utc(2026, 10, 26, 16)
        cases = (("hour", hour, hour + 28 * 60_000 + 59_000, "minute 29 of 60"),
                 ("hour", hour, hour, "minute 1 of 60"),
                 ("day", self.utc(2026, 10, 26), self.utc(2026, 10, 26, 16, 40), "hour 17 of 24"),
                 ("week", self.utc(2026, 10, 26), self.utc(2026, 10, 26, 16, 40), "day 1 of 7"),
                 ("week", self.utc(2026, 10, 26), self.utc(2026, 11, 1, 23, 59), "day 7 of 7"),
                 ("month", self.utc(2026, 10, 1), self.utc(2026, 10, 26, 16, 40), "day 26 of 31"),
                 ("month", self.utc(2026, 2, 1), self.utc(2026, 2, 3), "day 3 of 28"))
        for unit, start, now, expected in cases:
            with self.subTest(unit=unit, expected=expected):
                self.assertEqual(asb.usage_bucket_progress({"unit": unit, "startsMs": [start - 1, start]}, now), expected)
        self.assertEqual(asb.usage_bucket_progress({"unit": "week", "startsMs": []}, hour), "")
        self.assertEqual(asb.usage_bucket_progress({"unit": "week", "startsMs": [hour]}, None), "")
        # Daylight saving days: 23 hours in spring and 25 in autumn (local time).
        os.environ["TZ"] = "CET-1CEST,M3.5.0,M10.5.0/3"  # Europe/Berlin as a POSIX rule: some CI images have no zone files
        time.tzset()
        spring, autumn = datetime(2026, 3, 29).timestamp() * 1000, datetime(2026, 10, 25).timestamp() * 1000
        self.assertEqual(asb.usage_bucket_progress({"unit": "day", "startsMs": [spring]}, spring + 5 * 3_600_000), "hour 6 of 23")
        self.assertEqual(asb.usage_bucket_progress({"unit": "day", "startsMs": [autumn]}, autumn + 24 * 3_600_000 + 1), "hour 25 of 25")

    def test_the_totals_cost_basis(self):
        priced = {"unpriced_tokens": 0, "unpriced_models": []}
        self.assertEqual(asb.usage_cost_basis(priced), "if paid at API prices")
        self.assertEqual(asb.usage_cost_basis({"unpriced_tokens": 5, "unpriced_models": ["model-a"]}),
                         "if paid at API prices · without 1 unpriced model")
        self.assertEqual(asb.usage_cost_basis({"unpriced_tokens": 5, "unpriced_models": ["model-a", "model-b"]}),
                         "if paid at API prices · without 2 unpriced models")
        # In either metric: the cost of the Totals has the same basis.
        self.assertEqual(asb.usage_cost_basis(self.view(metric="tokens")), asb.usage_cost_basis(self.view()))

    def test_all_fixture_keeps_the_90_day_totals_in_utc_months(self):
        reply, days = self.REPLIES["all"], self.REPLIES["90d"]
        self.assertEqual(reply["period"], "all")
        self.assertEqual(reply["buckets"]["unit"], "month")
        for key in ("machines", "prices", "scan"):
            self.assertEqual(reply.get(key), days.get(key))
        self.assertEqual([datetime.fromtimestamp(at / 1000, timezone.utc).strftime("%Y-%m-%d") for at in reply["buckets"]["startsMs"]],
                         ["2026-07-01", "2026-08-01", "2026-09-01", "2026-10-01"])
        expected = {}
        for record in days["records"]:
            month = datetime.fromtimestamp(days["buckets"]["startsMs"][record["bucket"]] / 1000, timezone.utc).month
            key = tuple(record[field] for field in ("machineId", "app", "model", "maker")) + (month,)
            row = expected.setdefault(key, {"tokens": dict.fromkeys(asb.USAGE_PARTS, 0),
                                            "cost": None if record["cost"] is None else dict.fromkeys(record["cost"], 0)})
            for part, value in record["tokens"].items():
                row["tokens"][part] += value
            if row["cost"] is not None:
                for part, value in record["cost"].items():
                    row["cost"][part] += value
        self.assertEqual(len(reply["records"]), len(expected))
        for record in reply["records"]:
            month = datetime.fromtimestamp(reply["buckets"]["startsMs"][record["bucket"]] / 1000, timezone.utc).month
            key = tuple(record[field] for field in ("machineId", "app", "model", "maker")) + (month,)
            self.assertEqual(record["tokens"], expected[key]["tokens"])
            self.assertEqual(record["cost"], expected[key]["cost"])

    def test_makers_have_priced_cost_or_tokens_and_shares(self):
        makers = self.view()["makers"]
        self.assertEqual([row["id"] for row in makers], ["Anthropic", "OpenAI", "Xiaomi MiMo"])
        self.assertEqual((makers[-1]["value"], makers[-1]["share"], makers[-1]["priced"]), (None, None, False))
        self.assertGreater(makers[-1]["tokens"], 0)
        tokens = self.view(metric="tokens")["makers"]
        mimo = next(row for row in tokens if row["id"] == "Xiaomi MiMo")
        self.assertEqual(mimo["value"], mimo["tokens"])
        self.assertGreater(mimo["share"], 0)
        self.assertAlmostEqual(sum(row["share"] for row in tokens), 1, delta=1e-9)

    def test_maker_order_missing_values_and_machine_filter(self):
        reply = copy.deepcopy(self.REPLIES["30d"])
        template = reply["records"][0]
        reply["records"] = [dict(copy.deepcopy(template), maker=maker, cost=copy.deepcopy(template["cost"]) if maker == "Google" else None,
                                  tokens={part: count if part == "output" else 0 for part in asb.USAGE_PARTS})
                            for maker, count in (("Other", 100), ("Google", 10), ("xAI", 20))]
        self.assertEqual([row["id"] for row in self.view(reply=reply)["makers"]], ["Google", "xAI", "Other"])
        for missing in (None, "", 123):
            with self.subTest(maker=missing):
                reply["records"][0]["maker"] = missing
                if missing is None:
                    del reply["records"][0]["maker"]
                other = self.view(reply=reply)["makers"][-1]
                self.assertEqual((other["id"], other["tokens"]), ("Other", 100))
        reply["records"].append(dict(copy.deepcopy(template), maker="Off", machineId="studio"))
        self.assertNotIn("Off", [row["id"] for row in self.view(reply=reply, on={"desk", "laptop"})["makers"]])
        # Equal cost: the label order wins over the tokens.
        reply["records"] = [dict(copy.deepcopy(template), maker=maker, tokens={part: count if part == "output" else 0 for part in asb.USAGE_PARTS})
                            for maker, count in (("Zhipu", 500), ("Alibaba", 10))]
        self.assertEqual([row["id"] for row in self.view(reply=reply)["makers"]], ["Alibaba", "Zhipu"])

    def test_a_machine_that_is_off_leaves_every_number(self):
        reply = self.REPLIES["30d"]
        for metric in ("cost", "tokens"):
            with self.subTest(metric=metric):
                view = self.view(on={"desk", "laptop"}, metric=metric)
                self.assert_consistent(view, metric)
                kept = [record for record in reply["records"] if record["machineId"] != "studio"]
                self.assertEqual(view["tokens"], sum(sum(record["tokens"].values()) for record in kept))
                self.assertAlmostEqual(view["cost"], sum(record["cost"]["total"] for record in kept if record["cost"]), delta=.01)
                self.assertEqual([machine["id"] for machine in view["machines"]], ["desk", "laptop"])
                self.assertFalse(any("studio" in bar["machine"] for bar in view["bars"]))
                self.assertFalse(any("studio" in model["machines"] for model in view["models"]))
                self.assertFalse(any(arc["id"].startswith("studio") for arc in asb.usage_round_arcs(view, reply["machines"], metric)))
                self.assertLess(view["total"], self.view(metric=metric)["total"])
        self.assertEqual(asb.format_cost(self.view(on={"desk", "laptop"})["cost"]), "$2,096.01")

    def test_the_last_machine_stays_on(self):
        self.assertEqual(asb.usage_toggle({"desk", "laptop"}, "desk"), {"laptop"})
        self.assertEqual(asb.usage_toggle({"laptop"}, "laptop"), {"laptop"})
        self.assertEqual(asb.usage_toggle({"laptop"}, "desk"), {"desk", "laptop"})
        self.assertEqual(asb.usage_toggle(set(), "desk"), {"desk"})

    def test_the_opus_cost_follows_the_rate_formula(self):
        records = [record for record in self.REPLIES["30d"]["records"] if record["model"] == "claude-opus-5-5"]
        tokens = {part: sum(record["tokens"][part] for record in records) for part in asb.USAGE_PARTS}
        expected = (tokens["uncached"] * 5 + tokens["cacheRead"] * .5 + tokens["cacheWrite"] * 6.25 + tokens["output"] * 25) / 1e6
        row = next(model for model in self.view()["models"] if model["model"] == "claude-opus-5-5")
        self.assertAlmostEqual(row["cost"], expected, delta=.01)
        self.assertEqual(asb.format_cost(row["cost"]), "$923.90")

    def test_the_unpriced_note(self):
        self.assertEqual(asb.usage_unpriced_note(self.view()), "1 unpriced model: 144.2M tokens not in the cost.")
        self.assertEqual(asb.usage_unpriced_note(self.view(metric="tokens")), "")
        self.assertEqual(asb.usage_unpriced_note(self.view(on={"laptop"})), "")
        reply = copy.deepcopy(self.REPLIES["30d"])
        for record in reply["records"]:
            if record["model"] == "gpt-6.1-mini":
                record["cost"] = None
        view = self.view(reply=reply)
        # The names keep the order of their first record.
        order = list(dict.fromkeys(record["model"] for record in reply["records"] if record["cost"] is None))
        self.assertEqual(sorted(order), ["gpt-6.1-mini", "mimo-v2.6-pro"])
        self.assertEqual(view["unpriced_models"], order)
        self.assertEqual(asb.usage_unpriced_note(view), "2 unpriced models: 349.3M tokens not in the cost.")
        self.assert_consistent(view, "cost")

    def sessions(self, period="all", on=None, metric="cost", reply=None):
        reply = reply or self.REPLIES[period]
        return asb.usage_sessions(reply, self.view(period, on, metric, reply), metric)

    def test_sessions_rank_the_top_8_and_the_rows_add_up_to_the_total(self):
        for period in ("7d", "30d", "90d", "all"):
            for metric in ("cost", "tokens"):
                with self.subTest(period=period, metric=metric):
                    view, section = self.view(period, metric=metric), self.sessions(period, metric=metric)
                    rows, other = section["rows"], section["other"]
                    self.assertEqual(len(rows), 8)
                    values = [row["value"] for row in rows]
                    self.assertEqual(values, sorted(values, reverse=True))
                    # 18 sessions on three machines: 10 more, and Desk has usage with no session.
                    self.assertEqual(other["label"], "Other sessions (10)")
                    self.assertEqual(other["tip"], "10 more sessions, and usage that ASB cannot tie to a session")
                    self.assertAlmostEqual(sum(values) + other["value"], view["total"], delta=1e-6)
                    self.assertAlmostEqual(sum(row["share"] for row in rows) + other["share"], 1, delta=1e-9)
                    self.assertAlmostEqual(sum(row["cost"] for row in rows) + other["cost"], view["cost"], delta=1e-6)
                    self.assertEqual(sum(row["tokens"] for row in rows) + other["tokens"], view["tokens"])
        cost, tokens = self.sessions(metric="cost"), self.sessions(metric="tokens")
        self.assertEqual([row["title"] for row in cost["rows"]],
                         ["docs", "ui-polish", "changelog", "parser-review", "release-plan", "icons", "migrations", "ci-fix"])
        self.assertNotEqual([row["title"] for row in tokens["rows"]], [row["title"] for row in cost["rows"]])
        self.assertEqual({row["app"] for row in cost["rows"]} | {row["machine"]["id"] for row in cost["rows"]}, {"codex", "claude", "desk", "laptop"})

    def test_sessions_follow_the_machine_filter(self):
        # Laptop only: its 6 sessions hold all its usage, so there is no Other row.
        section = self.sessions(on={"laptop"})
        self.assertEqual([row["machine"]["id"] for row in section["rows"]], ["laptop"] * 6)
        self.assertIsNone(section["other"])
        self.assertAlmostEqual(sum(row["value"] for row in section["rows"]), self.view("all", {"laptop"})["total"], delta=1e-6)
        # Desk only: 8 sessions, 0 more, and its usage with no session.
        desk = self.sessions(on={"desk"}, metric="tokens")
        self.assertEqual((len(desk["rows"]), desk["other"]["label"], desk["other"]["tip"]),
                         (8, "Usage with no session", "Usage that ASB cannot tie to a session"))
        self.assertEqual(sum(row["value"] for row in desk["rows"]) + desk["other"]["value"], self.view("all", {"desk"}, "tokens")["total"])
        # Each row carries unpriced: only the OpenCode session of Desk (its model has no price) has it.
        self.assertEqual([(row["title"], row["cost"]) for row in desk["rows"] if row["unpriced"]], [("bridge-tests", 0)])
        self.assertTrue(all(row["cost"] > 0 for row in desk["rows"] if not row["unpriced"]))
        # Studio and Laptop: 10 sessions, 8 shown, 2 more, all usage tied.
        both = self.sessions(on={"studio", "laptop"})
        self.assertEqual((both["other"]["label"], both["other"]["tip"]), ("Other sessions (2)", "2 more sessions"))

    def test_sessions_hide_with_no_session_and_ties_go_to_the_title_then_the_id(self):
        # In 24 hours, Studio has no usage and no session.
        self.assertIsNone(self.sessions("24h", on={"studio"}))
        reply = copy.deepcopy(self.REPLIES["30d"])
        del reply["sessions"]
        self.assertIsNone(self.sessions("30d", reply=reply))
        reply["sessions"] = {"rows": [], "counts": {}, "none": {}}
        self.assertIsNone(self.sessions("30d", reply=reply))
        tokens = {"uncached": 1, "cacheRead": 0, "cacheWrite": 0, "output": 0}
        reply["sessions"] = {"rows": [{"machineId": "desk", "id": id_, "app": "pi", "title": title, "tokens": tokens, "cost": 1}
                                      for id_, title in (("b", "x"), ("a", "x"), ("c", "w"))], "counts": {"desk": 3}, "none": {}}
        section = self.sessions("30d", reply=reply)
        self.assertEqual([row["id"] for row in section["rows"]], ["c", "a", "b"])
        self.assertIsNone(section["other"])

class UsageBackupChecks(unittest.TestCase):
    def status(self, **changes):
        return {"enabled": True, "time": "03:00", "keep": 5, "folder": "", "path": "/example/home/.config/asb/usage/backups",
                "defaultPath": "/example/home/.config/asb/usage/backups", "nextAtMs": 1793260800000, "running": False,
                "files": [{"name": "asb-usage-atlas-5eed0c0d-2026-10-27.json", "date": "2026-10-27", "bytes": 1234567,
                           "modifiedAtMs": 1793174400000}], "lastError": None, **changes}

    @staticmethod
    def local_ms(*parts):
        return int(datetime(*parts).timestamp() * 1000)

    def test_backup_refresh_runs_after_midnight_and_after_the_next_backup(self):
        evening, next_at = self.local_ms(2026, 10, 27, 23, 50), self.local_ms(2026, 10, 28, 3, 0)
        self.assertEqual(asb.backup_refresh_delay(next_at, evening), self.local_ms(2026, 10, 28, 0, 0) + 1000 - evening)
        after_midnight = self.local_ms(2026, 10, 28, 0, 0) + 1000
        self.assertEqual(asb.backup_refresh_delay(next_at, after_midnight), next_at + 5000 - after_midnight)
        # A due backup still reads the status 5 s after its time, at least 1 s from now.
        self.assertEqual(asb.backup_refresh_delay(next_at, next_at - 1000), 6000)
        self.assertEqual(asb.backup_refresh_delay(next_at, next_at + 4500), 1000)
        # A late backup (no file today after its time) is read again every 60 s, and at midnight at the latest.
        self.assertEqual(asb.backup_refresh_delay(next_at, next_at + 5000), 60_000)
        noon = self.local_ms(2026, 10, 28, 12, 0)
        self.assertEqual(asb.backup_refresh_delay(next_at, noon), 60_000)
        late_evening = self.local_ms(2026, 10, 28, 23, 59, 30)
        self.assertEqual(asb.backup_refresh_delay(next_at, late_evening), self.local_ms(2026, 10, 29, 0, 0) + 1000 - late_evening)

    def test_usage_routes_send_the_token_need_no_changed_and_use_their_timeouts_and_texts(self):
        token = "9a" * 32
        for route, method, timeout in (("/api/usage/backup", "GET", 15), ("/api/usage/backup/settings", "POST", 15),
                                       ("/api/usage/backup/now", "POST", 120), ("/api/usage/export", "GET", 120),
                                       ("/api/usage/import", "POST", 120), ("/api/usage/export", "POST", 15),
                                       ("/api/usage/backup/now", "GET", 15)):
            with self.subTest(route=route, method=method):
                transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"enabled": false}')))
                with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
                    self.assertEqual(asb.request_json("http://127.0.0.1:1", route, method, {}), {"enabled": False})
                request = transport.open.call_args.args[0]
                self.assertEqual(request.get_header("X-asb-source-token"), token)
                self.assertEqual(request.get_header("Origin"), "http://127.0.0.1:1" if method == "POST" else None)
                self.assertEqual(transport.open.call_args.kwargs["timeout"], timeout)
        transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{}')))
        with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
            asb.request_json("http://127.0.0.1:1", "/api/usagex")
        self.assertIsNone(transport.open.call_args.args[0].get_header("X-asb-source-token"))
        def fail(code, payload):
            failure = SCOPE["HTTPError"]("http://127.0.0.1:1/api/usage/backup/settings", code, "Error", {}, io.BytesIO(payload))
            with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=failure)), "SOURCE_TOKEN": token}):
                with self.assertRaises(RuntimeError) as caught:
                    asb.request_json("http://127.0.0.1:1", "/api/usage/backup/settings", "POST", {})
            return str(caught.exception)
        self.assertEqual(fail(400, b'{"error":"This folder does not exist."}'), "This folder does not exist.")
        self.assertEqual(fail(404, b'{"error":"Not found."}'), "This ASB engine has no usage backups. Update ASB, then try again.")
        self.assertEqual(fail(500, b'not json'), "Cannot load or change usage backups. Check that ASB is running, then try again.")
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=OSError())), "SOURCE_TOKEN": token}):
            with self.assertRaisesRegex(RuntimeError, "^Cannot load or change usage backups\\. Check that ASB is running, then try again\\.$"):
                asb.request_json("http://127.0.0.1:1", "/api/usage/backup")

    def test_short_home_path_shortens_linux_and_windows_homes(self):
        self.assertEqual(asb.short_home_path("/home/u", "/home/u"), "~")
        self.assertEqual(asb.short_home_path("/home/u/.config/asb", "/home/u"), "~/.config/asb")
        self.assertEqual(asb.short_home_path("/home/user2/x", "/home/u"), "/home/user2/x")
        self.assertEqual(asb.short_home_path("/srv/backups", "/home/u"), "/srv/backups")
        self.assertEqual(asb.short_home_path("C:\\Users\\u\\Backups", "C:\\Users\\u"), "~\\Backups")
        self.assertEqual(asb.short_home_path("/home/u\\x", "/home/u"), "/home/u\\x")

    def test_backup_status_valid_takes_only_the_exact_shape(self):
        made = {"name": "asb-usage-atlas-5eed0c0d-2026-10-27.json", "path": "/example/b/x.json", "machines": 3, "hours": 3071}
        for value in (self.status(), self.status(nextAtMs=None, files=[]), self.status(lastError={"atMs": 1, "message": "Disk full."}),
                      self.status(made=made), self.status(keep=1, time="23:59"), self.status(keep=30, time="00:00")):
            self.assertTrue(asb.backup_status_valid(value), value)
        files = self.status()["files"][0]
        for value in (None, [], {}, self.status(extra=1), {k: v for k, v in self.status().items() if k != "running"},
                      self.status(enabled=1), self.status(running=None), self.status(time="3:00"), self.status(time="24:00"),
                      self.status(time="12:60"), self.status(keep=0), self.status(keep=31), self.status(keep=True), self.status(keep=5.0),
                      self.status(folder=None), self.status(path=1), self.status(defaultPath=None), self.status(nextAtMs="1"),
                      self.status(nextAtMs=True), self.status(files={}), self.status(files=[{**files, "bytes": "1"}]),
                      self.status(files=[{**files, "extra": 1}]), self.status(files=[["x"]]), self.status(lastError="failed"),
                      self.status(lastError={"atMs": 1}), self.status(lastError={"atMs": True, "message": "x"}),
                      self.status(made={**made, "hours": None}), self.status(made={**made, "extra": 1}), self.status(made=None)):
            self.assertFalse(asb.backup_status_valid(value), value)

    def test_backup_texts_sizes_counts_and_bodies(self):
        now = self.local_ms(2026, 10, 27, 12, 0)
        self.assertEqual(asb.backup_when(self.local_ms(2026, 10, 27, 3, 0), now), "Today at 03:00")
        self.assertEqual(asb.backup_when(self.local_ms(2026, 10, 26, 23, 59), now), "Yesterday at 23:59")
        self.assertEqual(asb.backup_when(self.local_ms(2026, 10, 25, 3, 0), now), "2026-10-25 03:00")
        self.assertEqual(asb.backup_size(512), "512 bytes")
        self.assertEqual(asb.backup_size(1023), "1023 bytes")
        self.assertEqual(asb.backup_size(980 * 1024 + 300), "980 KB")
        self.assertEqual(asb.backup_size(1234567), "1.2 MB")
        self.assertEqual(asb.backup_next_text(self.status(enabled=False, nextAtMs=None), now), "Daily backup is off.")
        self.assertEqual(asb.backup_next_text(self.status(running=True), now), "A backup is running…")
        self.assertEqual(asb.backup_next_text(self.status(nextAtMs=now), now), "Next backup: in a few minutes.")
        self.assertEqual(asb.backup_next_text(self.status(nextAtMs=now - 60_000), now), "Next backup: in a few minutes.")
        self.assertEqual(asb.backup_next_text(self.status(nextAtMs=self.local_ms(2026, 10, 27, 15, 0)), now), "Next backup: today at 15:00.")
        self.assertEqual(asb.backup_next_text(self.status(nextAtMs=self.local_ms(2026, 10, 28, 3, 0)), now), "Next backup: tomorrow at 03:00.")
        self.assertEqual(asb.backup_next_text(self.status(nextAtMs=self.local_ms(2026, 10, 29, 3, 0)), now), "Next backup: 2026-10-29 03:00.")
        self.assertEqual(asb.backup_error_text(self.status()), "")
        self.assertEqual(asb.backup_error_text(self.status(lastError={"atMs": now, "message": "Disk full."})), "Last backup failed: Disk full.")
        self.assertEqual((asb.count_text(1, "machine"), asb.count_text(2, "machine"), asb.count_text(3071, "hour")),
                         ("1 machine", "2 machines", "3,071 hours"))
        self.assertEqual(asb.backup_made_text({"machines": 3, "hours": 3071}, "asb-usage-2026-10-27.json"),
                         "Saved the usage of 3 machines (3,071 hours) to asb-usage-2026-10-27.json.")
        self.assertEqual(asb.backup_made_text({"machines": 1, "hours": 1}, "a.json"), "Saved the usage of 1 machine (1 hour) to a.json.")
        self.assertEqual(asb.usage_import_text({"machines": [{"machineId": "a", "name": "homeLP", "hours": 1497},
                                                             {"machineId": "b", "name": "workLP", "hours": 62}]}),
                         "Imported the usage of 2 machines: homeLP (1,497 hours), workLP (62 hours).")
        self.assertEqual(asb.usage_import_text({"machines": [{"machineId": "a", "name": "atlas", "hours": 1}]}),
                         "Imported the usage of 1 machine: atlas (1 hour).")
        self.assertEqual(asb.backup_settings_body(1, 4, 30, 3.0, ""), {"enabled": True, "time": "04:30", "keep": 3, "folder": ""})
        self.assertEqual(asb.backup_settings_body(False, 0, 5, 30, "/x"), {"enabled": False, "time": "00:05", "keep": 30, "folder": "/x"})
        self.assertEqual(asb.usage_export_name(self.local_ms(2026, 10, 27, 0, 30)), "asb-usage-2026-10-27.json")

    def test_export_usage_file_writes_through_a_private_temporary_file(self):
        document = {"format": "asb-usage-export", "version": 1, "exportedAtMs": 1,
                    "machines": [{"machineId": "a", "name": "atlas", "records": [[1], [2], [3]]},
                                 {"machineId": "b", "name": "homeLP", "records": [[4]]}]}
        routes = []
        def reply(value):
            def request(base, route, *args):
                routes.append((base, route) + args)
                return json.loads(json.dumps(value))
            return request
        with TemporaryDirectory() as folder:
            target = os.path.join(folder, "asb-usage-2026-10-27.json")
            with patch.dict(SCOPE, {"request_json": reply(document)}):
                self.assertEqual(asb.export_usage_file("http://127.0.0.1:1", target),
                                 "Saved the usage of 2 machines (4 hours) to asb-usage-2026-10-27.json.")
            self.assertEqual(routes, [("http://127.0.0.1:1", "/api/usage/export")])
            self.assertEqual(Path(target).read_text(), json.dumps(document, separators=(",", ":")))
            if os.name == "posix":
                self.assertEqual(os.stat(target).st_mode & 0o777, 0o600)
            self.assertEqual(os.listdir(folder), ["asb-usage-2026-10-27.json"])
            # A folder in the place of the file: the replace fails, and the temporary file goes.
            blocked = os.path.join(folder, "blocked.json")
            os.mkdir(blocked)
            with patch.dict(SCOPE, {"request_json": reply(document)}):
                with self.assertRaises(RuntimeError) as caught:
                    asb.export_usage_file("http://127.0.0.1:1", blocked)
            self.assertRegex(str(caught.exception), r"^Cannot save blocked\.json: .+\.$")
            self.assertEqual(sorted(os.listdir(folder)), ["asb-usage-2026-10-27.json", "blocked.json"])
            with patch.dict(SCOPE, {"request_json": reply(document)}):
                with self.assertRaisesRegex(RuntimeError, r"^Cannot save x\.json: No such file or directory\.$"):
                    asb.export_usage_file("http://127.0.0.1:1", os.path.join(folder, "missing", "x.json"))
            with patch.dict(SCOPE, {"request_json": reply(document)}), patch.object(os, "fdopen", side_effect=OSError()):
                with self.assertRaisesRegex(RuntimeError, r"^Cannot save x\.json: an error\.$"):
                    asb.export_usage_file("http://127.0.0.1:1", os.path.join(folder, "x.json"))
            self.assertEqual(sorted(os.listdir(folder)), ["asb-usage-2026-10-27.json", "blocked.json"])
            for value in ({**document, "format": "other"}, {**document, "machines": {}}, {**document, "machines": [{"records": {}}]},
                          {"machines": []}, None, [], "not an object"):
                with patch.dict(SCOPE, {"request_json": reply(value)}):
                    with self.assertRaisesRegex(RuntimeError, r"^This ASB engine gave an invalid usage export\.$"):
                        asb.export_usage_file("http://127.0.0.1:1", os.path.join(folder, "y.json"))
            self.assertEqual(sorted(os.listdir(folder)), ["asb-usage-2026-10-27.json", "blocked.json"])
            # O_EXCL must not overwrite or remove a file if the random temporary name collides.
            temporary = Path(folder, "collision.json.abcdef123456.tmp")
            temporary.write_text("keep this file")
            with patch.dict(SCOPE, {"request_json": reply(document)}), \
                    patch.object(SCOPE["uuid"], "uuid4", return_value=SimpleNamespace(hex="abcdef1234560000")):
                with self.assertRaisesRegex(RuntimeError, r"^Cannot save collision\.json: File exists\.$"):
                    asb.export_usage_file("http://127.0.0.1:1", str(Path(folder, "collision.json")))
            self.assertEqual(temporary.read_text(), "keep this file")
            with patch.dict(SCOPE, {"request_json": Mock(side_effect=RuntimeError("This ASB engine has no usage backups."))}):
                with self.assertRaisesRegex(RuntimeError, "no usage backups"):
                    asb.export_usage_file("http://127.0.0.1:1", os.path.join(folder, "y.json"))

    def test_import_usage_file_checks_the_file_and_posts_the_document(self):
        document = {"format": "asb-usage-export", "version": 1, "exportedAtMs": 1, "machines": []}
        result = {"machines": [{"machineId": "a", "name": "homeLP", "hours": 1497}, {"machineId": "b", "name": "workLP", "hours": 62}]}
        with TemporaryDirectory() as folder:
            path = os.path.join(folder, "usage.json")
            Path(path).write_text(json.dumps(document))
            request = Mock(return_value=result)
            with patch.dict(SCOPE, {"request_json": request}):
                self.assertEqual(asb.import_usage_file("http://127.0.0.1:1", path),
                                 "Imported the usage of 2 machines: homeLP (1,497 hours), workLP (62 hours).")
            request.assert_called_once_with("http://127.0.0.1:1", "/api/usage/import", "POST", document)
            for reply in (None, [], {}, {"machines": {}}, {"machines": [{"name": "x"}]}, {"machines": [{"name": 1, "hours": 1}]},
                          {"machines": [{"machineId": 1, "name": "atlas", "hours": 1}]},
                          {"machines": [{"machineId": "a", "name": "atlas", "hours": True}]}):
                with patch.dict(SCOPE, {"request_json": Mock(return_value=reply)}):
                    with self.assertRaisesRegex(RuntimeError, r"^The usage import response is not valid\.$"):
                        asb.import_usage_file("http://127.0.0.1:1", path)
            with patch.dict(SCOPE, {"request_json": Mock(side_effect=RuntimeError("This file is not an ASB usage export."))}):
                with self.assertRaisesRegex(RuntimeError, r"^This file is not an ASB usage export\.$"):
                    asb.import_usage_file("http://127.0.0.1:1", path)
            request = Mock()
            large = os.path.join(folder, "large.json")
            with open(large, "wb"):
                pass
            os.truncate(large, 64 * 1024 * 1024 + 1)
            for name, content in (("text.json", b"not json"), ("list.json", b"[1, 2]"), ("bytes.json", b"\xff\xfe")):
                Path(folder, name).write_bytes(content)
            with patch.dict(SCOPE, {"request_json": request}):
                for name, text in (("large.json", "The file is too large for an ASB usage export."),
                                   ("missing.json", "Cannot read missing.json."), ("text.json", "This file is not an ASB usage export."),
                                   ("list.json", "This file is not an ASB usage export."), ("bytes.json", "This file is not an ASB usage export.")):
                    with self.subTest(name=name):
                        with self.assertRaises(RuntimeError) as caught:
                            asb.import_usage_file("http://127.0.0.1:1", os.path.join(folder, name))
                        self.assertEqual(str(caught.exception), text)
                if os.name == "posix":
                    with self.assertRaisesRegex(RuntimeError, r"^Cannot read sub\.$"):
                        os.mkdir(os.path.join(folder, "sub"))
                        asb.import_usage_file("http://127.0.0.1:1", os.path.join(folder, "sub"))
            request.assert_not_called()


class ConnectorChecks(unittest.TestCase):
    """The text, the phones filter, and the child process of the group of Preferences > AI accounts."""

    def test_tunnel_state_and_step(self):
        status = {"platform": "linux", "funnel": "off"}
        self.assertEqual(asb.tunnel_state(status, 4678), "Public address: off")
        status.update(funnel="on", publicUrl="https://pc.example.net:8443")
        self.assertEqual(asb.tunnel_state(status, 4678), "Public address: on (https://pc.example.net:8443)")
        with self.assertRaises(ValueError):
            asb.tunnel_state(dict(status, publicUrl="https://pc.example.net/mcp/private"), 4678)
        self.assertEqual(asb.tunnel_state({"platform": "unsupported"}, 4678),
                         "Public address setup works on Linux only. Set up a tunnel to 4678 yourself.")
        self.assertEqual(asb.tunnel_plan({"next": "install", "text": "Install Tailscale.",
                                         "commands": [["pkexec", "apt-get", "update"], ["pkexec", "apt-get", "install", "tailscale"]]}),
                         ("Install Tailscale.", "pkexec apt-get update\npkexec apt-get install tailscale"))

    def account(self, **changes):
        return {"label": "work", "app": "chatgpt", "appName": "ChatGPT", "title": "Work", "message": True, "deviceId": "2",
                "deviceMissing": False, "lastRequestAtMs": 0, "requestCount": 0, "lastClient": None, "clientMismatch": False, **changes}

    def test_the_subtitle_says_the_last_request_the_wait_the_missing_device_and_the_client_mismatch(self):
        with patch.object(SCOPE["time"], "time", return_value=NOW / 1000):
            used = self.account(lastRequestAtMs=NOW - 120_000, requestCount=3)
            self.assertEqual(asb.connector_subtitle(used), "Label work · Last request 2m ago · 3 requests")
            self.assertEqual(asb.connector_subtitle({**used, "lastClient": "claude-ai"}),
                             "Label work · Last request 2m ago · 3 requests · claude-ai")
            mismatch = "Requests come from claude-ai, which is not ChatGPT. This account may use the URL of another account."
            self.assertEqual(asb.connector_subtitle({**used, "lastClient": "claude-ai", "clientMismatch": True}),
                             "Label work · Last request 2m ago · 3 requests · claude-ai\n" + mismatch)
            self.assertEqual(asb.connector_subtitle({**used, "lastClient": "claude-ai", "clientMismatch": True, "deviceMissing": True}),
                             "Label work · Its device was removed. Remove this account or pair it again.\n" + mismatch)
        self.assertEqual(asb.connector_subtitle(self.account()), "Label work · Waiting for the first request from Work")
        self.assertEqual(asb.connector_subtitle(self.account(deviceMissing=True)),
                         "Label work · Its device was removed. Remove this account or pair it again.")

    def test_the_public_address_shows_its_source_or_not_set(self):
        for source in ("detected", "saved"):
            self.assertEqual(asb.connector_address({"publicUrl": "https://pc.example.net", "publicUrlSource": source}),
                             f"https://pc.example.net ({source})")
        self.assertEqual(asb.connector_address({"publicUrl": "https://pc.example.net", "publicUrlSource": None}), "https://pc.example.net")
        self.assertEqual(asb.connector_address({"publicUrl": None, "publicUrlSource": None}), "Not set")

    def test_the_phones_list_leaves_out_the_devices_of_accounts(self):
        phones = [{"name": "Pixel"}, {"name": "Claude connector (Work)"}, {"name": "Claude connector (" + "x" * 33 + ")"}]
        accounts = [{"name": "Claude connector"}, {"name": "Claude connector (work-1)"}, {"name": "Claude connector (" + "x" * 32 + ")"}]
        self.assertEqual(asb.paired_phones(phones + accounts), phones)

    def command(self, output=b"{}", code=0, error=b"", node="node", args=("list",)):
        """connector_command with a fake Node child process. Gives the result, the error text, and the launch and timer mocks."""
        with patch("subprocess.Popen") as launch, patch.object(threading, "Timer") as timer:
            process = launch.return_value.__enter__.return_value
            process.returncode = code
            process.stdout.read.return_value = output
            process.stderr.readline.return_value = error
            try:
                result, problem = asb.connector_command(node, list(args)), None
            except ValueError as raised:
                result, problem = None, str(raised)
            return result, problem, launch, timer, process

    def test_the_command_runs_the_connector_with_json_and_one_timeout_for_each_command(self):
        import subprocess
        result, problem, launch, timer, process = self.command(b'{"accounts": []}', args=("check", "--name", "work"))
        self.assertEqual((result, problem), ({"accounts": []}, None))
        self.assertEqual(launch.call_args.args[0], ["node", str(SOURCE.with_name("asb.mjs")), "connector", "check", "--name", "work", "--json"])
        self.assertEqual(timer.call_args.args[0], 15)
        process.stdout.read.assert_called_once_with(65537)
        # No env: a secret never goes to the child process in its environment or its input.
        self.assertEqual(set(launch.call_args.kwargs), {"stdin", "stdout", "stderr"})
        self.assertIs(launch.call_args.kwargs["stdin"], subprocess.DEVNULL)
        self.assertEqual(self.command(args=("url", "--name", "work"))[3].call_args.args[0], 10)
        self.assertEqual(self.command(args=("list",))[3].call_args.args[0], 10)
        self.assertEqual(self.command(args=("tunnel", "status"))[3].call_args.args[0], 10)
        self.assertEqual(self.command(args=("tunnel", "setup"))[3].call_args.args[0], 600)
        self.assertEqual(self.command(args=("tunnel", "stop"))[3].call_args.args[0], 45)

    def test_the_command_has_no_console_window_on_windows(self):
        with patch.object(SCOPE["os"], "name", "nt"), patch("subprocess.CREATE_NO_WINDOW", 0x08000000, create=True):
            launch = self.command()[2]
        self.assertEqual(launch.call_args.kwargs["creationflags"], 0x08000000)

    def test_a_failed_command_shows_its_stderr_line_and_a_bad_reply_never_shows_the_output(self):
        secret = b"https://pc.example.net/mcp/0123456789abcdef"
        self.assertEqual(self.command(secret, 1, b"asb connector: no such account\n")[1], "asb connector: no such account")
        self.assertEqual(self.command(secret, 2)[1], "The connector command ended with code 2.")
        self.assertEqual(self.command(b"", 1, b"x" * 300 + b"\n")[1], "x" * 300)
        for output in (b"", secret, b"\xff\xfe", b"[1]", b'"text"', b"[" * 5000):
            with self.subTest(output=output):
                result, problem = self.command(output)[:2]
                self.assertEqual((result, problem), (None, "The connector response is not valid."))
        result, problem = self.command(b"x" * 65537)[:2]
        self.assertEqual((result, problem), (None, "The connector response is too large."))
        self.assertEqual(self.command(node=None)[1], "ASB did not get the Node path from its launcher.")

    def test_the_command_ends_and_says_so_when_the_timer_kills_the_child_process(self):
        with patch("subprocess.Popen") as launch, patch.object(threading, "Timer") as timer:
            process = launch.return_value.__enter__.return_value
            def read(_size):
                timer.call_args.args[1]()
                process.returncode = -9
                return b""
            process.stdout.read.side_effect = read
            with self.assertRaisesRegex(ValueError, "^The connector did not answer in 10 s.$"):
                asb.connector_command("node", ["list"])
            process.kill.assert_called_once_with()
            timer.return_value.cancel.assert_called_once_with()


class FeaturesChecks(unittest.TestCase):
    """The child process and the reply check of the Features section of Preferences."""
    FAILED = {"results": [{"id": "panel", "result": "failed", "detail": "GNOME Shell is not running."}]}

    def test_a_failed_command_gives_its_json_object_only_when_asked(self):
        with patch("subprocess.Popen") as launch, patch.object(threading, "Timer") as timer:
            process = launch.return_value.__enter__.return_value
            process.returncode = 1
            process.stdout.read.return_value = json.dumps(self.FAILED).encode()
            process.stderr.readline.return_value = b"asb features: panel failed\n"
            args = ["add", "panel"]
            command = ("node", "features", args, 60, "features")
            self.assertEqual(asb.cli_json_command(*command, json_on_error=True), self.FAILED)
            with self.assertRaisesRegex(ValueError, "^asb features: panel failed$"):
                asb.cli_json_command(*command)
            self.assertEqual(asb.features_command("node", args), self.FAILED)
            self.assertEqual(launch.call_args.args[0], ["node", str(SOURCE.with_name("asb.mjs")), "features", "add", "panel", "--json"])
            self.assertEqual(timer.call_args.args[0], 60)
            process.stdout.read.return_value = b"[]"
            with self.assertRaisesRegex(ValueError, "^asb features: panel failed$"):
                asb.features_command("node", args)

    def feature(self, **changes):
        return {"id": "panel", "name": "Top-bar panel", "state": "off", "detail": "Not installed.", "page": None, "switch": True, **changes}

    def test_only_a_list_of_features_with_all_fields_is_valid(self):
        self.assertTrue(asb.features_valid({"features": [self.feature(), self.feature(id="phone", state="partial", page="phone", switch=False)]}))
        self.assertTrue(asb.features_valid({"features": [], "more": 1}))
        incomplete = self.feature()
        del incomplete["page"]
        for value in (None, [], {}, {"features": None}, {"features": {}}, {"features": [1]}, {"features": [incomplete]},
                      {"features": [self.feature(state="maybe")]}, {"features": [self.feature(state=["on"])]},
                      {"features": [self.feature(switch=1)]}, {"features": [self.feature(page=3)]}, {"features": [self.feature(detail=None)]},
                      {"features": [self.feature(), self.feature(name=2)]}):
            with self.subTest(value=value):
                self.assertFalse(asb.features_valid(value))


class PhoneChecks(unittest.TestCase):
    def status(self, **changes):
        return {"enabled": True, "bindAddresses": ["192.168.50.4"], "port": 4630,
                "addresses": [{"address": "192.168.50.4", "interface": "enp0s1", "kind": "lan"}],
                "listening": [{"kind": "lan", "address": "192.168.50.4"}], "running": True, "error": "", "warning": "", "fingerprint": "abcd" * 16,
                "devices": [], "pairing": {"expiresAtMs": 0}, **changes}

    def editor(self):
        editor = object.__new__(PhoneEditor)
        editor.owner, editor.preferences = SimpleNamespace(closed=False), SimpleNamespace(closed=False)
        editor.base, editor.closed, editor.active, editor.loaded = "http://127.0.0.1:1", False, True, True
        editor.loading = editor.poll_loading = False
        editor.generation, editor.poll_timer, editor.form_loaded = 0, None, None
        editor.status, editor.address_checks, editor.remove_buttons = self.status(), {"192.168.50.4": Mock()}, []
        editor.devices_shown = None
        editor.pairing_uri, editor.expires_at, editor.pair_device_ids, editor.matrix = "", 0, set(), None
        for name in ("settings", "apply", "pair", "retry", "message", "status_label", "fingerprint", "enabled",
                     "address_list", "address_note", "port", "send_text", "message_row", "answer", "approve", "hook_status", "devices", "empty", "pairing", "qr", "link", "copy", "qr_help",
                     "files_row", "files_summary", "files_delete"):
            setattr(editor, name, Mock())
        editor.files_supported, editor.files_count, editor.files_loading, editor.files_generation, editor.files_dialog = False, 0, False, 0, None
        editor.message_supported = True
        editor.send_text.get_active.return_value = False
        editor.message_row.get_active.return_value = False
        editor.answer.get_active.return_value = False
        editor.approve.get_active.return_value = False
        editor.devices.get_first_child.return_value = None
        return editor

    def test_the_phones_list_leaves_out_connector_devices_and_rebuilds_its_rows_only_when_they_change(self):
        editor = self.editor()
        editor.render_devices = Mock()
        pixel, duet = {"id": "000000000001", "name": "Pixel"}, {"id": "000000000002", "name": "Claude connector (duet-1)"}
        editor.status = self.status(devices=[pixel, duet])
        editor.update_devices()
        editor.render_devices.assert_called_once_with([pixel])
        editor.empty.set_visible.assert_called_with(False)
        editor.devices.set_visible.assert_called_with(True)
        editor.update_devices()
        editor.render_devices.assert_called_once()
        # A connector device is not a phone, so no phone is left.
        editor.status = self.status(devices=[duet])
        editor.update_devices()
        editor.empty.set_visible.assert_called_with(True)
        editor.devices.set_visible.assert_called_with(False)

    def test_ai_accounts_reads_the_phone_status_and_updates_the_message_hint(self):
        editor = object.__new__(asb.AIAccountsEditor)
        editor.owner, editor.preferences = SimpleNamespace(closed=False), SimpleNamespace(closed=False)
        editor.base, editor.closed, editor.active, editor.loading = "http://127.0.0.1:1", False, False, False
        editor.generation, editor.connectors = 0, Mock()
        request = Mock()
        with patch.dict(SCOPE, {"request_async": request, "GLib": Mock()}):
            editor.set_active(True)
            self.assertEqual(request.call_args.args[1], "/api/phone")
            self.assertEqual(len(request.call_args.args), 4)
            request.call_args.args[2](self.status(), None)
            self.assertTrue(editor.loaded)
            for result, error in ((self.status(message=True), None), (None, "Cannot read."), ({}, None)):
                editor.request_phone()
                self.assertTrue(editor.loading)
                self.assertEqual(request.call_args.args[1], "/api/phone")
                request.call_args.args[2](result, error)
                self.assertFalse(editor.loading)
                self.assertTrue(editor.status["message"])
            editor.connectors.show_status.assert_called_with("The phone access response is not valid. Try again.", True)
            editor.connectors.refresh.assert_not_called()
            self.assertEqual(editor.connectors.update_message_hint.call_count, 4)

    def test_phone_helpers_cover_off_starting_running_error_and_fingerprint(self):
        self.assertEqual(asb.group_fingerprint("abcd" * 16), " ".join(["abcd"] * 16))
        self.assertEqual(asb.group_fingerprint(""), "")
        self.assertEqual(asb.phone_status_text(self.status()), "Running at https://192.168.50.4:4630 (Home network)")
        self.assertEqual(asb.phone_status_text(self.status(enabled=False, running=False)), "Phone access is off.")
        self.assertIn("Apply the settings", asb.phone_status_text(self.status(running=False)))
        self.assertEqual(asb.phone_status_text(self.status(running=False, error="Choose a private address.")),
                         "Choose a private address.")
        missing = "The phone address 10.147.17.4 is not on this PC now. ASB listens on it when it appears."
        self.assertEqual(asb.phone_status_text(self.status(port=4631, error=missing, listening=[
            {"kind": "lan", "address": "192.168.50.4"}, {"kind": "tailscale", "address": "100.101.102.103"}])),
            "Running at https://192.168.50.4:4631 (Home network), https://100.101.102.103:4631 (Tailscale)\n" + missing)

    def test_phone_files_text_and_editor_controls(self):
        self.assertEqual(asb.phone_files_text({"count": 0, "bytes": 0}), "No files (0 B)")
        self.assertEqual(asb.phone_files_text({"count": 1, "bytes": 512}), "1 file (512 B)")
        self.assertEqual(asb.phone_files_text({"count": 2, "bytes": 4096}), "2 files (4 KB)")
        self.assertEqual(asb.phone_files_text({"count": 3, "bytes": 2 * 1024 * 1024 + 512 * 1024}), "3 files (2.5 MB)")
        for bad in (None, {}, {"count": -1, "bytes": 0}, {"count": True, "bytes": 0}, {"count": 1, "bytes": "5"}):
            self.assertEqual(asb.phone_files_text(bad), "")
        editor = self.editor()
        editor.render_files({"count": 2, "bytes": 2048})
        editor.files_summary.set_label.assert_called_with("2 files (2 KB)")
        editor.files_row.set_sensitive.assert_called_with(True)
        editor.files_delete.set_sensitive.assert_called_with(True)
        editor.render_files({"count": 0, "bytes": 0})
        editor.files_delete.set_sensitive.assert_called_with(False)
        # Delete posts /api/phone/files/delete, then reads GET /api/phone/files for the real status.
        calls = []
        with patch.dict(SCOPE, {"request_async": lambda base, route, cb, dispatch, method, body: calls.append((route, method, body, cb)),
                                "GLib": SimpleNamespace(idle_add=lambda fn, *a: fn(*a))}):
            editor.request_phone_files("/api/phone/files/delete", "POST", {})
            self.assertEqual(calls[-1][:3], ("/api/phone/files/delete", "POST", {}))
            calls[-1][3]({"count": 0, "bytes": 0}, None)
            self.assertEqual(len(calls), 2)
            self.assertEqual(calls[-1][:3], ("/api/phone/files", "GET", None))
            calls[-1][3]({"count": 1, "bytes": 512}, None)
        editor.files_summary.set_label.assert_called_with("1 file (512 B)")
        editor.message.set_label.assert_called_with("Phone files deleted.")

    def test_qr_helper_builds_the_expected_matrix_or_returns_none_without_qrcode(self):
        import builtins
        original_import = builtins.__import__
        def no_qrcode(name, *args, **kwargs):
            if name == "qrcode":
                raise ModuleNotFoundError("qrcode")
            return original_import(name, *args, **kwargs)
        with patch("builtins.__import__", side_effect=no_qrcode):
            self.assertIsNone(asb.qr_matrix("asb://pair?v=1"))
        # A runner without PyGObject has no gi: fake it with working cairo support.
        pygobject = SimpleNamespace(require_foreign=Mock())
        code = Mock(get_matrix=Mock(return_value=[[True, False], [False, True]]))
        module = SimpleNamespace(QRCode=Mock(return_value=code), constants=SimpleNamespace(ERROR_CORRECT_M=17))
        with patch.dict("sys.modules", {"qrcode": module, "gi": pygobject}):
            self.assertEqual(asb.qr_matrix("asb://pair?v=1"), [[True, False], [False, True]])
        pygobject.require_foreign.assert_called_once_with("cairo")
        module.QRCode.assert_called_once_with(error_correction=17, border=4)
        code.add_data.assert_called_once_with("asb://pair?v=1")
        code.make.assert_called_once_with(fit=True)

    def test_phone_and_service_http_headers_success_and_errors(self):
        import io
        token = "cd" * 32
        routes = (("/api/phone", "GET"), ("/api/phone?force=1", "GET"), ("/api/phone/files", "GET"),
                  ("/api/phone/settings", "POST"), ("/api/phone/pairing", "POST"), ("/api/phone/files/delete", "POST"),
                  ("/api/phone/devices/a/revoke", "POST"), ("/api/phone/devices/012345abcdef/permissions", "POST"),
                  ("/api/service", "GET"))
        for route, method in routes:
            with self.subTest(route=route):
                transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"enabled": false}')))
                with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
                    self.assertEqual(asb.request_json("http://127.0.0.1:1", route, method, {}), {"enabled": False})
                request = transport.open.call_args.args[0]
                self.assertEqual(request.get_header("X-asb-source-token"), token)
                self.assertEqual(request.get_header("Origin"), "http://127.0.0.1:1" if method == "POST" else None)
        for route in ("/api/phonex", "/api/servicex", "/api/threads/a/pin"):
            transport = Mock(open=Mock(side_effect=OSError()))
            with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
                with self.assertRaises(RuntimeError):
                    asb.request_json("http://127.0.0.1:1", route)
            self.assertIsNone(transport.open.call_args.args[0].get_header("X-asb-source-token"))
        for route in ("/api/phone/settings", "/api/service"):
            failure = SCOPE["HTTPError"]("http://127.0.0.1:1" + route, 400, "Bad Request", {},
                                          io.BytesIO(b'{"error":"Choose a private address."}'))
            with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=failure))}):
                with self.assertRaisesRegex(RuntimeError, "Choose a private address"):
                    asb.request_json("http://127.0.0.1:1", route, "POST", {})
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(return_value=Reply(b'{}')))}):
            with self.assertRaisesRegex(RuntimeError, "Cannot change this session"):
                asb.request_json("http://127.0.0.1:1", "/api/threads/a/pin", "POST", {})

    def test_machine_group_http_token_replies_errors_and_timeouts(self):
        import io
        token = "ef" * 32
        for route, method, timeout in (("/api/group", "GET", 15), ("/api/group/invite", "POST", 15), ("/api/group/remove", "POST", 15),
                                       ("/api/group/join", "POST", 30), ("/api/group/leave", "POST", 30), ("/api/group/update", "POST", 90)):
            with self.subTest(route=route):
                transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"groupId": ""}')))
                with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
                    self.assertEqual(asb.request_json("http://127.0.0.1:1", route, method, {}), {"groupId": ""})
                request = transport.open.call_args.args[0]
                self.assertEqual(request.get_header("X-asb-source-token"), token)
                self.assertEqual(transport.open.call_args.kwargs["timeout"], timeout)
        transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{}')))
        with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
            asb.request_json("http://127.0.0.1:1", "/api/groupx")
            self.assertIsNone(transport.open.call_args.args[0].get_header("X-asb-source-token"))
            self.assertEqual(transport.open.call_args.kwargs["timeout"], 15)
        for payload, message in ((b'{"error":"This name is taken.","suggestion":"laptop-2"}', "This name is taken. Try the name laptop-2."),
                                 (b'{"error":"This name is taken.","suggestion":"-bad name"}', "This name is taken."),
                                 (b'{"error":"This name is taken.","suggestion":7}', "This name is taken."),
                                 (b'{"suggestion":"laptop-2"}', "Cannot load or change the machine group. "
                                                                 "Check that ASB is running, then try again.")):
            failure = SCOPE["HTTPError"]("http://127.0.0.1:1/api/group/join", 409, "Conflict", {}, io.BytesIO(payload))
            with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=failure))}):
                with self.assertRaises(RuntimeError) as raised:
                    asb.request_json("http://127.0.0.1:1", "/api/group/join", "POST", {"link": "", "name": ""})
            self.assertEqual(str(raised.exception), message)
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=OSError()))}):
            with self.assertRaises(RuntimeError) as raised:
                asb.request_json("http://127.0.0.1:1", "/api/group")
        # The Machines page compares this text while this machine updates.
        self.assertEqual(str(raised.exception), asb.MACHINE_GROUP_LOST)
        self.assertEqual(asb.MACHINE_GROUP_LOST, "Cannot load or change the machine group. Check that ASB is running, then try again.")

    def test_phone_form_values_keep_unsaved_edits_and_else_follow_the_server(self):
        status = self.status(port=4631, bindAddresses=["192.168.50.4", "10.147.17.4"])
        server = (True, 4631, ["192.168.50.4", "10.147.17.4"], False, False, False, False)
        self.assertEqual(asb.phone_form_values(None, (False, 4630, [], False, False, False, False), status), server)
        self.assertEqual(asb.phone_form_values((True, 4630, ["10.147.17.4", "192.168.50.4"], False, False, False, False),
                                               (True, 4630, ["192.168.50.4", "10.147.17.4"], False, False, False, False), status), server)
        edited = (True, 4632, ["192.168.50.4"], False, False, False, False)
        self.assertEqual(asb.phone_form_values((True, 4630, ["192.168.50.4", "10.147.17.4"], False, False, False, False), edited, status), edited)
        # A status without sendText, message, answer, or approve loads off; a changed switch alone is an unsaved edit.
        self.assertNotIn("sendText", status)
        self.assertNotIn("message", status)
        self.assertNotIn("answer", status)
        self.assertNotIn("approve", status)
        texted = (True, 4630, ["192.168.50.4", "10.147.17.4"], True, False, False, False)
        self.assertEqual(asb.phone_form_values((True, 4630, ["192.168.50.4", "10.147.17.4"], False, False, False, False), texted, status), texted)
        messaging = (True, 4630, ["192.168.50.4", "10.147.17.4"], True, False, False, True)
        self.assertEqual(asb.phone_form_values((True, 4630, ["192.168.50.4", "10.147.17.4"], True, False, False, False), messaging, status), messaging)
        answered = (True, 4630, ["192.168.50.4", "10.147.17.4"], True, True, False, False)
        self.assertEqual(asb.phone_form_values((True, 4630, ["192.168.50.4", "10.147.17.4"], True, False, False, False), answered, status), answered)
        approved = (True, 4630, ["192.168.50.4", "10.147.17.4"], True, True, True, False)
        self.assertEqual(asb.phone_form_values((True, 4630, ["192.168.50.4", "10.147.17.4"], True, True, False, False), approved, status), approved)
        self.assertEqual(asb.phone_form_values(None, None, self.status(sendText=True))[3], True)
        self.assertEqual(asb.phone_form_values(None, None, self.status(sendText=True, message=True))[6], True)
        self.assertEqual(asb.phone_form_values(None, None, self.status(sendText=True, answer=True))[4], True)
        self.assertEqual(asb.phone_form_values(None, None, self.status(sendText=True, answer=True, approve=True))[5], True)

    def test_phone_message_switch_is_independent_of_the_text_switch(self):
        editor = self.editor()
        editor.message_row.set_active = Mock()
        editor.message_row.set_sensitive = Mock()
        editor.answer.set_active = Mock()
        editor.answer.set_sensitive = Mock()
        # The text switch turns off only the answer switch.
        editor.send_text.get_active.return_value = False
        editor.send_text_changed()
        editor.answer.set_active.assert_called_with(False)
        self.assertFalse(editor.message_row.set_active.called)
        self.assertFalse(editor.message_row.set_sensitive.called)
        # render_status loads the message value with the text switch on or off; the engine field sets the sensitivity.
        gtk = SimpleNamespace(CheckButton=Mock(), Align=SimpleNamespace(CENTER=0),
                              AccessibleProperty=SimpleNamespace(LABEL=0, DESCRIPTION=1, KEY_SHORTCUTS=3))
        editor.address_list.get_first_child.return_value = None
        editor.devices.get_first_child.return_value = None
        for send_text in (True, False):
            with patch.dict(SCOPE, {"Gtk": gtk, "Adw": SimpleNamespace(ActionRow=Mock()), "GLib": SimpleNamespace(idle_add=Mock()), "request_async": Mock()}):
                editor.form_loaded = None
                editor.render_status(self.status(sendText=send_text, message=True), True)
            editor.message_row.set_active.assert_called_with(True)
            editor.message_row.set_sensitive.assert_called_with(True)
            self.assertTrue(editor.message_supported)

    def test_claude_hook_text_names_the_questions_only_entry(self):
        home = "/home/made-up"
        items = [{"dir": home + "/.claude", "state": "installed (questions only)"}, {"dir": home + "/b", "state": "installed"}]
        self.assertIn("installed (questions only)", asb.CLAUDE_HOOK_STATES)
        self.assertEqual(asb.claude_hook_text(items, home).split("\n"), [
            "Claude Code hook (~/.claude): questions only (run asb agent claude-hook install for approvals)",
            "Claude Code hook (~/b): installed"])

    def test_codex_hook_text_names_each_home_and_omits_absent_items(self):
        home = "/home/made-up"
        items = [{"dir": home + "/codex", "state": "installed"}, {"dir": home, "state": "not installed"},
                 {"dir": "/srv/codex", "state": "other launcher"}, {"dir": home + "/bad", "state": []},
                 {"dir": "bad", "state": "made-up"}, None]
        self.assertEqual(asb.codex_hook_text(items, home).split("\n"), [
            "Codex hook (~/codex): phone first (with Approve requests from phones on)",
            "Codex hook (~): not installed (run asb agent codex-hook install)",
            "Codex hook (/srv/codex): other launcher"])
        self.assertEqual(asb.codex_hook_text(None), "")
        self.assertEqual(asb.codex_hook_text([]), "")

    def test_phone_requests_retry_errors_and_preserve_poll_form(self):
        editor = self.editor()
        editor.loaded = False
        editor.render_status = Mock(side_effect=lambda *_args: setattr(editor, "loaded", True))
        request, glib = Mock(), SimpleNamespace(idle_add=Mock(), source_remove=Mock())
        with patch.dict(SCOPE, {"request_async": request, "GLib": glib}):
            editor.request_phone()
            self.assertTrue(editor.loading)
            callback = request.call_args.args[2]
            callback(None, "ASB is not answering.")
            self.assertFalse(editor.loading)
            editor.retry.set_visible.assert_called_with(True)
            editor.request_phone()
            request.call_args.args[2](self.status(), None)
            editor.render_status.assert_called_once_with(self.status(), True)
            editor.render_status.reset_mock()
            editor.pairing_uri, editor.expires_at = "asb://pair?v=1", NOW + 600_000
            with patch.object(SCOPE["time"], "time", return_value=NOW / 1000):
                editor.request_phone(poll=True)
                self.assertFalse(editor.loading)
                self.assertTrue(editor.poll_loading)
                count = request.call_count
                editor.request_phone(poll=True)
                self.assertEqual(request.call_count, count)
                request.call_args.args[2](None, "ASB is not answering.")
                editor.message.set_label.assert_called_with("ASB is not answering.")
                editor.request_phone(poll=True)
                request.call_args.args[2](self.status(pairing={"expiresAtMs": editor.expires_at}), None)
                editor.message.set_label.assert_called_with("")
            self.assertFalse(editor.poll_loading)
            self.assertFalse(editor.render_status.call_args.args[1])
            editor.request_phone("/api/phone/settings", "POST", {})
            request.call_args.args[2](self.status(), None)
            self.assertTrue(editor.render_status.call_args.args[1])

    def test_pairing_poll_stops_for_success_expiry_hide_and_stale_callbacks(self):
        editor = self.editor()
        editor.render_status = Mock()
        glib = SimpleNamespace(idle_add=Mock(), timeout_add_seconds=Mock(return_value=51), source_remove=Mock())
        request = Mock()
        result = {"uri": "asb://pair?v=1", "expiresAtMs": NOW + 600_000}
        with patch.dict(SCOPE, {"GLib": glib, "request_async": request, "qr_matrix": Mock(return_value=None)}), \
                patch.object(SCOPE["time"], "time", return_value=NOW / 1000):
            editor.show_pairing(result)
            glib.timeout_add_seconds.assert_called_once_with(3, editor.poll_pairing)
            editor.link.set_label.assert_called_with(result["uri"])
            editor.qr.set_visible.assert_called_with(False)
            self.assertTrue(editor.poll_pairing())
            callback = request.call_args.args[2]
            device = {"id": "new", "name": "New phone", "createdAtMs": NOW}
            callback(self.status(devices=[device]), None)
            self.assertIsNone(editor.poll_timer)
            self.assertEqual(editor.pairing_uri, "")
            editor.message.set_label.assert_called_with("Paired: New phone")
            glib.source_remove.assert_called_once_with(51)
            editor.show_pairing(result)
            editor.poll_pairing()
            callback = request.call_args.args[2]
            editor.expires_at = NOW - 1
            self.assertFalse(editor.poll_pairing())
            editor.message.set_label.assert_called_with("This pairing code has expired. Pair a phone to make a new one.")
            editor.render_status.reset_mock()
            callback(self.status(), None)
            editor.render_status.assert_not_called()
            editor.show_pairing(result)
            editor.poll_pairing()
            callback = request.call_args.args[2]
            editor.set_active(False)
            self.assertFalse(editor.poll_pairing())
            self.assertEqual(editor.pairing_uri, "")
            callback(self.status(), None)
            editor.render_status.assert_not_called()
            editor.set_active(True)
            callback(self.status(), None)
            editor.render_status.assert_not_called()
            editor.request_phone("/api/phone/pairing", "POST", {})
            callback = request.call_args.args[2]
            editor.close()
            callback(result, None)
            self.assertTrue(editor.closed)
            self.assertIsNone(editor.poll_timer)
            self.assertEqual(glib.timeout_add_seconds.call_count, 3)

    def test_settings_revoke_pairing_and_qr_use_native_values(self):
        editor = self.editor()
        editor.address_checks = {"192.168.50.4": Mock(get_active=Mock(return_value=True)),
                                  "10.147.17.4": Mock(get_active=Mock(return_value=False)),
                                  "100.101.102.103": Mock(get_active=Mock(return_value=True))}
        editor.enabled.get_active.return_value = False
        editor.port.get_value.return_value = 4631
        editor.send_text.get_active.return_value = True
        editor.answer.get_active.return_value = True
        editor.approve.get_active.return_value = True
        editor.request_phone = Mock()
        with patch.dict(SCOPE, {"GLib": SimpleNamespace(source_remove=Mock())}):
            editor.apply_settings()
            editor.request_phone.assert_called_with("/api/phone/settings", "POST",
                {"enabled": False, "bindAddresses": ["192.168.50.4", "100.101.102.103"], "port": 4631, "sendText": True,
                 "message": False, "answer": True, "approve": True})
            editor.revoke_device("a/b")
            editor.request_phone.assert_called_with("/api/phone/devices/a%2Fb/revoke", "POST", {})
            editor.pair_phone()
            editor.request_phone.assert_called_with("/api/phone/pairing", "POST", {})
            editor.active = False
            editor.request_phone.reset_mock()
            editor.apply_settings()
            editor.revoke_device("a")
            editor.pair_phone()
            editor.request_phone.assert_not_called()
        editor.matrix = [[True, False], [False, True]]
        context = Mock()
        editor.draw_qr(None, context, 241, 240)
        self.assertEqual([call.args for call in context.set_source_rgb.call_args_list], [(1, 1, 1), (0, 0, 0)])
        self.assertEqual([call.args for call in context.rectangle.call_args_list], [(0, 0, 120, 120), (120, 120, 120, 120)])

    def test_copy_link_remains_available_with_qr_and_rejects_expired_codes(self):
        editor = self.editor()
        clipboard = Mock()
        editor.get_clipboard = Mock(return_value=clipboard)
        result = {"uri": "asb://pair?v=1", "expiresAtMs": NOW + 600_000}
        glib = SimpleNamespace(timeout_add_seconds=Mock(return_value=51), source_remove=Mock())
        with patch.dict(SCOPE, {"GLib": glib, "qr_matrix": Mock(return_value=[[True]])}), \
                patch.object(SCOPE["time"], "time", return_value=NOW / 1000):
            editor.show_pairing(result)
            editor.copy.set_visible.assert_called_with(True)
            editor.qr.set_visible.assert_called_with(True)
            editor.link.set_visible.assert_called_with(False)
            editor.copy_pairing()
            clipboard.set.assert_called_once_with(result["uri"])
            clipboard.set.reset_mock()
            editor.expires_at = NOW - 1
            editor.copy_pairing()
            clipboard.set.assert_not_called()
            self.assertEqual(editor.pairing_uri, "")
            self.assertIsNone(editor.poll_timer)

class DataChecks(unittest.TestCase):
    def test_realize_disables_x11_frame_feedback_only_on_composited_displays(self):
        constructor = next(node for node in WINDOW.body if isinstance(node, ast.FunctionDef) and node.name == "__init__")
        hooks = [node for node in ast.walk(constructor) if isinstance(node, ast.Call)
                 and isinstance(node.func, ast.Attribute) and node.func.attr == "connect"
                 and node.args and isinstance(node.args[0], ast.Constant) and node.args[0].value == "realize"
                 and isinstance(node.args[1], ast.Attribute)]
        self.assertEqual(len(hooks), 1)
        self.assertEqual(hooks[0].args[1].attr, "watch_layout")
        for has_api, composited in ((True, True), (True, False), (False, True)):
            with self.subTest(has_api=has_api, composited=composited):
                surface = SimpleNamespace(connect=Mock(return_value=17))
                frame_sync = Mock()
                if has_api:
                    surface.set_frame_sync_enabled = frame_sync
                display = SimpleNamespace(is_composited=Mock(return_value=composited))
                window = object.__new__(Window)
                window.get_surface, window.get_display = lambda: surface, lambda: display
                window.queue_geometry = Mock()
                window.watch_layout()
                if has_api and composited:
                    frame_sync.assert_called_once_with(False)
                else:
                    frame_sync.assert_not_called()
                self.assertEqual(display.is_composited.call_count, int(has_api))
                self.assertIs(window.layout_surface, surface)
                self.assertEqual(window.surface_signal, 17)
                surface.connect.assert_called_once_with("layout", window.queue_geometry)
                window.queue_geometry.assert_called_once_with()

    def test_working_duration_uses_known_current_start_only(self):
        row = {"state": "working", "workingSinceMs": NOW - 133_000}
        self.assertEqual(asb.working_duration(row, NOW), "2m")
        self.assertEqual(asb.working_duration(row, NOW + 47_000), "3m")
        self.assertEqual(asb.working_duration({**row, "pending": True, "questionPending": True,
                                             "questionAttention": True, "manualUnread": True}, NOW), "2m")
        for seconds, expected in ((0, "<1m"), (59, "<1m"), (60, "1m"), (119, "1m"), (3599, "59m"), (3600, "1h00m"), (3723, "1h02m")):
            self.assertEqual(asb.working_duration({**row, "workingSinceMs": NOW - seconds * 1000}, NOW), expected)
        for start in (None, 0, -1, True, "unknown", NOW + 1, float("nan")):
            self.assertEqual(asb.working_duration({**row, "workingSinceMs": start}, NOW), "")
        for state in ("waiting", "idle", "unknown"):
            self.assertEqual(asb.working_duration({**row, "state": state}, NOW), "")

    def test_no_time_shows_seconds_and_the_clock_wakes_at_the_next_minute(self):
        row = {"state": "working", "workingSinceMs": NOW - 252_000}
        self.assertEqual(asb.spoken_duration(252), "4 minutes")
        self.assertEqual(asb.spoken_duration(59), "less than a minute")
        self.assertEqual(asb.working_duration(row, NOW), "4m")
        self.assertEqual(asb.tooltip_model(row, NOW, "/home/test")["state_text"], "Working · 4m")
        self.assertNotIn("whole_minutes=", SOURCE.read_text())
        wait = asb.clock_wait
        countdown = {"state": "idle", "limitResetsAtMs": NOW + 1_800_500}
        cases = (([row], 48), ([{**row, "workingSinceMs": NOW - 30_000}], 30), ([countdown], .5),
                 ([row, {**row, "workingSinceMs": NOW - 470_000}], 10), ([{**row, "workingSinceMs": NOW - 1_000, "archived": True}], 60),
                 ([{**row, "workingSinceMs": 0}], 60), ([{"state": "idle"}], 60), ([], 60),
                 # A Working time near its first minute wakes at the minute.
                 ([{**row, "workingSinceMs": NOW - 59_500}], .5))
        for threads, expected in cases:
            with self.subTest(threads=threads):
                self.assertEqual(wait(threads, NOW), expected)

    def test_card_state_words(self):
        word = asb.state_word
        for row, expected in (({"state": "idle", "lastOutcome": "failed"}, "Failed"), ({"state": "idle", "lastOutcome": "stopped"}, "Stopped"),
                              ({"state": "idle", "lastOutcome": "limit"}, "Stopped"), ({"state": "idle"}, "Idle"),
                              ({"state": "working", "lastOutcome": "failed"}, "Working"), ({"state": "waiting"}, "Waiting"),
                              ({"state": "foo"}, "Unknown"), ({}, "Unknown")):
            with self.subTest(row=row):
                self.assertEqual(word(row), expected)
        source = SOURCE.read_text()
        self.assertEqual(source.count('"Stopped"'), 1)
        self.assertIn('        return "Stopped"\n', source)

    def test_usage_limit_stop_square_shows_after_the_reset(self):
        indicator = asb.attention_indicator
        now = time.time() * 1000
        limit = {"state": "idle", "lastOutcome": "limit"}
        self.assertEqual(indicator({"state": "idle", "lastOutcome": "stopped"}), "stop")
        for reset in (now - 1000, 0):
            self.assertEqual(indicator({**limit, "limitResetsAtMs": reset}), "stop")
        self.assertEqual(indicator(limit), "stop")
        self.assertEqual(indicator({**limit, "limitResetsAtMs": now + 3_600_000}), "")
        self.assertEqual(indicator({**limit, "alert": True, "limitResetsAtMs": 0}), "alert")
        self.assertEqual(indicator({**limit, "alert": True, "limitResetsAtMs": now + 3_600_000}), "alert")
        model = lambda row: asb.tooltip_model({"id": "a", "title": "Chat", **row}, now, "/home/test")
        self.assertEqual(model(limit)["note"], "The usage limit stopped this task.")
        self.assertEqual(model({"state": "idle", "lastOutcome": "stopped"})["note"], "You stopped this task.")
        self.assertTrue(model({"state": "idle", "lastOutcome": "failed"})["state_text"].startswith("Failed · "))
        self.assertTrue(model(limit)["state_text"].startswith("Stopped · "))

    def test_times_have_two_digits_in_the_second_unit(self):
        for value, text in (((65,), "1m"), ((720,), "12m"), ((2820,), "47m"), ((3900,), "1h05m"), ((5,), "<1m"), ((65, True), "2m"),
                            ((0, True), "0m"), ((-5,), "<1m")):
            self.assertEqual(asb.duration_text(*value), text)
        for seconds, text in ((16_320, "4h32m"), (3 * 86_400 + 4 * 3600, "3d04h"), (300, "5m")):
            self.assertEqual(asb.limit_text(seconds), text)
        for minutes, text in ((65, "1h"), (60, "1h"), (59, "59m"), (52, "52m"), (23 * 60 + 50, "23h"), (24 * 60, "1d"), (30 * 60, "1d")):
            self.assertEqual(asb.mute_left_text(NOW + minutes * 60_000, NOW), text)
        self.assertEqual(asb.spoken_duration(65), "1 minute")
        self.assertEqual(asb.spoken_limit(3 * 86_400 + 4 * 3600), "3 days 4 hours")

    def test_mute_left_text_rounds_up_to_minutes(self):
        for left, text in ((1, "1m"), (30 * 60_000, "30m"), (61 * 60_000, "1h"),
                           (8 * 3_600_000, "8h"), (432 * 60_000, "7h"),
                           (24 * 3_600_000, "1d"), (30 * 3_600_000, "1d")):
            with self.subTest(left=left):
                self.assertEqual(asb.mute_left_text(NOW + left, NOW), text)

    def test_mute_active_checks_the_end_and_rejects_non_integer_ends(self):
        self.assertFalse(asb.mute_active({}, NOW))
        self.assertTrue(asb.mute_active({"muted": True}, NOW))
        for until, active in ((0, True), (NOW + 1, True), (NOW, False), (NOW - 1, False),
                              ("123", True), (float(NOW + 1), True), (-1, True), (True, True)):
            with self.subTest(until=until):
                self.assertEqual(asb.mute_active({"muted": True, "mutedUntilMs": until}, NOW), active)
        self.assertFalse(asb.mute_active({"muted": False, "mutedUntilMs": NOW + 1}, NOW))
        with patch.object(SCOPE["time"], "time", return_value=NOW / 1000):
            self.assertTrue(asb.mute_active({"muted": True, "mutedUntilMs": NOW + 1}))

    def test_ended_timed_mute_restores_mute_and_discard_actions(self):
        for state, discard in (("working", "Mark read when done"), ("idle", "Mark next result read")):
            row = {"state": state, "muted": True, "mutedUntilMs": NOW}
            self.assertIn(("Mute", "mute"), asb.row_menu_actions(row, NOW))
            self.assertIn((discard, "discard-result"), asb.row_menu_actions(row, NOW))
            self.assertIn(("Unmute", "unmute"), asb.row_menu_actions(row, NOW - 1))
            self.assertNotIn((discard, "discard-result"), asb.row_menu_actions(row, NOW - 1))

    def test_usage_limit_days_away_show_days_hours_and_the_weekday(self):
        row = {"id": "a", "provider": "codex", "providerLabel": "Codex", "title": "Chat", "state": "idle", "canOpen": True,
               "updatedAtMs": NOW - 600_000, "limitResetsAtMs": NOW + 3_600_000}
        # Rounded up; from 24 hours on, days and hours. The Working timer keeps its format.
        for seconds, text, spoken in ((86_400, "1d00h", "1 day"), (86_399, "23h59m", "23 hours 59 minutes"),
                                      (273_600, "3d04h", "3 days 4 hours"), (90_000, "1d01h", "1 day 1 hour"),
                                      (604_800, "7d00h", "7 days"), (176_399, "2d00h", "2 days")):
            self.assertEqual((asb.limit_text(seconds), asb.spoken_limit(seconds)), (text, spoken))
        self.assertEqual(asb.working_duration({"state": "working", "workingSinceMs": NOW - 273_600_000}, NOW), "76h00m")
        self.assertEqual(asb.clock_wait([{**row, "limitResetsAtMs": NOW + 273_600_000}], NOW), 60)

        time = SCOPE["time"]
        # NOW is Monday 21 September 2026, 14:13:20 UTC; UTC is the local zone here.
        with patch.object(time, "localtime", time.gmtime), patch.object(time, "time", lambda: NOW / 1000):
            for reset, text in ((NOW + 9 * 3_600_000, "It resets at 11:13 PM."),
                                (NOW + 10 * 3_600_000, "It resets Tuesday at 12:13 AM."),
                                (NOW + 273_600_000, "It resets Thursday at 6:13 PM."),
                                # Today's weekday a week away needs the date.
                                (NOW + 604_500_000, "It resets Monday 28 September at 2:08 PM.")):
                limited = {**row, "limitResetsAtMs": reset}
                self.assertEqual(asb.tooltip_model(limited, NOW, "/home/test")["limit"], f"Codex is out of usage. {text}")
                self.assertEqual(asb.tooltip_model(limited, None, "/home/test")["limit"], f"Codex is out of usage. {text}")
            strftime = time.strftime
            with patch.object(time, "strftime", lambda form, *at: strftime(form.replace("%p", ""), *at)):
                self.assertEqual(asb.tooltip_model({**row, "limitResetsAtMs": NOW + 273_600_000}, NOW, "/home/test")["limit"],
                                 "Codex is out of usage. It resets Thursday at 18:13.")

        window = object.__new__(Window)
        window.opening, window.open_errors = set(), {}
        gtk = SimpleNamespace(AccessibleProperty=SimpleNamespace(LABEL=0, DESCRIPTION=1, KEY_SHORTCUTS=3), AccessibleState=SimpleNamespace(BUSY=0))
        with patch.dict(SCOPE, {"Gtk": gtk}):
            for view, state in (("comfortable", "Resets in 3d04h"), ("compact", "Resets in 3d04h")):
                window.view = view
                widget = SimpleNamespace(asb_thread={**row, "limitResetsAtMs": NOW + 273_600_000}, asb_time_signature=None,
                                         asb_state_label=Mock(), asb_age_label=Mock(), asb_title_label=Mock(), asb_limit_clock=Mock(),
                                         asb_dot=Mock(), add_css_class=Mock(), remove_css_class=Mock(), set_sensitive=Mock(),
                                         update_property=Mock(), update_state=Mock())
                window.update_row_text(widget, NOW)
                widget.asb_state_label.set_label.assert_called_with(state)
                if view == "comfortable":
                    widget.asb_age_label.set_label.assert_called_with("")
                    widget.asb_age_label.set_visible.assert_called_with(False)
                self.assertEqual(widget.asb_accessible_label, "Open Chat in Codex. Idle. Usage limit. Resets in 3 days 4 hours.")

    def test_background_counts_and_sentence(self):
        for row, items, sentence in (
                ({}, [], ""),
                ({"backgroundCommands": 0, "backgroundAgents": 0}, [], ""),
                ({"backgroundCommands": 1}, [("command", 1, "1 command")], "1 command in the background."),
                ({"backgroundCommands": 3}, [("command", 3, "3 commands")], "3 commands in the background."),
                ({"backgroundAgents": 1}, [("agent", 1, "1 agent")], "1 agent in the background."),
                ({"backgroundAgents": 2, "backgroundCommands": 1}, [("command", 1, "1 command"), ("agent", 2, "2 agents")],
                 "1 command, 2 agents in the background."),
                # A value that is not a positive whole number shows nothing.
                ({"backgroundCommands": "2", "backgroundAgents": True}, [], ""),
                ({"backgroundCommands": -1, "backgroundAgents": 1.5}, [], "")):
            self.assertEqual((asb.background_counts(row), asb.background_sentence(row)), (items, sentence))
        model = asb.tooltip_model({"title": "T", "state": "idle", "backgroundAgents": 2, "backgroundCommands": 1}, NOW, "/home/u")
        self.assertEqual(model["background"], "1 command, 2 agents in the background.")
        self.assertEqual(asb.tooltip_description(model).split("\n")[2:4], ["Idle · " + asb.row_meta({"state": "idle"}, NOW).split(" · ")[1],
                                                                           "1 command, 2 agents in the background."])

    def test_bad_card_values_do_not_stop_the_render(self):
        window = object.__new__(Window)
        window.clear_read_feedback = window.update_card_actions = window.update_row_text = window.update_drawer_style = Mock()
        window.open_errors = {}
        window.view = "compact"
        widget = SimpleNamespace(asb_view="compact", asb_thread={}, set_activatable=Mock(), asb_mark=Mock(), asb_source_badge=Mock(),
                                 asb_where_icon=None, asb_where_label=Mock(), asb_dot=Mock(), asb_state_label=Mock(),
                                 asb_folder=Mock(), add_css_class=Mock(), remove_css_class=Mock())
        # A member row with no provider.
        window.update_session_row(widget, {"id": "m:a:1", "remote": True, "state": "idle"})
        # A reset time past the largest JavaScript date.
        self.assertEqual(asb.tooltip_model({"state": "idle", "limitResetsAtMs": 1e20}, NOW, "/home/u")["limit"], "")

    def test_filters_state_order_pending_and_archive(self):
        self.assertEqual([row["id"] for row in asb.filtered_rows(FIXTURE)], ["claude:local_mock", "second", "first", "unknown"])
        self.assertEqual(len(asb.filtered_rows(FIXTURE, archived=True)), 5)
        for query, expected in [("SWITCHING", ["first"]), ("/example/Notes", ["claude:local_mock"]),
                                ("Claude Desktop", ["claude:local_mock"]), ("missing", [])]:
            self.assertEqual([row["id"] for row in asb.filtered_rows(FIXTURE, query=query)], expected)
        self.assertEqual([row["id"] for row in asb.filtered_rows(FIXTURE, app="codex", state="unknown")], ["unknown"])
        self.assertEqual([row["id"] for row in asb.filtered_rows(FIXTURE, pending_only=True)], ["claude:local_mock", "second"])
        self.assertIn("Pinned", asb.row_meta({**FIXTURE["threads"][0], "pinned": True}, NOW))
        self.assertIn("Archived", asb.row_meta(FIXTURE["threads"][-1], NOW))

    def test_column_capacity_and_unique_coverage(self):
        rows = mock_dashboard()["threads"]
        for width, expected in ((360, 1), (680, 2), (1040, 4)):
            columns, capacity, pages = asb.pack_columns(rows, width, 660)
            self.assertEqual(columns, expected)
            self.assertEqual(capacity, 29)
            self.assertEqual([row["id"] for column in pages for row in column], [row["id"] for row in rows])
            self.assertGreater(asb.pack_columns(rows, width, 800)[1], capacity)
        for width, columns in ((160, 6), (240, 4), (600, 1)):
            self.assertEqual(asb.pack_columns(rows, 1080, 245, width)[0], columns)
        self.assertEqual(asb.pack_columns(rows, 360, 700, 160)[0], 2)
        for height in (22, 68):
            columns, capacity, pages = asb.pack_columns(rows, 1040, 660, row_height=height)
            self.assertEqual(capacity, 656 // height)
            self.assertEqual([row["id"] for column in pages for row in column], [row["id"] for row in rows])

    def test_layout_width_validation_persistence_and_reset(self):
        with TemporaryDirectory(prefix="asb-layout-test-") as directory:
            path = Path(directory) / "layout.json"
            self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "compact", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            asb.write_layout(path, 160)
            self.assertEqual(asb.read_layout(path)["columnWidth"], 160)
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            previous = path.read_bytes()
            for invalid in (159, 601, 240.5, "240", True):
                with self.assertRaises(ValueError):
                    asb.write_layout(path, invalid)
                self.assertEqual(path.read_bytes(), previous)
            asb.write_layout(path)
            self.assertFalse(path.exists())
            self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "compact", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})

    def test_layout_folded_machines_round_trip_and_invalid_values(self):
        with TemporaryDirectory(prefix="asb-fold-layout-") as directory:
            path = Path(directory) / "layout.json"
            asb.write_layout(path, folded_machines=["laptop", "", "laptop"])
            self.assertEqual(json.loads(path.read_text())["foldedMachines"], ["", "laptop"])
            self.assertEqual(asb.read_layout(path)["foldedMachines"], ["", "laptop"])
            # Other saves keep the folded machines.
            asb.write_layout(path, 180)
            self.assertEqual(asb.read_layout(path)["foldedMachines"], ["", "laptop"])
            # Nothing folded and all else default: the file goes.
            asb.write_layout(path, folded_machines=[])
            self.assertFalse(path.exists())
            for invalid in ("laptop", [1], ["x" * 65], [str(index) for index in range(65)], {"laptop": True}, None):
                with self.subTest(invalid=invalid):
                    path.write_text(json.dumps({"version": 1, "columnWidth": 240, "foldedMachines": invalid}))
                    self.assertEqual(asb.read_layout(path)["foldedMachines"], [])
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "foldedMachines": ["x" * 64] + [str(index) for index in range(63)]}))
            self.assertEqual(len(asb.read_layout(path)["foldedMachines"]), 64)
            before = path.read_bytes()
            for invalid in ([1], ["x" * 65], [str(index) for index in range(65)]):
                with self.subTest(write=invalid), self.assertRaises(ValueError):
                    asb.write_layout(path, 240, folded_machines=invalid)
                self.assertEqual(path.read_bytes(), before)

    def test_view_setting_legacy_width_save_and_reset(self):
        with TemporaryDirectory(prefix="asb-view-test-") as directory:
            path = Path(directory) / "layout.json"
            path.write_text(json.dumps({"version": 1, "columnWidth": 180}))
            self.assertEqual(asb.read_layout(path), {"columnWidth": 180, "view": "compact", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            asb.write_layout(path, 180, "comfortable")
            self.assertEqual(asb.read_layout(path), {"columnWidth": 180, "view": "comfortable", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            asb.write_layout(path, 320)
            self.assertEqual(asb.read_layout(path), {"columnWidth": 320, "view": "comfortable", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            asb.write_layout(path)
            self.assertTrue(path.exists())
            self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "comfortable", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            before = path.read_bytes()
            with self.assertRaises(ValueError):
                asb.write_layout(path, 240, "unknown")
            self.assertEqual(path.read_bytes(), before)
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            asb.write_layout(path, 240, "compact")
            asb.write_layout(path)
            self.assertFalse(path.exists())

    def test_layout_accepts_legacy_show_app_pills_and_never_writes_it(self):
        with TemporaryDirectory(prefix="asb-toolbar-layout-") as directory:
            path = Path(directory) / "layout.json"
            # ASB does not use the old value, so any value loads.
            for value in (0, 1, "true", None, [], {}):
                path.write_text(json.dumps({"version": 1, "columnWidth": 240, "showAppPills": value}))
                self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "compact", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "showAppPills": True}))
            self.assertNotIn("showAppPills", asb.read_layout(path))
            asb.write_layout(path, 180, "compact")
            self.assertEqual(asb.read_layout(path), {"columnWidth": 180, "view": "compact", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            self.assertNotIn("showAppPills", json.loads(path.read_text()))
            asb.write_layout(path, 320, "comfortable")
            self.assertEqual(asb.read_layout(path), {"columnWidth": 320, "view": "comfortable", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            self.assertNotIn("showAppPills", json.loads(path.read_text()))
            asb.write_layout(path)
            self.assertTrue(path.exists())
            self.assertEqual(asb.read_layout(path)["columnWidth"], 240)
            self.assertNotIn("showAppPills", json.loads(path.read_text()))
            before = path.read_bytes()
            with self.assertRaises(ValueError):
                asb.write_layout(path, 240, "compact", "false")
            self.assertEqual(path.read_bytes(), before)
            window = object.__new__(Window)
            window.column_width, window.view, window.layout_path, window.copy_kind = 180, "comfortable", path, "absolute"
            window.card_limit, window.layout_error, window.dragging = 100, Mock(), False
            window.width_control = Mock(set_value=Mock(side_effect=lambda width: setattr(window, "column_width", width)))
            window.reset_width()
            self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "comfortable", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            window.save_width()
            self.assertNotIn("showAppPills", json.loads(path.read_text()))

    def test_card_limit_layout_validation_and_setting_preservation(self):
        with TemporaryDirectory(prefix="asb-card-limit-layout-") as directory:
            path = Path(directory) / "layout.json"
            path.write_text(json.dumps({"version": 1, "columnWidth": 240}))
            self.assertEqual(asb.read_layout(path)["cardLimit"], 100)
            for value in (50, 100, 200, 500, 0):
                asb.write_layout(path, 240, card_limit=value)
                self.assertEqual(asb.read_layout(path)["cardLimit"], value)
                self.assertEqual("cardLimit" in json.loads(path.read_text()), value != 100)
            previous = path.read_bytes()
            for invalid in (1, "100", True, False, 101, -1, None, [], 100.0):
                path.write_bytes(previous)
                if invalid is not None:
                    with self.assertRaises(ValueError):
                        asb.write_layout(path, 240, card_limit=invalid)
                    self.assertEqual(path.read_bytes(), previous)
                path.write_text(json.dumps({"version": 1, "columnWidth": 240, "cardLimit": invalid}))
                with self.assertRaisesRegex(ValueError, "Cards on the board must be 50, 100, 200, 500, or All."):
                    asb.read_layout(path)
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "cardLimit": 200}))
            asb.write_layout(path, 320)
            asb.write_layout(path, 320, "comfortable")
            asb.write_layout(path, 320, "comfortable")
            self.assertEqual(asb.read_layout(path), {"columnWidth": 320, "view": "comfortable", "cardLimit": 200, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            window = object.__new__(Window)
            window.column_width, window.view, window.layout_path, window.copy_kind = 320, "comfortable", path, "absolute"
            window.card_limit, window.layout_error, window.dragging = 200, Mock(), False
            window.width_control = Mock(set_value=Mock(side_effect=lambda width: setattr(window, "column_width", width)))
            window.reset_width()
            self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "comfortable", "cardLimit": 200, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            window.save_width()
            self.assertEqual(asb.read_layout(path)["cardLimit"], 200)
            # The delete branch keeps a file that holds a limit other than the default.
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "cardLimit": 0}))
            asb.write_layout(path)
            self.assertEqual(asb.read_layout(path)["cardLimit"], 0)
            asb.write_layout(path, card_limit=100)
            self.assertFalse(path.exists())
            # The Preferences control: the same value does nothing, a failed save selects the old value again.
            window.card_limit, window.show_all_cards, window.copy_kind = 100, True, "absolute"
            window.card_limit_setting, window.card_limit_error, window.filter_changed = Mock(get_selected=Mock(return_value=1)), Mock(), Mock()
            window.change_card_limit()
            window.filter_changed.assert_not_called()
            self.assertFalse(path.exists())
            window.card_limit_setting.get_selected.return_value = 2
            window.change_card_limit()
            self.assertEqual((window.card_limit, window.show_all_cards, asb.read_layout(path)["cardLimit"]), (200, False, 200))
            window.card_limit_error.set_label.assert_called_with("")
            window.filter_changed.assert_called_once_with()
            window.card_limit_setting.get_selected.return_value = 4
            with patch.dict(SCOPE, {"write_layout": Mock(side_effect=OSError("Save failed"))}):
                window.change_card_limit()
            self.assertEqual(window.card_limit, 200)
            window.card_limit_setting.set_selected.assert_called_once_with(2)
            window.card_limit_error.set_label.assert_called_with("Save failed")
            window.filter_changed.assert_called_once_with()

    def test_old_copy_kinds_read_as_absolute(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / "layout.json"
            for kind in ("relative", "session-id"):
                path.write_text(json.dumps({"version": 1, "columnWidth": 240, "copyKind": kind}))
                self.assertEqual(asb.read_layout(path)["copyKind"], "absolute")
                asb.write_layout(path, 240)
                self.assertEqual(json.loads(path.read_text())["copyKind"], "absolute")

    def test_copy_kind_layout_validation_and_setting_preservation(self):
        with TemporaryDirectory(prefix="asb-copy-kind-layout-") as directory:
            path = Path(directory) / "layout.json"
            self.assertEqual(asb.read_layout(path)["copyKind"], "absolute")
            path.write_text(json.dumps({"version": 1, "columnWidth": 240}))
            self.assertEqual(asb.read_layout(path)["copyKind"], "absolute")
            asb.write_layout(path, 240, copy_kind="absolute")
            self.assertEqual(asb.read_layout(path)["copyKind"], "absolute")
            self.assertEqual(json.loads(path.read_text())["copyKind"], "absolute")
            asb.write_layout(path, 240, copy_kind="name")
            self.assertEqual(asb.read_layout(path)["copyKind"], "name")
            self.assertEqual(json.loads(path.read_text())["copyKind"], "name")
            previous = path.read_bytes()
            for invalid in ("session", "Relative", "ABSOLUTE", 1, True, None, [], {}):
                path.write_bytes(previous)
                if invalid is not None:
                    with self.assertRaises(ValueError):
                        asb.write_layout(path, 240, copy_kind=invalid)
                    self.assertEqual(path.read_bytes(), previous)
                path.write_text(json.dumps({"version": 1, "columnWidth": 240, "copyKind": invalid}))
                with self.assertRaisesRegex(ValueError, "Copy kind must be Absolute or Name."):
                    asb.read_layout(path)
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "copyKind": "absolute"}))
            asb.write_layout(path, 320)
            asb.write_layout(path, 320, "comfortable")
            asb.write_layout(path, 320, "comfortable")
            asb.write_layout(path, 320, "comfortable", card_limit=200)
            self.assertEqual(asb.read_layout(path), {"columnWidth": 320, "view": "comfortable",
                                                     "cardLimit": 200, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            # A default layout is deleted; the Name kind keeps the file.
            asb.write_layout(path, copy_kind="name")
            self.assertTrue(path.exists())
            self.assertEqual(json.loads(path.read_text())["copyKind"], "name")
            asb.write_layout(path)
            self.assertTrue(path.exists())
            self.assertEqual(asb.read_layout(path)["copyKind"], "name")
            path.write_text(json.dumps({"version": 1, "columnWidth": 240}))
            asb.write_layout(path, copy_kind="absolute")
            self.assertFalse(path.exists())
            window = object.__new__(Window)
            window.column_width, window.view, window.layout_path = 240, "compact", path
            window.card_limit, window.layout_error, window.dragging, window.copy_kind = 100, Mock(), False, "absolute"
            window.width_control = Mock(set_value=Mock(side_effect=lambda width: setattr(window, "column_width", width)))
            window.save_width()
            self.assertEqual(asb.read_layout(path)["copyKind"], "absolute")
            window.reset_width()
            self.assertEqual(asb.read_layout(path)["copyKind"], "absolute")
            # A failed save keeps the old kind and shows the error.
            window.copy_kind = "name"
            window.set_notice = Mock()
            with patch.dict(SCOPE, {"write_layout": Mock(side_effect=OSError("Save failed"))}):
                window.change_copy_kind("absolute")
            self.assertEqual(window.copy_kind, "name")
            window.layout_error.set_label.assert_called_with("Save failed")
            window.set_notice.assert_called_once_with("Save failed", temporary=True)
            window.change_copy_kind("absolute")
            self.assertEqual((window.copy_kind, asb.read_layout(path)["copyKind"]), ("absolute", "absolute"))
            self.assertEqual(window.change_copy_kind("absolute"), None)

    def test_pet_layout_validation_and_setting_preservation(self):
        with TemporaryDirectory(prefix="asb-pet-layout-") as directory:
            path = Path(directory) / "layout.json"
            self.assertEqual(asb.read_layout(path)["pet"], "off")
            path.write_text(json.dumps({"version": 1, "columnWidth": 320, "view": "comfortable", "cardLimit": 200, "copyKind": "absolute"}))
            asb.write_layout(path, 240, pet="crab")
            self.assertEqual(json.loads(path.read_text()), {"version": 1, "columnWidth": 240, "view": "comfortable", "cardLimit": 200,
                                                            "copyKind": "absolute", "pet": "crab"})
            self.assertEqual(asb.read_layout(path), {"columnWidth": 240, "view": "comfortable", "cardLimit": 200,
                                                     "copyKind": "absolute", "pet": "crab", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []})
            # The other saves keep the pet.
            window = object.__new__(Window)
            window.column_width, window.view, window.layout_path, window.copy_kind, window.pet = 320, "comfortable", path, "absolute", "crab"
            window.card_limit, window.layout_error, window.dragging = 200, Mock(), False
            window.width_control = Mock(set_value=Mock(side_effect=lambda width: setattr(window, "column_width", width)))
            window.save_width()
            window.reset_width()
            self.assertEqual(asb.read_layout(path)["pet"], "crab")
            before = path.read_bytes()
            for invalid in ("dog", "Crab", "", 1, True, [], {}):
                with self.assertRaisesRegex(ValueError, "Pets must be Off, Crab, Pigeon, or Cat."):
                    asb.write_layout(path, pet=invalid)
                self.assertEqual(path.read_bytes(), before)
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "pet": "dog"}))
            with self.assertRaisesRegex(ValueError, "Pets must be Off, Crab, Pigeon, or Cat."):
                asb.read_layout(path)
            # Off is the default and is not written; a default layout is deleted.
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "pet": "cat"}))
            asb.write_layout(path, 240, pet="off")
            self.assertNotIn("pet", json.loads(path.read_text()))
            asb.write_layout(path, pet="off")
            self.assertFalse(path.exists())

    def test_background_counts_layout_is_off_unless_saved_as_true(self):
        with TemporaryDirectory(prefix="asb-background-layout-") as directory:
            path = Path(directory) / "layout.json"
            # Absent: off.
            self.assertFalse(asb.read_layout(path)["backgroundCounts"])
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "pet": "cat"}))
            self.assertFalse(asb.read_layout(path)["backgroundCounts"])
            # On is saved as true and kept by the other saves.
            asb.write_layout(path, 240, background_counts=True)
            self.assertEqual(json.loads(path.read_text()), {"version": 1, "columnWidth": 240, "copyKind": "absolute", "pet": "cat", "backgroundCounts": True})
            self.assertTrue(asb.read_layout(path)["backgroundCounts"])
            asb.write_layout(path, 300, pet="crab")
            self.assertTrue(asb.read_layout(path)["backgroundCounts"])
            # An invalid saved value reads as off; an invalid new value is refused and the file stays.
            for invalid in (1, "true", None, [], {}):
                path.write_text(json.dumps({"version": 1, "columnWidth": 240, "backgroundCounts": invalid}))
                self.assertFalse(asb.read_layout(path)["backgroundCounts"])
            before = path.read_bytes()
            for invalid in (1, "true", []):
                with self.assertRaisesRegex(ValueError, "Background counts must be on or off."):
                    asb.write_layout(path, background_counts=invalid)
                self.assertEqual(path.read_bytes(), before)
            # Off is the default and is not written; a default layout is deleted.
            asb.write_layout(path, 240, background_counts=True)
            asb.write_layout(path, 240, background_counts=False)
            self.assertNotIn("backgroundCounts", json.loads(path.read_text()))
            asb.write_layout(path, background_counts=False)
            self.assertFalse(path.exists())

    def test_sounds_layout_is_on_unless_saved_off(self):
        with TemporaryDirectory(prefix="asb-sounds-layout-") as directory:
            path = Path(directory) / "layout.json"
            # Absent, an old layout, and an invalid value: on (an update keeps the sounds).
            self.assertTrue(asb.read_layout(path)["sounds"])
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "pet": "cat"}))
            self.assertTrue(asb.read_layout(path)["sounds"])
            # Off is saved as false and kept by the other saves.
            asb.write_layout(path, 240, sounds=False)
            self.assertEqual(json.loads(path.read_text()), {"version": 1, "columnWidth": 240, "copyKind": "absolute", "pet": "cat", "sounds": False})
            asb.write_layout(path, 300, pet="crab", background_counts=True)
            self.assertFalse(asb.read_layout(path)["sounds"])
            for invalid in (0, "false", None, []):
                path.write_text(json.dumps({"version": 1, "columnWidth": 240, "sounds": invalid}))
                self.assertTrue(asb.read_layout(path)["sounds"])
            before = path.read_bytes()
            with self.assertRaisesRegex(ValueError, "Sounds must be on or off."):
                asb.write_layout(path, sounds="off")
            self.assertEqual(path.read_bytes(), before)
            # On is the default and is not written; a default layout is deleted.
            asb.write_layout(path, 240, sounds=False)
            asb.write_layout(path, 240, sounds=True)
            self.assertNotIn("sounds", json.loads(path.read_text()))
            asb.write_layout(path, sounds=True)
            self.assertFalse(path.exists())

    def test_drawer_choices_layout_and_request_body(self):
        self.assertEqual(asb.DRAWER_CHOICES, ("1h", "8h", "1d", "always"))
        self.assertEqual(list(asb.DRAWER_WORDS.values()), ["1 hour", "8 hours", "1 day", "Always"])
        window = object.__new__(Window)
        window.session_action = Mock()
        with TemporaryDirectory() as directory:
            path = Path(directory) / "layout.json"
            for choice, duration in zip(asb.DRAWER_CHOICES, (3600000, 28800000, 86400000, None)):
                asb.write_layout(path, 240, drawer_for=choice)
                asb.write_layout(path, 320, mute_for="30m")
                window.drawer_for = asb.read_layout(path)["drawerFor"]
                self.assertEqual(window.drawer_for, choice)
                window.row_action(None, Mock(get_string=lambda: "session"), "drawer-in")
                window.session_action.assert_called_with("session", "drawer-in", {"durationMs": duration} if duration else {})
            self.assertNotIn("drawerFor", json.loads(path.read_text()))
            with self.assertRaises(ValueError):
                asb.write_layout(path, 240, drawer_for="30m")
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "drawerFor": "30m"}))
            with self.assertRaises(ValueError):
                asb.read_layout(path)

    def test_drawer_caption_and_time_left(self):
        now = datetime(2026, 12, 16, 14, 40).timestamp() * 1000
        row = {"drawer": True, "drawerUntilMs": 0}
        self.assertEqual(asb.drawer_caption_text(row, now), "Until you take it out")
        for hours, prefix in ((1, "Back at "), (24, "Back Thursday ")):
            until = int(now + hours * 3600000)
            row["drawerUntilMs"] = until
            self.assertEqual(asb.drawer_caption_text(row, now), prefix + asb.local_clock_text(until))
        self.assertEqual(asb.clock_wait([row], now + 15000), 45)
        self.assertEqual(asb.clock_wait([row], row["drawerUntilMs"]), 60)
        for minutes, text in ((42, "42m"), (432, "7h12m"), (480, "8h"), (1440, "1d")):
            self.assertEqual(asb.mute_left_text(now + minutes * 60000 - 1, now, show_minutes=True), text)

    def test_mute_for_layout_validation_and_setting_preservation(self):
        with TemporaryDirectory(prefix="asb-mute-for-layout-") as directory:
            path = Path(directory) / "layout.json"
            self.assertEqual(asb.read_layout(path)["muteFor"], "30m")
            for choice in ("1h", "8h", "1d", "always"):
                asb.write_layout(path, 240, mute_for=choice)
                self.assertEqual(json.loads(path.read_text()), {"version": 1, "columnWidth": 240, "copyKind": "absolute", "muteFor": choice})
                self.assertEqual(asb.read_layout(path)["muteFor"], choice)
            # 30 min is the default: it is not written, and a default layout is deleted.
            asb.write_layout(path, 240, mute_for="30m")
            self.assertNotIn("muteFor", json.loads(path.read_text()))
            asb.write_layout(path, mute_for="30m")
            self.assertFalse(path.exists())
            asb.write_layout(path, 240, mute_for="8h")
            before = path.read_bytes()
            for invalid in ("30 min", "2h", "Always", "", 1, True, [], {}):
                with self.assertRaisesRegex(ValueError, "Mute for must be 30 min, 1 hour, 8 hours, 1 day, or Always."):
                    asb.write_layout(path, mute_for=invalid)
                self.assertEqual(path.read_bytes(), before)
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "muteFor": "2h"}))
            with self.assertRaisesRegex(ValueError, "Mute for must be 30 min, 1 hour, 8 hours, 1 day, or Always."):
                asb.read_layout(path)
            # The other saves keep the choice.
            path.write_bytes(before)
            asb.write_layout(path, 320, "comfortable", card_limit=200, copy_kind="absolute", pet="cat")
            self.assertEqual(asb.read_layout(path)["muteFor"], "8h")
            window = object.__new__(Window)
            window.column_width, window.view, window.layout_path, window.copy_kind, window.pet = 320, "comfortable", path, "absolute", "cat"
            window.card_limit, window.layout_error, window.dragging, window.mute_for = 200, Mock(), False, "8h"
            window.width_control = Mock(set_value=Mock(side_effect=lambda width: setattr(window, "column_width", width)))
            window.save_width()
            window.reset_width()
            window.change_copy_kind("name")
            self.assertEqual(asb.read_layout(path)["muteFor"], "8h")
            # A failed save keeps the old choice and shows the error.
            window.set_notice, window.sync_row_panel, window.focus_widgets = Mock(), Mock(), {}
            with patch.dict(SCOPE, {"write_layout": Mock(side_effect=OSError("Save failed"))}):
                window.change_mute_for("1d")
            self.assertEqual(window.mute_for, "8h")
            window.layout_error.set_label.assert_called_with("Save failed")
            window.set_notice.assert_called_once_with("Save failed", temporary=True)
            window.change_mute_for("1d")
            self.assertEqual((window.mute_for, asb.read_layout(path)["muteFor"]), ("1d", "1d"))
            window.sync_row_panel.assert_called_once_with()

    def test_card_copy_name_is_whole_collapsed_and_independent_of_references(self):
        title = "Review " + "the long session title " * 12
        for extra in ({}, {"remote": True}, {"surface": "cli"}):
            for text in ("Plan the garden", title, "  Plan\t the\n garden  "):
                with self.subTest(extra=extra, title=text):
                    self.assertEqual(asb.card_copy({"title": text, **extra}, "name"),
                                     (" ".join(text.split()), None, "name"))
            for text in ("", " \n\t", "Untitled session", "Untitled remote session"):
                self.assertEqual(asb.card_copy({"title": text, **extra}, "name"),
                                 (None, "This session has no name.", "name"))
        self.assertEqual(asb.COPY_KINDS, ("absolute", "name"))
        for kind in asb.COPY_KINDS:
            self.assertEqual(asb.validate_copy_kind(kind), kind)

    def test_card_copy_kind_rule_for_local_remote_and_missing_values(self):
        full = "asb:1/0123456789abcdef/codex/" + "f" * 32 + "/codex:123e4567-e89b-12d3-a456-426614174000"
        compact = "asb:0123/abcdefgh"
        app_id = "123e4567-e89b-12d3-a456-426614174000"
        local = {"title": "Chat", "externalId": app_id, "reference": full, "compactReference": compact}
        for row, expected in ((local, compact), ({**local, "remote": True}, compact), ({**local, "compactReference": None}, full),
                              ({**local, "reference": None, "compactReference": None}, None)):
            reason = None if expected else "ASB cannot make a full reference for this session."
            self.assertEqual(asb.card_copy(row), (expected, reason, "absolute"))
            self.assertEqual(asb.card_copy(row, "absolute"), (expected, reason, "absolute"))
            self.assertEqual(asb.card_copy(row, "name"), ("Chat", None, "name"))
        del local["externalId"]
        self.assertEqual(asb.card_copy(local), (compact, None, "absolute"))
        self.assertEqual(asb.card_copy(local, "name"), ("Chat", None, "name"))

    def test_limit_rows_keeps_the_first_rows_and_one_more_row(self):
        rows = [{"id": f"r{index}", "updatedAtMs": 1000 - index if index != 7 else 5000, "canOpen": True} for index in range(10)]
        before = copy.deepcopy(rows)
        for limit, show_all in ((10, False), (12, False), (0, False), (3, True)):
            self.assertIs(asb.limit_rows(rows, limit, show_all), rows)
        limited = asb.limit_rows(rows, 4)
        self.assertEqual([row["id"] for row in limited], ["r0", "r1", "r2", "r3", asb.MORE_ID])
        self.assertEqual(limited[-1], {"id": "asb:more", "provider": "", "providerLabel": "", "title": "More sessions",
                                       "state": "idle", "canOpen": False, "updatedAtMs": 5000, "asbMore": 6, "asbLimit": 4,
                                       "asbFirst": "r4"})
        self.assertEqual(asb.limit_rows(rows, 9)[-1]["asbMore"], 1)
        self.assertEqual(rows, before)
        self.assertEqual((asb.DEFAULT_CARD_LIMIT, [value for value, _title in asb.CARD_LIMITS]), (100, [50, 100, 200, 500, 0]))
        bounds = {row["id"]: (0, 22 * index, 240, 22) for index, row in enumerate(limited)}
        self.assertNotIn(asb.MORE_ID, asb.number_key_rows(limited, bounds, (600, 600)))
        self.assertEqual(asb.number_key_rows(limited, bounds, (600, 600)), ["r0", "r1", "r2", "r3"])

    def test_filtered_rows_keeps_the_first_row_of_each_id(self):
        # One card for each ID: a card twice in one column makes GTK list it twice, with no warning.
        board = {"threads": [
            {"id": "a", "title": "first copy", "state": "idle", "updatedAtMs": 10},
            {"id": "b", "title": "other", "state": "idle", "updatedAtMs": 20},
            {"id": "a", "title": "second copy", "state": "idle", "pending": True, "updatedAtMs": 30},
            {"id": "c", "title": "archived copy", "state": "idle", "archived": True, "updatedAtMs": 40},
            {"id": "c", "title": "shown copy", "state": "idle", "updatedAtMs": 5}]}
        self.assertEqual([(row["id"], row["title"]) for row in asb.filtered_rows(board)],
                         [("b", "other"), ("a", "first copy"), ("c", "shown copy")])
        # The first row that the filters keep wins, also with the archive filter and a search.
        self.assertEqual([(row["id"], row["title"]) for row in asb.filtered_rows(board, archived=True)],
                         [("c", "archived copy"), ("b", "other"), ("a", "first copy")])
        self.assertEqual([(row["id"], row["title"]) for row in asb.filtered_rows(board, query="copy")],
                         [("a", "first copy"), ("c", "shown copy")])
        self.assertEqual([row["title"] for row in asb.limit_rows(asb.filtered_rows(board), 2)], ["other", "first copy", "More sessions"])

    def test_filtered_rows_sorts_a_muted_row_with_idle_rows_at_its_mute_time(self):
        now = 1_800_000_000_000
        minute = 60_000
        def board(muted_at):
            return {"threads": [
                {"id": "i", "state": "idle", "updatedAtMs": now - 5 * minute},
                {"id": "m", "state": "waiting", "pending": False, "muted": True, "updatedAtMs": now - 60 * minute, "mutedAtMs": muted_at},
                {"id": "w", "state": "working", "updatedAtMs": now},
                {"id": "p", "state": "idle", "pending": True, "updatedAtMs": now - 10 * minute}]}
        self.assertEqual([row["id"] for row in asb.filtered_rows(board(now))], ["p", "w", "m", "i"])
        self.assertEqual([row["id"] for row in asb.filtered_rows(board(0))], ["p", "w", "i", "m"])

    def test_filtered_rows_sorts_pending_rows_by_mark_then_newest_first(self):
        now = 1_800_000_000_000
        minute = 60_000
        def pending(identity, age, **fields):
            return {"id": identity, "state": "idle", "pending": True, "updatedAtMs": now - age * minute, **fields}
        threads = [
            {"id": "pin", "state": "idle", "pinned": True, "pinIndex": 0, "updatedAtMs": now - 90 * minute},
            pending("question-1", 1, questionAttention=True),
            pending("permission-2", 2, state="waiting", actionRequired=True, actionAttention=True),
            *(pending(f"dot-{age}", age, unread=True) for age in range(3, 11)),
            pending("alert-25", 25, unread=True, alert=True),
            pending("permission-20", 20, state="waiting", actionRequired=True),
            pending("working-question", 0, state="working", questionAttention=True, workingSinceMs=now - 30 * minute),
            pending("working-plain", 0, state="working", workingSinceMs=now - 5 * minute)]
        random.Random(7).shuffle(threads)
        self.assertEqual([row["id"] for row in asb.filtered_rows({"threads": threads})],
                         ["pin", "working-question", "question-1", "permission-2", "permission-20", "alert-25",
                          *(f"dot-{age}" for age in range(3, 11)), "working-plain"])

    def test_filtered_rows_sorts_a_muted_row_with_a_new_question_with_the_pending_rows(self):
        now = 1_800_000_000_000
        minute = 60_000
        q = {"id": "q", "state": "waiting", "pending": True, "questionAttention": True, "muted": True,
             "mutedAtMs": now - 30 * minute, "updatedAtMs": now - 5 * minute}
        board = {"threads": [
            {"id": "p", "state": "idle", "pending": True, "updatedAtMs": now - 10 * minute},
            q,
            {"id": "w", "state": "working", "updatedAtMs": now},
            {"id": "i", "state": "idle", "updatedAtMs": now - minute}]}
        self.assertEqual([row["id"] for row in asb.filtered_rows(board)], ["q", "p", "w", "i"])
        self.assertEqual(asb.attention_indicator(q), "question")

    def test_persistent_unread_missing_or_invalid_is_on_and_saved_false_stays_off(self):
        window = object.__new__(Window)
        window.unread_setting_loading, window.syncing_unread_setting = False, False
        window.persistent_unread = Mock()
        for value, expected in ((None, True), (0, True), ("false", True), (True, True), (False, False)):
            window.sync_unread_setting(value)
            window.persistent_unread.set_active.assert_called_with(expected)
        self.assertFalse(window.syncing_unread_setting)

    def test_filter_profiles_builds_machine_app_profile_model(self):
        dashboard = {
            "providers": [
                {"id": "codex-1", "label": "Work", "provider": "codex", "color": "#112233", "status": "ok"},
                {"id": "claude-1", "label": "Main", "provider": "claude-desktop-code", "color": "#445566", "status": "ok"},
                {"id": "asb-sources", "label": "Sources", "status": "warning"},
            ],
            "threads": [
                {"id": "local", "provider": "codex", "sourceId": "codex-1", "machineId": "aaaaaaaaaaaaaaaa", "state": "idle"},
                {"id": "r1", "provider": "codex", "sourceId": "codex-r", "remote": True, "machineId": "bbbbbbbbbbbbbbbb",
                 "machineName": "studio", "sourceLabel": "Studio Codex", "sourceColor": "#778899", "sourceNumber": 1, "state": "idle"},
                {"id": "r2", "provider": "claude-desktop-code", "sourceId": "claude-r", "remote": True, "machineId": "bbbbbbbbbbbbbbbb",
                 "machineName": "studio", "sourceLabel": "Studio Claude", "sourceNumber": 2, "state": "idle"},
            ],
        }
        model = asb.filter_profiles(dashboard)
        self.assertEqual(len(model), 2)
        local, remote = model
        self.assertEqual(local["machine"], "")
        self.assertEqual(local["machineName"], "This machine")
        self.assertEqual([(app["provider"], [p["key"] for p in app["profiles"]]) for app in local["apps"]],
                         [("codex", ["|codex-1"]), ("claude-desktop-code", ["|claude-1"])])
        self.assertEqual(local["apps"][0]["profiles"][0]["color"], "#112233")
        self.assertEqual(remote["machine"], "bbbbbbbbbbbbbbbb")
        self.assertEqual(remote["machineName"], "studio")
        self.assertEqual([app["provider"] for app in remote["apps"]], ["codex", "claude-desktop-code"])
        self.assertEqual(remote["apps"][0]["profiles"][0]["key"], "bbbbbbbbbbbbbbbb|codex-r")
        self.assertEqual(remote["apps"][0]["profiles"][0]["label"], "Studio Codex")
        self.assertEqual(remote["apps"][0]["profiles"][0]["color"], "#778899")
        self.assertEqual(asb.row_profile_key({"remote": True, "machineId": "bbbbbbbbbbbbbbbb", "sourceId": "codex-r"}),
                         "bbbbbbbbbbbbbbbb|codex-r")
        self.assertEqual(asb.row_profile_key({"remote": False, "machineId": "aaaaaaaaaaaaaaaa", "sourceId": "codex-1"}), "|codex-1")
        self.assertEqual(asb.row_profile_key({"provider": "opencode"}), "|opencode")
        # A single-profile app is one row; a multi-profile app is a header plus indented rows.
        multi = {"providers": [
            {"id": "a", "label": "A", "provider": "codex", "color": "#111111", "status": "ok"},
            {"id": "b", "label": "B", "provider": "codex", "color": "#222222", "status": "ok"},
            {"id": "c", "label": "C", "provider": "opencode", "color": "", "status": "ok"},
        ], "threads": []}
        apps = asb.filter_profiles(multi)[0]["apps"]
        self.assertEqual([(app["provider"], len(app["profiles"])) for app in apps], [("codex", 2), ("opencode", 1)])

    def test_filtered_rows_uses_profile_groups_and_empty_states_as_all(self):
        board = {"threads": [
            {"id": "w", "provider": "codex", "sourceId": "c1", "state": "working", "pending": True},
            {"id": "i", "provider": "codex", "sourceId": "c1", "state": "idle"},
            {"id": "u", "provider": "claude-desktop-code", "sourceId": "k1", "state": "working", "unread": True},
            {"id": "r", "provider": "codex", "sourceId": "c2", "remote": True, "machineId": "m1", "state": "idle"},
        ]}
        self.assertEqual({row["id"] for row in asb.filtered_rows(board)}, {"w", "i", "u", "r"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, state=set())}, {"w", "i", "u", "r"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, profiles={"|c1"})}, {"w", "i"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, profiles={"|c1", "|k1"})}, {"w", "i", "u"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, profiles={"m1|c2"})}, {"r"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, profiles={"|c1"}, state="idle")}, {"i"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, pending_only=True)}, {"w"})
        self.assertEqual({row["id"] for row in asb.filtered_rows(board, pending_only=True, state={"working"})}, {"w", "u"})

    def test_filtered_rows_sorts_a_read_waiting_row_with_the_idle_rows(self):
        board = {"threads": [
            {"id": "done", "state": "idle", "pending": True, "updatedAtMs": 500},
            {"id": "asks", "state": "waiting", "pending": True, "questionAttention": True, "updatedAtMs": 400},
            {"id": "approve", "state": "waiting", "pending": True, "actionRequired": True, "updatedAtMs": 300},
            {"id": "work", "state": "working", "workingSinceMs": 100, "updatedAtMs": 900},
            {"id": "read", "state": "waiting", "pending": False, "updatedAtMs": 800},
            {"id": "old", "state": "idle", "pending": False, "updatedAtMs": 200},
        ]}
        self.assertEqual([row["id"] for row in asb.filtered_rows(board)], ["asks", "approve", "done", "work", "read", "old"])

    def test_combined_states_and_asb_pin_order(self):
        board = copy.deepcopy(FIXTURE)
        selected = asb.filtered_rows(board, state={"working", "idle"})
        self.assertEqual([row["id"] for row in selected], ["second", "first"])
        self.assertEqual([row["id"] for row in asb.filtered_rows(board, state=set())],
                         ["claude:local_mock", "second", "first", "unknown"])
        self.assertEqual([row["id"] for row in asb.filtered_rows(board, state={"working", "idle"}, pending_only=True)], ["second"])
        board["threads"][0].update(pinned=True, pinIndex=1)
        board["threads"][2].update(pinned=True, pinIndex=0)
        self.assertEqual([row["id"] for row in asb.filtered_rows(board)], ["unknown", "first", "claude:local_mock", "second"])
        self.assertEqual([row["id"] for row in asb.filtered_rows(board, "cx:", state={"working", "idle"})], ["first", "second"])

    def test_theme_validation_atomic_save_and_reset(self):
        with TemporaryDirectory(prefix="asb-theme-test-") as directory:
            path = Path(directory) / "asb" / "theme.json"
            self.assertIsNone(asb.read_theme(path))
            asb.write_theme(path, CUSTOM)
            self.assertEqual(asb.read_theme(path), CUSTOM)
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            before = path.read_bytes()
            for invalid in ({**CUSTOM, "text": "#222222"}, {**CUSTOM, "background": "#ffffff"},
                            {**CUSTOM, "accent": "red"}, {**CUSTOM, "extra": "#ffffff"},
                            {**CUSTOM, "muted": "#222222"}, {**CUSTOM, "divider": "#12345"}):
                with self.assertRaises(ValueError):
                    asb.write_theme(path, invalid)
                self.assertEqual(path.read_bytes(), before)
            low_highlight_contrast = {**CUSTOM, "text": "#888888", "accent": "#888888", "muted": "#888888"}
            self.assertGreaterEqual(asb.contrast("#888888", "#171c22"), 4.5)
            self.assertEqual(asb.highlight_color(low_highlight_contrast), "#282c31")
            with self.assertRaisesRegex(ValueError, "highlight"):
                asb.write_theme(path, low_highlight_contrast)
            self.assertEqual(path.read_bytes(), before)
            for key in ("text", "accent", "muted"):
                self.assertGreaterEqual(asb.contrast(CUSTOM[key], asb.highlight_color(CUSTOM)), 4.5)
            self.assertEqual(list(path.parent.iterdir()), [path])
            asb.write_theme(path)
            self.assertIsNone(asb.read_theme(path))

    def test_palette_payload_for_gnome_and_custom_colors(self):
        native = {"background": "#242424", "text": "#ffffff", "accent": "#78aeed", "muted": "#c8c8c8", "divider": "#5b5b5b"}
        self.assertEqual(asb.palette_payload(None, native, "#8ff0a4", "#f8e45c"),
                         {"mode": "gnome", "colors": {**native, "success": "#8ff0a4", "warning": "#f8e45c"}})
        self.assertEqual(asb.palette_payload(None, native)["colors"],
                         {**native, "success": "#78aeed", "warning": "#78aeed"})
        self.assertEqual(asb.palette_payload(CUSTOM, native, "#8ff0a4", "#f8e45c"),
                         {"mode": "custom", "colors": {**CUSTOM, "success": CUSTOM["accent"], "warning": CUSTOM["accent"]}})

    def test_palette_publish_sends_changes_once_and_retries_after_failure(self):
        import io
        window = object.__new__(Window)
        window.base, window.closed, window.hover_colors = "http://127.0.0.1:1", False, dict(CUSTOM)
        window.palette_sent = window.palette_wanted = None
        window.palette_sending = False
        sends = []
        with patch.dict(SCOPE, {"GLib": SimpleNamespace(idle_add=Mock()), "request_async": lambda base, route, callback, dispatch, method, body:
                                sends.append((route, method, body, callback))}):
            window.publish_palette()
            window.publish_palette()
            self.assertEqual([(route, method) for route, method, *_ in sends], [("/api/palette", "POST")])
            window.hover_colors = {**CUSTOM, "accent": "#ffffff"}
            window.publish_palette()
            with patch("sys.stderr", io.StringIO()) as stderr:
                sends[0][3](None, "Cannot change this session.")
            self.assertIn("palette", stderr.getvalue())
            self.assertEqual(len(sends), 1)
            window.publish_palette()
            self.assertEqual(sends[1][2]["colors"]["accent"], "#ffffff")
            sends[1][3]({"changed": True}, None)
            window.publish_palette()
            self.assertEqual(len(sends), 2)
        token = "cd" * 32
        transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"changed": false}')))
        with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": token}):
            self.assertEqual(asb.request_json("http://127.0.0.1:1", "/api/palette", "POST", sends[1][2]), {"changed": False})
        request = transport.open.call_args.args[0]
        self.assertEqual(request.get_header("X-asb-source-token"), token)
        self.assertEqual(request.get_header("Origin"), "http://127.0.0.1:1")

    def test_local_url_and_unfocused_refresh(self):
        self.assertEqual(asb.local_base_url("http://127.0.0.1:4629/"), "http://127.0.0.1:4629")
        for value in ["https://example.com", "http://localhost:4629", "http://127.0.0.1:4629/api", "http://u:p@127.0.0.1:4629"]:
            with self.assertRaises(ValueError):
                asb.local_base_url(value)
        calls = []
        sidebar = object.__new__(Window)
        sidebar.closed, sidebar.preferences_window, sidebar.events = False, None, SimpleNamespace(connected=False)
        sidebar.refresh, sidebar.report_ui = lambda: calls.append(True), Mock()
        self.assertTrue(asb.SwitchboardWindow.tick(sidebar))
        self.assertEqual(calls, [True])
        sidebar.closed = True
        self.assertFalse(asb.SwitchboardWindow.tick(sidebar))
        self.assertEqual(calls, [True])

    def test_the_event_stream_names_its_ui_client_and_reads_whether_the_engine_holds_it(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        paths, end = [], threading.Event()

        class Engine(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                paths.append(self.path)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.end_headers()
                self.wfile.write(b'\nevent: connected\ndata: {"version":0,"reason":"connected","sources":{},"uiClient":true}\n\n')
                self.wfile.flush()
                end.wait(5)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Engine)
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 1)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.addCleanup(end.set)
        client = "123e4567-e89b-12d3-a456-426614174000"
        class Board:
            ui_client_id = client
            connections = 0

            def source_changed(self):
                self.connections += 1
        board = Board()
        stream = SCOPE["EventStream"](f"http://127.0.0.1:{server.server_port}", board.source_changed, lambda callback, *args: callback(*args),
                                      on_connected=board.source_changed, ui_client=client)
        self.addCleanup(stream.close)
        deadline = time.monotonic() + 5
        while not stream.connected and time.monotonic() < deadline:
            time.sleep(.01)
        self.assertEqual((paths, stream.connected, stream.holds_ui, stream.connections, board.connections, stream.list_events),
                         ([f"/api/events?ui={client}"], True, True, 1, 1, False))
        end.set()
        deadline = time.monotonic() + 5
        while stream.connected and time.monotonic() < deadline:
            time.sleep(.01)
        self.assertEqual((stream.connected, stream.holds_ui), (False, False))
        plain = SCOPE["EventStream"]("http://127.0.0.1:1", Mock(), Mock())
        plain.close()
        self.assertEqual(plain.path, "/api/events")

    def test_tick_reads_the_list_unless_the_connected_stream_sends_every_list_change(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        end = threading.Event()

        class Engine(BaseHTTPRequestHandler):
            def log_message(self, *_args):
                pass

            def do_GET(self):
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.end_headers()
                self.wfile.write(b'\nevent: connected\ndata: {"version":0,"reason":"connected","sources":{},"listEvents":true}\n\n')
                self.wfile.flush()
                end.wait(5)
        server = ThreadingHTTPServer(("127.0.0.1", 0), Engine)
        worker = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
        worker.start()
        self.addCleanup(worker.join, 1)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.addCleanup(end.set)
        connects = []
        stream = SCOPE["EventStream"](f"http://127.0.0.1:{server.server_port}", Mock(), lambda callback, *args: callback(*args),
                                      None, lambda: connects.append(True))
        self.addCleanup(stream.close)
        window = object.__new__(Window)
        window.closed, window.events, window.preferences_window, window.refresh, window.report_ui = False, stream, None, Mock(), Mock()
        deadline = time.monotonic() + 5
        while not stream.connected and time.monotonic() < deadline:
            time.sleep(.01)
        self.assertEqual((stream.connected, stream.list_events, connects), (True, True, [True]))
        self.assertTrue(asb.SwitchboardWindow.tick(window))
        window.refresh.assert_not_called()
        window.report_ui.assert_called_once_with()
        end.set()
        deadline = time.monotonic() + 5
        while stream.connected and time.monotonic() < deadline:
            time.sleep(.01)
        self.assertEqual((stream.connected, stream.list_events), (False, False))
        self.assertTrue(asb.SwitchboardWindow.tick(window))
        window.refresh.assert_called_once_with()
        # A desktop server or an older engine can have a connected stream but no timer-scan events: keep the poll.
        window.events = SimpleNamespace(connected=True, list_events=False)
        self.assertTrue(asb.SwitchboardWindow.tick(window))
        self.assertEqual(window.refresh.call_count, 2)

class MessageChecks(unittest.TestCase):
    def test_new_messages_first_seen_age_visibility_pairs_and_cap(self):
        select = asb.new_messages
        now = 1_000_000
        visible = {"a": 1, "b": 1, "c": 1}
        message = lambda source, target, at=now - 1000: {"from": source, "to": target, "atMs": at}
        play, seen = select([message("a", "b")], None, visible, now, 6)
        self.assertEqual((play, seen), ([], {("a", "b", now - 1000)}))
        play, seen = select([message("a", "b"), message("b", "a", now - 500)], seen, visible, now, 6)
        self.assertEqual(play, [("b", "a", now - 500)])
        self.assertEqual(seen, {("a", "b", now - 1000), ("b", "a", now - 500)})
        play, seen = select([message("b", "a", now - 500)], seen, visible, now, 6)
        self.assertEqual((play, seen), ([], {("b", "a", now - 500)}))
        play, _seen = select([message("a", "c", now - 30_000), message("a", "b", now - 30_001)], set(), visible, now, 6)
        self.assertEqual(play, [("a", "c", now - 30_000)])
        play, seen = select([message("a", "hidden"), message("hidden", "a"), message("a", "a")], set(), visible, now, 6)
        self.assertEqual((play, len(seen)), ([], 3))
        play, _seen = select([message("a", "b", now - 3), message("a", "b", now - 2), message("b", "a", now - 1)], set(), visible, now, 6)
        self.assertEqual(play, [("a", "b", now - 3), ("b", "a", now - 1)])
        many = {str(index): 1 for index in range(9)}
        messages = [message(str(index), str(index + 1)) for index in range(8)]
        play, seen = select(messages, set(), many, now, 6)
        self.assertEqual((len(play), len(seen)), (6, 8))
        play, seen = select(messages, set(), many, now, 2)
        self.assertEqual((len(play), len(seen)), (2, 8))
        play, seen = select([None, {"from": "a"}, {"from": "a", "to": "b", "atMs": "1"}], set(), visible, now, 6)
        self.assertEqual((play, seen), ([], set()))
        self.assertEqual(select(None, set(), visible, now, 6), ([], set()))

class PetChecks(unittest.TestCase):
    PETS = asb.load_pets()

    SAME = ((100, 80, 140), (420, 80, 140))
    OTHER = ((100, 80, 140), (420, 150, 208))

    @staticmethod
    def phase(plan, name):
        return next(phase for phase in plan["phases"] if phase[0] == name)

    def test_broken_pets_files_are_refused(self):
        data = json.loads(asb.PET_FILE.read_text())
        def variant(change):
            value = copy.deepcopy(data)
            change(value)
            return json.dumps(value)
        def grid(value):
            return value["pets"]["pigeon"]["frames"]["walk1"]["grid"]
        cases = {
            "invalid JSON": "{\"version\": 1,",
            "version 2": variant(lambda value: value.update(version=2)),
            "a missing frame": variant(lambda value: value["pets"]["cat"]["frames"].pop("air2")),
            "a short grid row": variant(lambda value: grid(value).__setitem__(3, grid(value)[3][:-1])),
            "an unknown grid key": variant(lambda value: grid(value).__setitem__(0, "Z" + grid(value)[0][1:])),
        }
        for reason, text in cases.items():
            with self.subTest(reason), TemporaryDirectory(prefix="asb-pets-") as directory:
                path = Path(directory) / "pets.json"
                path.write_text(text)
                with self.assertRaisesRegex(ValueError, "^The pets file is not valid: "):
                    asb.load_pets(path)

class SignalHelperChecks(unittest.TestCase):
    def run_helper(self, glib_unix=None, version_error=None):
        """Run the helper with a fake gi, GLib, and GLibUnix. A runner can have no PyGObject, so nothing real loads."""
        import builtins
        original_import = builtins.__import__
        imported = []
        def fake_import(name, *args, **kwargs):
            if name != "gi.repository":
                return original_import(name, *args, **kwargs)
            imported.append(name)
            if isinstance(glib_unix, Exception):
                raise glib_unix
            return SimpleNamespace(GLibUnix=glib_unix)
        gi = SimpleNamespace(require_version=Mock(side_effect=version_error))
        glib, callback = SimpleNamespace(unix_signal_add=Mock(return_value=1)), Mock()
        with patch.dict(SCOPE, {"gi": gi, "GLib": glib}), patch("builtins.__import__", side_effect=fake_import):
            result = SCOPE["unix_signal_add"](0, 15, callback)
        return result, gi, glib, callback, imported

    def test_uses_glibunix_signal_add_when_it_exists(self):
        unix = SimpleNamespace(signal_add=Mock(return_value=7), signal_add_full=Mock())
        result, gi, glib, callback, imported = self.run_helper(unix)
        self.assertEqual(result, 7)
        unix.signal_add.assert_called_once_with(0, 15, callback)
        unix.signal_add_full.assert_not_called()
        glib.unix_signal_add.assert_not_called()
        gi.require_version.assert_called_once_with("GLibUnix", "2.0")

    def test_uses_glib_unix_signal_add_when_glibunix_has_only_signal_add_full(self):
        # GLib 2.84 with PyGObject 3.50 (Debian 13): GLibUnix imports, but it has no signal_add.
        unix = SimpleNamespace(signal_add_full=Mock())
        result, _gi, glib, callback, imported = self.run_helper(unix)
        self.assertEqual(result, 1)
        glib.unix_signal_add.assert_called_once_with(0, 15, callback)
        unix.signal_add_full.assert_not_called()
        self.assertEqual(imported, ["gi.repository"])

    def test_uses_glib_unix_signal_add_when_the_glibunix_import_fails(self):
        result, _gi, glib, callback, imported = self.run_helper(ImportError("cannot import name 'GLibUnix'"))
        self.assertEqual(result, 1)
        glib.unix_signal_add.assert_called_once_with(0, 15, callback)
        self.assertEqual(imported, ["gi.repository"])

    def test_uses_glib_unix_signal_add_when_glibunix_is_not_available(self):
        # GLib before 2.80 (AlmaLinux 9): require_version raises ValueError, and the import is not tried.
        result, gi, glib, callback, imported = self.run_helper(version_error=ValueError("Namespace GLibUnix not available"))
        self.assertEqual(result, 1)
        glib.unix_signal_add.assert_called_once_with(0, 15, callback)
        gi.require_version.assert_called_once_with("GLibUnix", "2.0")
        self.assertEqual(imported, [])


class FirstCardTimingChecks(unittest.TestCase):
    def setUp(self):
        # /proc/self/stat: the fields after the command name; the process start is field 22 (index 19 there).
        self.stat = "1 (python) S " + " ".join(["0"] * 18 + ["12345", "0", "0"])
        self.boottime = 7
        self.boot_ns = 20_000_000_000_000
        self.monotonic_ns = 1_500_000_000
        self.clock = SimpleNamespace(CLOCK_BOOTTIME=self.boottime,
                                     clock_gettime_ns=Mock(return_value=self.boot_ns),
                                     monotonic_ns=Mock(return_value=self.monotonic_ns))

    def linux(self, stat=None):
        # The real sys module stays (the line goes to its stderr); only platform and the read helpers change.
        return patch.dict(SCOPE, {"os": SimpleNamespace(sysconf=lambda _name: 100),
                                  "Path": Mock(return_value=SimpleNamespace(read_text=lambda: self.stat if stat is None else stat)),
                                  "time": self.clock})

    def test_linux_start_uses_the_boot_time_clock(self):
        with self.linux(), patch.object(SCOPE["sys"], "platform", "linux"):
            start, now = SCOPE["first_cards_clock_pair"]()
        self.assertEqual(start, 12345 * 10_000_000)
        self.assertEqual(now(), self.boot_ns)
        self.clock.clock_gettime_ns.assert_called_once_with(self.boottime)

    def test_bad_proc_read_falls_back_to_the_monotonic_pair(self):
        for system in ("linux", "win32"):
            with self.subTest(system=system), self.linux("broken"), \
                    patch.object(SCOPE["sys"], "platform", system):
                start, now = SCOPE["first_cards_clock_pair"]()
                self.assertEqual(start, SCOPE["BOARD_START_NS"])
                self.assertEqual(now(), self.monotonic_ns)

    def test_a_second_board_window_adds_no_first_cards_callback(self):
        with patch.dict(SCOPE, {"FIRST_CARDS_WATCH": {"added": False}}):
            first = SimpleNamespace(add_tick_callback=Mock(), first_cards_frame=Mock())
            second = SimpleNamespace(add_tick_callback=Mock(), first_cards_frame=Mock())
            self.assertTrue(SCOPE["add_first_cards_watch"](first))
            self.assertFalse(SCOPE["add_first_cards_watch"](second))
        first.add_tick_callback.assert_called_once_with(first.first_cards_frame)
        second.add_tick_callback.assert_not_called()


class MachinesDialogChecks(unittest.TestCase):
    def editor(self):
        editor = object.__new__(SCOPE["MachinesEditor"])
        editor.preferences, editor.owner, editor.dialog = SimpleNamespace(closed=False), SimpleNamespace(closed=False), None
        editor.active, editor.loaded, editor.loading, editor.closed = True, True, False, False
        editor.generation, editor.poll_loading, editor.poll_timer = 0, False, None
        editor.bridge, editor.bridge_loading = None, False
        editor.close_invite = Mock()
        return editor

    @staticmethod
    def emit(dialog, name, *args):
        for connected in dialog.connect.call_args_list:
            if connected.args[0] == name:
                connected.args[1](dialog, *args)

    def alert(self, editor, adw):
        clicked = Mock()
        with patch.dict(SCOPE, {"Adw": adw}):
            editor.alert("Remove studio?", "The group keeps the others.", "remove", clicked)
        return clicked

    def adw(self, kind, dialog):
        return SimpleNamespace(**{kind: Mock(return_value=dialog)}, ResponseAppearance=SimpleNamespace(DESTRUCTIVE="destructive"))

    def check_responses(self, dialog):
        self.assertEqual(dialog.add_response.call_args_list, [call("cancel", "Cancel"), call("remove", "Remove")])
        dialog.set_response_appearance.assert_called_once_with("remove", "destructive")
        dialog.set_default_response.assert_called_once_with("cancel")
        dialog.set_close_response.assert_called_once_with("cancel")

    def test_alert_uses_adw_alert_dialog_when_libadwaita_has_it(self):
        editor, dialog = self.editor(), Mock()
        adw = self.adw("AlertDialog", dialog)
        adw.MessageDialog = Mock()
        clicked = self.alert(editor, adw)
        adw.AlertDialog.assert_called_once_with(heading="Remove studio?", body="The group keeps the others.")
        adw.MessageDialog.assert_not_called()
        self.check_responses(dialog)
        dialog.present.assert_called_once_with(editor.preferences)
        self.assertIs(editor.dialog, dialog)
        self.assertEqual([item.args[0] for item in dialog.connect.call_args_list], ["response", "closed"])
        self.emit(dialog, "response", "cancel")
        clicked.assert_not_called()
        self.emit(dialog, "response", "remove")
        clicked.assert_called_once_with()
        self.assertIs(editor.dialog, dialog)
        # A dialog that closes late does not clear a newer dialog.
        newer = Mock()
        editor.dialog = newer
        self.emit(dialog, "closed")
        self.assertIs(editor.dialog, newer)
        editor.dialog = dialog
        self.emit(dialog, "closed")
        self.assertIsNone(editor.dialog)

    def test_alert_uses_adw_message_dialog_without_adw_alert_dialog(self):
        # Libadwaita 1.4: Adw.AlertDialog (1.5) does not exist.
        editor, dialog = self.editor(), Mock()
        adw = self.adw("MessageDialog", dialog)
        clicked = self.alert(editor, adw)
        adw.MessageDialog.assert_called_once_with(transient_for=editor.preferences, modal=True, heading="Remove studio?",
                                                  body="The group keeps the others.")
        self.check_responses(dialog)
        dialog.present.assert_called_once_with()
        self.assertIs(editor.dialog, dialog)
        # The dialog has no closed signal: its two response handlers act on a response, and the dialog closes itself.
        self.assertEqual([item.args[0] for item in dialog.connect.call_args_list], ["response", "response"])
        self.emit(dialog, "response", "remove")
        clicked.assert_called_once_with()
        self.assertIsNone(editor.dialog)
        # A cancel clicks nothing, and a response of an old dialog does not clear a newer dialog.
        clicked.reset_mock()
        editor.dialog = dialog
        self.emit(dialog, "response", "cancel")
        clicked.assert_not_called()
        self.assertIsNone(editor.dialog)
        newer = Mock()
        editor.dialog = newer
        self.emit(dialog, "response", "cancel")
        self.assertIs(editor.dialog, newer)

class BridgeHelperChecks(unittest.TestCase):
    def test_state_lines_details_actions_cover_every_state_and_unknown_values(self):
        details = {"ready": None, "update": "Update, then restart Codex.",
            "hooks": "In Codex, open Plugins > ASB Bridge, trust both hooks, and restart Codex.",
            "off": "In Codex, open Plugins > ASB Bridge and turn it on.",
            "nobun": "Codex cannot start or resume tasks. Make Bun visible to desktop apps, then restart Codex.",
            "missing": "Install it to let your agents send messages to each other. The board works without it.",
            "conflict": "Run asb bridge status in a terminal to see what is in the way.",
            "old-app": "ASB Bridge needs OpenCode 2.1.2 or later. Update OpenCode.",
            "unknown": "ASB cannot find the Claude folder of this profile."}
        for state in (*asb.BRIDGE_STATES, "future-state"):
            for version in (None, "", "0.8.0", 123):
                for live in (None, 0, 2, -1, True, "2"):
                    with self.subTest(state=state, version=version, live=live):
                        app = {"state": state, "provider": "codex", "version": version, "live": live}
                        text = asb.BRIDGE_STATES.get(state, asb.BRIDGE_STATES["unknown"])[0]
                        if state in ("ready", "update") and version == "0.8.0":
                            text += " · 0.8.0"
                        if type(live) is int and live > 0:
                            text += " · 2 live"
                        self.assertEqual(asb.bridge_state_line(app), text)
                        self.assertEqual(asb.bridge_detail(app), details.get(state, details["unknown"]))
                        for allowed in (False, True):
                            self.assertEqual(asb.bridge_action({**app, "canInstall": allowed}),
                                {"missing": "Install", "update": "Update"}.get(state) if allowed else None)
        for provider, detail in (("claude-desktop-code", "Update. New Claude sessions use it."),
                                 ("opencode", "Update, then restart OpenCode.")):
            self.assertEqual(asb.bridge_detail({"state": "update", "provider": provider}), detail)

    def test_bridge_validation_rejects_bad_shapes_and_self_uses_first_match(self):
        app = {"sourceId": "a", "label": "Codex", "state": "ready"}
        machine = {"name": "atlas", "isSelf": True, "state": "ok", "apps": [app]}
        data = {"api": 1, "machines": [machine]}
        self.assertTrue(asb.bridge_valid(data))
        for value in (None, [], {}, {"api": 1}, {"api": True, "machines": []}, {"api": 2, "machines": []},
                      {"api": 1, "machines": {}}, {"api": 1, "machines": [None]}):
            with self.subTest(value=value):
                self.assertFalse(asb.bridge_valid(value))
        for field, value in (("name", None), ("name", 1), ("isSelf", 1), ("state", None), ("apps", None), ("apps", [None])):
            self.assertFalse(asb.bridge_valid({**data, "machines": [{**machine, field: value}]}))
        for field in ("sourceId", "label", "state"):
            for value in (None, 1, False, []):
                self.assertFalse(asb.bridge_valid({**data, "machines": [{**machine, "apps": [{**app, field: value}]}]}))
        self.assertEqual(asb.bridge_self_apps({"api": 1, "machines": [{**machine, "isSelf": False}, machine,
            {**machine, "apps": [{**app, "sourceId": "later"}]}]}), {"a": app})
        self.assertEqual(asb.bridge_self_apps({"api": 1, "machines": []}), {})

    def test_machine_outdated_only_for_older_asb_or_bridge_update(self):
        own = {"isSelf": True, "asbVersion": "1.15.0", "asbBuild": "a" * 40, "asbBuildAtMs": 2000}
        for change, outdated in (({}, False), ({"asbVersion": "1.14.0"}, True),
                ({"asbBuild": "b" * 40, "asbBuildAtMs": 1000}, True),
                ({"asbVersion": "1.16.0"}, False), ({"asbBuild": ""}, False),
                ({"asbBuild": "b" * 40}, False), ({"asbVersion": ""}, False)):
            member = {**own, "isSelf": False, **change}
            self.assertEqual(asb.machine_outdated(member, own, [], None), outdated)
        for change in ({"asbVersion": "1.16.0"}, {"asbBuild": "b" * 40, "asbBuildAtMs": 3000}):
            newer = {**own, "isSelf": False, **change}
            self.assertTrue(asb.machine_outdated(own, own, [{**newer, "online": True}], None))
            self.assertFalse(asb.machine_outdated(own, own, [{**newer, "online": False}], None))
        for state in (*asb.MACHINE_BRIDGE_PHRASES, "unknown"):
            for machine in (own, {**own, "isSelf": False}):
                self.assertEqual(asb.machine_outdated(machine, own, [], {"apps": [{"state": state}]}), state == "update")

    def test_machine_asb_line_shows_versions_offline_and_the_update_state(self):
        own = {"isSelf": True, "asbVersion": "1.26.0", "asbBuild": "a" * 40, "asbBuildAtMs": 2000}
        member = {"isSelf": False, "online": True, "asbVersion": "1.26.0", "asbBuild": "dd6bd05" + "0" * 33, "asbBuildAtMs": 1000}
        known = "ASB 1.26.0 · dd6bd05 · older build than this machine"
        running, failed = {"state": "running", "error": ""}, {"state": "failed", "error": "The update did not finish."}
        for change, line in (({}, known), ({"update": {"state": "idle", "error": ""}}, known),
                ({"online": False}, known + " · when last online"),
                ({"online": False, "asbBuild": "", "asbVersion": "1.25.0"}, "ASB 1.25.0 · older than this machine · when last online"),
                ({"update": running}, known + " · updating…"),
                ({"online": False, "update": running}, known + " · when last online · updating…"),
                ({"update": failed}, known + "\nUpdate failed: The update did not finish."),
                ({"online": False, "update": failed}, known + " · when last online\nUpdate failed: The update did not finish."),
                ({"asbVersion": ""}, "ASB: not known yet"), ({"asbVersion": "", "online": False}, "ASB: not known while offline"),
                ({"asbVersion": "", "online": False, "update": running}, "ASB: not known while offline · updating…")):
            with self.subTest(change=change):
                self.assertEqual(asb.machine_asb_line({**member, **change}, own), line)
        self.assertEqual(asb.machine_asb_line(own, own), "ASB 1.26.0 · aaaaaaa")
        self.assertEqual(asb.machine_asb_line({**own, "update": running}, own), "ASB 1.26.0 · aaaaaaa · updating…")
        self.assertEqual(asb.machine_asb_line({**own, "update": failed}, own),
                         "ASB 1.26.0 · aaaaaaa\nUpdate failed: The update did not finish.")

    def test_machine_update_button_needs_an_online_older_machine_that_can_update(self):
        idle, running = {"state": "idle", "error": ""}, {"state": "running", "error": ""}
        own = {"isSelf": True, "online": True, "canUpdate": True, "update": idle, "asbVersion": "1.26.0", "asbBuild": "a" * 40, "asbBuildAtMs": 2000}
        older = {**own, "isSelf": False, "asbVersion": "1.25.0"}
        for change, shown in (({}, True), ({"update": {"state": "failed", "error": "Text."}}, True),
                ({"asbVersion": "1.26.0", "asbBuild": "b" * 40, "asbBuildAtMs": 1000}, True),
                ({"online": False}, False), ({"canUpdate": False}, False), ({"update": running}, False),
                ({"asbVersion": "1.26.0"}, False), ({"asbVersion": "1.27.0"}, False), ({"asbVersion": ""}, False)):
            with self.subTest(change=change):
                self.assertIs(asb.machine_can_update({**older, **change}, own, [own, {**older, **change}]), shown)
        # This machine: another online machine must have a newer ASB.
        newer = {**older, "asbVersion": "1.27.0"}
        for change, other, shown in (({}, newer, True), ({}, {**newer, "canUpdate": False}, True), ({}, {**newer, "online": False}, False),
                                     ({}, older, False), ({"canUpdate": False}, newer, False), ({"update": running}, newer, False)):
            with self.subTest(change=change, other=other):
                self.assertIs(asb.machine_can_update({**own, **change}, {**own, **change}, [{**own, **change}, other]), shown)
        # An older engine sends none of the new keys.
        old = {key: value for key, value in older.items() if key not in ("canUpdate", "update")}
        self.assertFalse(asb.machine_can_update(old, own, [own, old]))

    def test_bridge_http_token_timeout_success_and_error_texts(self):
        for route, method, timeout, token in (("/api/bridge", "GET", 15, None),
                ("/api/bridge?refresh=1", "GET", 15, None), ("/api/bridge/install", "POST", 420, "fake-token"),
                ("/api/bridge/other", "POST", 15, "fake-token")):
            transport = Mock(open=Mock(side_effect=lambda *_args, **_kwargs: Reply(b'{"ok": false, "output": "text"}')))
            with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": "fake-token"}):
                self.assertEqual(asb.request_json("http://127.0.0.1:1", route, method, {"sourceId": "main"})["ok"], False)
            request = transport.open.call_args.args[0]
            self.assertEqual(request.get_header("X-asb-source-token"), token)
            self.assertEqual(transport.open.call_args.kwargs["timeout"], timeout)
            if method == "POST":
                self.assertEqual(json.loads(request.data), {"sourceId": "main"})
        for code in (400, 404, 409):
            error = asb.HTTPError("http://127.0.0.1:1/api/bridge/install", code, "Error", {}, io.BytesIO(b'{"error":"Install failed."}'))
            with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=error))}):
                with self.assertRaisesRegex(RuntimeError, "^Install failed\\.$"):
                    asb.request_json("http://127.0.0.1:1", "/api/bridge/install", "POST", {})
        for error in (OSError(), ValueError()):
            with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=error))}):
                with self.assertRaisesRegex(RuntimeError, "^Cannot load or change ASB Bridge\\. Check that ASB is running, then try again\\.$"):
                    asb.request_json("http://127.0.0.1:1", "/api/bridge")


class ProfileBridgeChecks(unittest.TestCase):
    def setUp(self):
        self.fixture = ProfileSyncChecks()
        self.fixture.setUp()
        self.addCleanup(self.fixture.doCleanups)
        self.editor = self.fixture.editor()
        del self.editor.request_bridge
        self.request = self.fixture.request

    def reply(self, data=None, error=None):
        self.request.call_args.args[2](data, error)

    def bridge(self, state="missing", can_install=True):
        return {"api": 1, "machines": [{"name": "atlas", "isSelf": True, "state": "ok", "apps": [
            {"sourceId": "main", "label": "Main", "provider": "codex", "state": state, "canInstall": can_install}]}]}

    def test_sources_get_then_bridge_and_manual_refresh_uses_refresh_query(self):
        editor = self.editor
        editor.reload_sources()
        self.fixture.reply(editor.sources, self.fixture.REV_A)
        self.assertEqual(self.request.call_args.args[1], "/api/bridge")
        self.reply(self.bridge())
        self.assertEqual(editor.bridge_apps, {"main": self.bridge()["machines"][0]["apps"][0]})
        self.assertEqual(len(editor.table.children), 2)
        editor.refresh_sources()
        self.assertEqual(self.request.call_args.args[1], "/api/sources")
        self.fixture.reply(editor.sources, self.fixture.REV_A)
        self.assertEqual(self.request.call_args.args[1], "/api/bridge?refresh=1")
        self.reply(self.bridge())
        editor.dialog_message.set_label.assert_called_with("")

    def test_install_body_busy_results_last_twelve_lines_and_followup_get(self):
        editor = self.editor
        for state, result, error, text, monospace in (
                ("missing", {"ok": True, "output": "ok"}, None, "Installed.", False),
                ("update", {"ok": True}, None, "Updated.", False),
                ("missing", {"ok": False, "output": "\n".join(map(str, range(20)))}, None,
                 asb.BRIDGE_INSTALL_FAILED + "\n" + "\n".join(map(str, range(8, 20))), True),
                ("missing", None, "Install error.", "Install error.", False)):
            with self.subTest(state=state, result=result, error=error):
                editor.bridge_apps = asb.bridge_self_apps(self.bridge(state))
                self.request.reset_mock()
                editor.install_bridge()
                self.assertEqual(self.request.call_args.args[1], "/api/bridge/install")
                self.assertEqual(self.request.call_args.args[4:], ("POST", {"sourceId": "main"}))
                self.assertEqual(editor.installing, "main")
                editor.install_button.set_label.assert_called_with("Installing…")
                editor.install_button.set_sensitive.assert_called_with(False)
                editor.install_result.set_visible.assert_called_with(False)
                editor.install_bridge()
                self.request.assert_called_once()
                self.reply(result, error)
                editor.install_result.set_label.assert_called_with(text)
                (editor.install_result.add_css_class if monospace else editor.install_result.remove_css_class).assert_called_with("monospace")
                self.assertEqual(editor.installing, "")
                self.assertEqual(self.request.call_args.args[1], "/api/bridge")
                self.reply(self.bridge(state))
        editor.install_bridge()
        callback = self.request.call_args.args[2]
        editor.cancel_form()
        callback({"ok": True}, None)
        editor.message.set_label.assert_called_with("Installed.")
        self.reply(self.bridge())
        editor.open_source(editor.sources[0])
        editor.install_bridge()
        callback = self.request.call_args.args[2]
        editor.close()
        editor.message.reset_mock()
        editor.install_result.reset_mock()
        self.request.reset_mock()
        callback({"ok": True}, None)
        editor.message.set_label.assert_not_called()
        editor.install_result.set_label.assert_not_called()
        self.request.assert_not_called()

class MachineBridgeChecks(unittest.TestCase):
    def editor(self):
        editor = MachinesDialogChecks().editor()
        editor.base = "http://127.0.0.1:1"
        editor.loaded = False
        editor.request_group, editor.render, editor.expire_invite = Mock(), Mock(), Mock(return_value=False)
        return editor

    def bridge(self):
        return {"api": 1, "machines": [
            {"machineId": "atlas-id", "name": "atlas", "isSelf": True, "state": "ok", "apps": [{"sourceId": "codex", "label": "Codex", "state": "ready"}]},
            {"machineId": "studio-id", "name": "studio", "isSelf": False, "state": "offline", "apps": []}]}

    def test_activation_poll_single_flight_hide_void_and_retained_errors(self):
        editor = self.editor()
        editor.active = False
        request = Mock()
        with patch.dict(SCOPE, {"request_async": request, "GLib": SimpleNamespace(idle_add=Mock(), timeout_add_seconds=Mock(return_value=5), source_remove=Mock())}):
            editor.set_active(True)
            editor.request_group.assert_called_once_with()
            self.assertEqual(request.call_args.args[1], "/api/bridge")
            editor.poll()
            request.assert_called_once()
            self.assertEqual(editor.request_group.call_args, call(poll=True))
            request.call_args.args[2](self.bridge(), None)
            previous = editor.bridge
            editor.group, editor.loaded = {"fake": "group"}, True
            editor.poll()
            request.call_args.args[2](self.bridge(), None)
            editor.render.assert_called_once_with(editor.group)
            for result, error in ((None, "Error"), ({}, None)):
                editor.request_bridge()
                request.call_args.args[2](result, error)
                self.assertEqual(editor.bridge, previous)
            editor.request_bridge()
            late = request.call_args.args[2]
            editor.set_active(False)
            late({"api": 1, "machines": []}, None)
            self.assertEqual(editor.bridge, previous)
            self.assertFalse(editor.bridge_loading)
            editor.set_active(True)
            late({"api": 1, "machines": []}, None)
            self.assertTrue(editor.bridge_loading)
            request.call_args.args[2](self.bridge(), None)
            self.assertFalse(editor.bridge_loading)

class NativeLogicChecks(unittest.TestCase):
    def test_source_form_sends_only_editable_fields_and_valid_local_paths(self):
        body = SCOPE["source_form_body"]
        source = body("codex", " Personal ", "~/.codex-personal", "~/.local/bin/chatgpt-personal",
                      True, "codex-personal", "/ignored")
        self.assertEqual(source, {"source": {"id": "codex-personal", "provider": "codex", "label": "Personal",
                                             "dataDir": str(Path.home() / ".codex-personal"),
                                             "launcher": str(Path.home() / ".local/bin/chatgpt-personal"), "enabled": True}})
        self.assertEqual(body("claude-desktop-code", "Claude", "/profile", "", False, projects_dir="/transcripts"),
                         {"source": {"provider": "claude-desktop-code", "label": "Claude", "dataDir": "/profile",
                                     "launcher": "", "enabled": False, "projectsDir": "/transcripts"}})
        self.assertNotIn("projectsDir", body("claude-desktop-code", "Claude", "/profile", "", True)["source"])
        self.assertNotIn("color", body("codex", "Codex", "/profile", "", True)["source"])
        self.assertNotIn("showMarker", body("codex", "Codex", "/profile", "", True)["source"])
        self.assertEqual(body("codex", "Codex", "/profile", "", True, color="#B28F80")["source"]["color"], "#b28f80")
        for show_marker in (True, False):
            self.assertEqual(body("codex", "Codex", "/profile", "", True, color="#404040", show_marker=show_marker)["source"],
                             {"provider": "codex", "label": "Codex", "dataDir": "/profile", "launcher": "", "enabled": True,
                              "color": "#404040", "showMarker": show_marker})
        for color in (False, 42, {}, "", "#fff", "#8296b4; background:red", "#12345g"):
            with self.subTest(color=color), self.assertRaises(ValueError):
                body("codex", "Codex", "/profile", "", True, color=color)
        for key, value in (("provider", "other"), ("name", ""), ("name", "x" * 81), ("name", "Name\n"),
                           ("data_dir", "relative"), ("data_dir", ""), ("launcher", "chatgpt"),
                           ("launcher", "/bin/chatgpt\x00"), ("enabled", 1), ("identity", "id/name"),
                           ("projects_dir", "relative"), ("show_marker", 1), ("show_marker", "false"), ("show_marker", {})):
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                fields = dict(provider="claude-desktop-code", name="Claude", data_dir="/profile", launcher="", enabled=True)
                body(**{**fields, key: value})

    def test_source_form_sends_remote_claude_only_for_claude_and_only_known_values(self):
        body = SCOPE["source_form_body"]
        for value in ("auto", "bridge", "native"):
            with self.subTest(value=value):
                self.assertEqual(body("claude-desktop-code", "Claude", "/profile", "", True, remote_claude=value)["source"]["remoteClaude"], value)
        self.assertNotIn("remoteClaude", body("claude-desktop-code", "Claude", "/profile", "", True)["source"])
        self.assertNotIn("remoteClaude", body("codex", "Codex", "/profile", "", True, remote_claude="native")["source"])
        for value in ("Auto", "", 1, True, {}, "remote"):
            with self.subTest(value=value), self.assertRaisesRegex(ValueError, "Automatic, Through ASB, or Claude Remote Control only"):
                body("claude-desktop-code", "Claude", "/profile", "", True, remote_claude=value)
        edit_values = SCOPE["source_edit_values"]
        self.assertEqual(edit_values({"id": "claude"})[-1], "auto")
        self.assertEqual(edit_values({"id": "claude", "remoteClaude": "native"})[-1], "native")
        self.assertNotEqual(edit_values({"id": "claude"}), edit_values({"id": "claude", "remoteClaude": "bridge"}))

    def test_only_the_default_opencode_source_is_accepted_and_its_editor_is_fixed(self):
        body = SCOPE["source_form_body"]
        self.assertEqual(body("opencode", " Work ", "/data/opencode", "", False, "opencode", "/ignored", "#899e91", True),
                         {"source": {"id": "opencode", "provider": "opencode", "label": "Work", "dataDir": "/data/opencode",
                                     "launcher": "", "enabled": False, "color": "#899e91", "showMarker": True}})
        for identity in ("", "codex", "opencode-2"):
            with self.subTest(identity=identity), self.assertRaises(ValueError):
                body("opencode", "OpenCode", "/data/opencode", "", True, identity)
        self.assertEqual(asb.SOURCE_PROVIDERS, ("codex", "claude-desktop-code"))
        fixture = ProfileSyncChecks()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        window = fixture.editor()
        default = {"id": "opencode", "provider": "opencode", "label": "OpenCode", "builtin": True, "enabled": True,
                   "launcher": "", "dataDir": "/data/opencode", "color": "#899e91"}
        with patch.dict(SCOPE, {"Gtk": SimpleNamespace(AccessibleProperty=SimpleNamespace(LABEL=0, DESCRIPTION=1, KEY_SHORTCUTS=3), AccessibleState=SimpleNamespace(BUSY=0))}):
            window.sources = [default]
            window.set_form(default)
            self.assertEqual(window.fixed_provider, "opencode")
            window.provider.set_visible.assert_called_with(False)
            window.provider_fixed.set_visible.assert_called_with(True)
            for entry in (window.data_dir, window.launcher):
                entry.set_editable.assert_called_with(False)
            self.assertFalse(any(widget.get_visible() for widget in window.transcript_widgets))
            window.closed = window.loading = window.choosing = window.conflict = False
            window.loaded, window.editing_id, window.request_sources = True, "opencode", Mock()
            window.name.get_text.return_value, window.data_dir.get_text.return_value = "OpenCode", "/data/opencode"
            window.launcher.get_text.return_value = window.projects_dir.get_text.return_value = ""
            window.enabled.get_active.return_value = window.show_marker.get_active.return_value = True
            window.save_source()
            self.assertEqual(window.request_sources.call_args.args[2]["source"]["provider"], "opencode")
            window.set_form({"provider": "codex"})
            self.assertEqual(window.fixed_provider, "")
            window.provider.set_visible.assert_called_with(True)
            window.provider_fixed.set_visible.assert_called_with(False)
            for entry in (window.data_dir, window.launcher):
                entry.set_editable.assert_called_with(True)

    def test_pi_and_mcode_name_icon_order_query_and_fixed_source(self):
        self.assertEqual(asb.APP_NAMES["pi"], "Pi")
        self.assertEqual(asb.APP_NAMES["mcode"], "MiniMax Code")
        self.assertEqual(asb.provider_icon("pi"), "asb-pi-symbolic")
        self.assertEqual(asb.provider_icon("mcode"), "asb-mcode-symbolic")
        self.assertEqual(asb.ACTIVITY_APP_ICONS["pi"], "asb-pi-symbolic")
        self.assertEqual(asb.ACTIVITY_APP_ICONS["mcode"], "asb-mcode-symbolic")
        self.assertEqual(asb.ACTIVITY_APP_LABELS["mcode"], "MiniMax Code")
        self.assertEqual(asb.ACTIVITY_APP_COLORS["mcode"], "#e0705a")
        self.assertEqual(asb.USAGE_APPS, ("codex", "claude", "opencode", "antigravity", "grok", "pi", "mcode"))
        self.assertEqual(asb.APP_ORDER, ("codex", "claude-desktop-code", "opencode", "pi", "mcode"))
        self.assertEqual(asb.order_of("pi"), 3)
        self.assertEqual(asb.order_of("mcode"), 4)
        for prefix in ("pi:", " PI : "):
            self.assertEqual(asb.provider_query(prefix + "FIND", "codex"), ("find", "pi"))
        for prefix in ("mcode:", " MCODE : "):
            self.assertEqual(asb.provider_query(prefix + "FIND", "codex"), ("find", "mcode"))
        body = SCOPE["source_form_body"]
        for enabled in (True, False):
            self.assertEqual(body("pi", "Pi", "/state/asb/pi", "", enabled, "pi"),
                             {"source": {"id": "pi", "provider": "pi", "label": "Pi", "dataDir": "/state/asb/pi",
                                         "launcher": "", "enabled": enabled}})
            self.assertEqual(body("mcode", "MiniMax Code", "/state/asb/minimax", "", enabled, "mcode"),
                             {"source": {"id": "mcode", "provider": "mcode", "label": "MiniMax Code", "dataDir": "/state/asb/minimax",
                                         "launcher": "", "enabled": enabled}})
        for provider, label, data_dir, identities in (("pi", "Pi", "/state/asb/pi", ("", "opencode", "pi-2")),
                                                       ("mcode", "MiniMax Code", "/state/asb/minimax", ("", "opencode", "mcode-2"))):
            for identity in identities:
                with self.subTest(provider=provider, identity=identity), self.assertRaises(ValueError):
                    body(provider, label, data_dir, "", True, identity)
        fixture = ProfileSyncChecks()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        window = fixture.editor()
        pi_default = {"id": "pi", "provider": "pi", "label": "Pi", "builtin": True,
                      "enabled": True, "launcher": "", "dataDir": "/state/asb/pi"}
        mcode_default = {"id": "mcode", "provider": "mcode", "label": "MiniMax Code", "builtin": True,
                         "enabled": True, "launcher": "", "dataDir": "/state/asb/minimax"}
        with patch.dict(SCOPE, {"Gtk": SimpleNamespace(AccessibleProperty=SimpleNamespace(LABEL=0, DESCRIPTION=1, KEY_SHORTCUTS=3), AccessibleState=SimpleNamespace(BUSY=0))}):
            window.sources = [pi_default, mcode_default]
            window.set_form(pi_default)
            self.assertEqual(window.fixed_provider, "pi")
            window.provider_fixed_name.set_label.assert_called_with("Pi")
            window.launcher_fixed.set_subtitle.assert_called_with("Not used: ASB opens Pi sessions in kitty or Windows Terminal.")
            window.provider.set_visible.assert_called_with(False)
            for entry in (window.data_dir, window.launcher):
                entry.set_editable.assert_called_with(False)
            window.set_form(mcode_default)
            self.assertEqual(window.fixed_provider, "mcode")
            window.provider_fixed_name.set_label.assert_called_with("MiniMax Code")
            window.launcher_fixed.set_subtitle.assert_called_with("Not used: ASB opens MiniMax Code sessions in kitty.")
        self.assertEqual(asb.no_open_title({"provider": "pi", "surface": "cli"}),
                         "ASB cannot open this Pi session. Open Pi in a terminal.")
        self.assertEqual(asb.no_open_title({"provider": "mcode", "surface": "cli"}),
                         "ASB cannot open this MiniMax Code session. Open MiniMax Code in a terminal.")

    def test_only_the_default_antigravity_source_can_be_edited(self):
        body = SCOPE["source_form_body"]
        for enabled in (True, False):
            with self.subTest(enabled=enabled):
                self.assertEqual(body("antigravity", "Antigravity CLI", "/state/asb/agy", "", enabled, "antigravity"),
                                 {"source": {"id": "antigravity", "provider": "antigravity", "label": "Antigravity CLI",
                                             "dataDir": "/state/asb/agy", "launcher": "", "enabled": enabled}})
        for identity in ("", "opencode", "antigravity-2"):
            with self.subTest(identity=identity), self.assertRaises(ValueError):
                body("antigravity", "Antigravity CLI", "/state/asb/agy", "", True, identity)
        fixture = ProfileSyncChecks()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        window = fixture.editor()
        default = {"id": "antigravity", "provider": "antigravity", "label": "Antigravity CLI", "builtin": True,
                   "enabled": False, "launcher": "", "dataDir": "/state/asb/agy"}
        with patch.dict(SCOPE, {"Gtk": SimpleNamespace(AccessibleProperty=SimpleNamespace(LABEL=0, DESCRIPTION=1, KEY_SHORTCUTS=3), AccessibleState=SimpleNamespace(BUSY=0))}):
            window.sources = [default]
            window.set_form(default)
            self.assertEqual(window.fixed_provider, "antigravity")
            window.provider_fixed_name.set_label.assert_called_with("Antigravity CLI")
            window.launcher_fixed.set_subtitle.assert_called_with("Not used: ASB does not open CLI sessions.")
            window.provider.set_visible.assert_called_with(False)
            for entry in (window.data_dir, window.launcher):
                entry.set_editable.assert_called_with(False)
            window.closed = window.loading = window.choosing = window.conflict = False
            window.loaded, window.editing_id, window.request_sources = True, "antigravity", Mock()
            window.name.get_text.return_value = "Antigravity CLI"
            window.data_dir.get_text.return_value = "/state/asb/agy"
            window.launcher.get_text.return_value = window.projects_dir.get_text.return_value = ""
            window.enabled.get_active.return_value = False
            window.save_source()
            self.assertEqual(window.request_sources.call_args.args[2]["source"]["enabled"], False)
            self.assertEqual(window.request_sources.call_args.args[2]["source"]["provider"], "antigravity")

    def test_source_requests_serialize_keep_failed_form_and_refresh_after_changes(self):
        fixture = ProfileSyncChecks()
        fixture.setUp()
        self.addCleanup(fixture.doCleanups)
        window = fixture.editor()
        window.edit_revision = window.revision = None
        window.active = False
        builtin = {"id": "codex", "provider": "codex", "builtin": True, "dataDir": "/default"}
        personal = {"id": "codex-personal", "provider": "codex", "builtin": False}
        window.closed = window.loading = window.choosing = False
        window.loaded = window.editing = True
        window.base, window.sources, window.max_sources, window.editing_id = "http://127.0.0.1:1", [builtin, personal], 8, personal["id"]
        window.owner = SimpleNamespace(closed=False, refresh=Mock(),
                                       hex_color=Mock(return_value="#b28f80"))
        window.source_color = Mock(get_rgba=Mock(return_value=object()))
        window.provider, window.fixed_provider, window.choose_buttons = Mock(get_selected=Mock(return_value=0)), "", []
        for name, value in (("name", "Personal"), ("data_dir", "/profile"), ("launcher", "/bin/chatgpt-personal"), ("projects_dir", "")):
            setattr(window, name, Mock(get_text=Mock(return_value=value)))
        window.enabled = Mock(get_active=Mock(return_value=True))
        window.show_marker = Mock(get_active=Mock(return_value=False))
        window.remote_claude = Mock(get_selected=Mock(return_value=0))
        for name in ("message", "table", "form", "add_button", "save_button", "remove_button", "cancel_button", "reload_button"):
            setattr(window, name, Mock())
        window.render_sources, window.cancellable = Mock(), Mock()
        gtk = SimpleNamespace(AccessibleState=SimpleNamespace(BUSY=0))
        request, dispatch = Mock(), Mock()
        with patch.dict(SCOPE, {"request_async": request, "GLib": SimpleNamespace(idle_add=dispatch), "Gtk": gtk}):
            window.owner.hex_color.return_value = "#12345g"
            window.save_source()
            request.assert_not_called()
            window.dialog_message.set_label.assert_called_with("Profile color must use a #RRGGBB value.")
            window.source_color.set_rgba.assert_not_called()
            window.owner.hex_color.return_value = "#404040"
            window.save_source()
            self.assertTrue(window.loading)
            window.save_button.set_sensitive.assert_called_with(False)
            window.save_source()
            window.reload_sources()
            request.assert_called_once()
            base, route, callback, actual_dispatch, method, body = request.call_args.args
            self.assertEqual((base, route, actual_dispatch, method), (window.base, "/api/sources", dispatch, "POST"))
            self.assertEqual(set(body["source"]), {"id", "provider", "label", "dataDir", "launcher", "enabled", "color", "showMarker"})
            self.assertEqual(body["source"]["color"], "#404040")
            self.assertIs(body["source"]["showMarker"], False)
            self.assertFalse(callback(None, "This session store is already registered."))
            self.assertFalse(window.loading)
            window.dialog_message.set_label.assert_called_with("This session store is already registered.")
            window.name.set_text.assert_not_called()
            window.source_color.set_rgba.assert_not_called()
            window.render_sources.assert_not_called()
            window.owner.refresh.assert_not_called()
            window.save_button.set_sensitive.assert_called_with(True)

            window.editing_id = ""
            window.save_source()
            created = {**personal, "id": "codex-new", "dataDir": "/profile"}
            callback = request.call_args.args[2]
            self.assertFalse(callback({"changed": True, "sources": [builtin, created]}, None))
            window.render_sources.assert_called_with()
            window.owner.refresh.assert_called_once_with(True)
            window.message.set_label.assert_called_with("Saved.")

            request.reset_mock()
            window.editing_id = "codex"
            window.remove_source()
            request.assert_not_called()
            window.update_controls()
            window.remove_button.set_sensitive.assert_called_with(False)
            window.provider.set_sensitive.assert_called_with(False)
            window.max_sources = len(window.sources)
            window.update_controls()
            window.add_button.set_sensitive.assert_called_with(False)

            window.editing_id = "codex-new"
            window.remove_source()
            self.assertEqual((request.call_args.args[1], request.call_args.args[4:]), ("/api/sources/codex-new/remove", ("POST", {})))
            callback = request.call_args.args[2]
            self.assertFalse(callback({"changed": True, "sources": [builtin]}, None))
            self.assertEqual(window.sources, [builtin])
            self.assertEqual(window.owner.refresh.call_count, 2)
            window.message.set_label.assert_called_with("Removed.")

            window.reload_sources()
            self.assertEqual(request.call_args.args[1], "/api/sources")
            callback = request.call_args.args[2]
            window.close()
            self.assertTrue(window.closed)
            self.assertTrue(window.cancellable.cancel.called)
            window.render_sources.reset_mock()
            self.assertFalse(callback({"sources": []}, None))
            window.render_sources.assert_not_called()
            self.assertEqual(window.owner.refresh.call_count, 2)
            request.reset_mock()
            window.reload_sources()
            request.assert_not_called()

    def test_source_http_errors_keep_server_validation_and_post_origin(self):
        import io
        http_error = SCOPE["HTTPError"]("http://127.0.0.1:1/api/sources", 400, "Bad Request", {},
                                         io.BytesIO(b'{"error":"This session store is already registered."}'))
        transport = Mock(open=Mock(side_effect=http_error))
        with patch.dict(SCOPE, {"LOCAL_HTTP": transport}):
            with self.assertRaisesRegex(RuntimeError, "already registered"):
                SCOPE["request_json"]("http://127.0.0.1:1", "/api/sources", "POST", {"source": {}})
        request = transport.open.call_args.args[0]
        self.assertEqual(request.get_header("Origin"), "http://127.0.0.1:1")
        self.assertEqual(request.get_header("Content-type"), "application/json")

    def test_incomplete_http_responses_dispatch_sanitized_failure_and_release_client_latches(self):
        from http.client import IncompleteRead, BadStatusLine
        for failure in (IncompleteRead(b"SYNTHETIC_PRIVATE_BODY", 100), BadStatusLine("SYNTHETIC_PRIVATE_STATUS")):
            transport = Mock(open=Mock(side_effect=failure))
            latches = {"loading": True, "action": True}
            received = []
            def callback(result, error):
                received.append((result, error))
                latches.update(loading=False, action=False)
            dispatch = Mock(side_effect=lambda function, result, error: function(result, error))
            with patch.dict(SCOPE, {"LOCAL_HTTP": transport}):
                worker = REQUEST_ASYNC("http://127.0.0.1:1", "/api/dashboard", callback, dispatch)
                worker.join(1)
            self.assertFalse(worker.is_alive())
            dispatch.assert_called_once()
            self.assertEqual(latches, {"loading": False, "action": False})
            self.assertIsNone(received[0][0])
            self.assertEqual(received[0][1], "Cannot load sessions. Check that ASB is running, then refresh.")
            self.assertNotIn("SYNTHETIC_PRIVATE", received[0][1])
        response = Mock(read=Mock(side_effect=IncompleteRead(b"SYNTHETIC_PRIVATE_BODY", 100)))
        http_error = SCOPE["HTTPError"]("http://127.0.0.1:1/api/sources", 400, "Bad Request", {}, response)
        with patch.dict(SCOPE, {"LOCAL_HTTP": Mock(open=Mock(side_effect=http_error))}):
            with self.assertRaisesRegex(RuntimeError, "Cannot load or change profiles") as caught:
                SCOPE["request_json"]("http://127.0.0.1:1", "/api/sources")
            self.assertNotIn("SYNTHETIC_PRIVATE", str(caught.exception))

    def test_signal_shutdown_closes_all_windows_including_active_source_window(self):
        application = object.__new__(SCOPE["SwitchboardApplication"])
        main, sources = Mock(), Mock()
        application.get_windows, application.quit = Mock(return_value=[sources, main]), Mock()
        self.assertFalse(application.close_windows())
        sources.close.assert_called_once()
        main.close.assert_called_once()
        application.quit.assert_called_once()

    def test_a_filter_dot_drops_a_peer_color_that_is_not_a_color(self):
        window = object.__new__(Window)
        window.profile_surfaces, window.badge_css, window.badge_colors = ("#1e1e1e", "#2a2a2a"), Mock(), {}
        dot = SimpleNamespace(set_visible=Mock(), add_css_class=Mock(), remove_css_class=Mock())
        # A group member can send this sourceColor; filter_profiles copies it into the filter model.
        model = asb.filter_profiles({"providers": [], "threads": [
            {"id": "m:m1:a", "remote": True, "machineId": "m1", "provider": "codex", "sourceId": "codex", "state": "idle",
             "sourceColor": '#000; } window { background: url("https://example.invalid/x.png"); } .x {'}]})
        window.paint_dot(dot, model[1]["apps"][0]["profiles"][0]["color"])
        dot.set_visible.assert_called_once_with(False)
        dot.add_css_class.assert_not_called()
        self.assertFalse(any("window" in made.args[0] for made in window.badge_css.load_from_string.call_args_list))

    def test_source_name_search_keeps_app_prefix_archive_and_pending_filters(self):
        filtered = SCOPE["filtered_rows"]
        board = {"threads": [
            {"id": "main", "provider": "codex", "sourceLabel": "Codex", "state": "idle"},
            {"id": "personal", "provider": "codex", "sourceLabel": "ChatGPT Personal", "state": "working"},
            {"id": "claude", "provider": "claude-desktop-code", "sourceLabel": "Claude Personal", "state": "idle", "pending": True},
            {"id": "archived", "provider": "codex", "sourceLabel": "ChatGPT Personal", "state": "working", "archived": True},
        ]}
        self.assertEqual({row["id"] for row in filtered(board, "PERSONAL")}, {"personal", "claude"})
        self.assertEqual([row["id"] for row in filtered(board, "Personal", app="codex")], ["personal"])
        self.assertEqual([row["id"] for row in filtered(board, "cx:Personal", app="claude-desktop-code")], ["personal"])
        self.assertEqual([row["id"] for row in filtered(board, "cl:Personal", app="codex")], ["claude"])
        self.assertEqual([row["id"] for row in filtered(board, "Personal", pending_only=True)], ["claude"])
        self.assertEqual([row["id"] for row in filtered(board, "Personal", state={"working"}, pending_only=True)], ["claude", "personal"])
        self.assertEqual({row["id"] for row in filtered(board, "Personal", app="codex", archived=True)}, {"personal", "archived"})

    def test_no_css_for_widgets_and_classes_that_do_not_exist(self):
        # Preferences has no Gtk.StackSwitcher, no code adds asb-rule, and no rule styles asb-tooltip-note.
        source = SOURCE.read_text()
        for unused in ("stackswitcher", "StackSwitcher", "asb-rule", "asb-tooltip-note"):
            self.assertNotIn(unused, source)

    def test_discard_action_sends_next_only_for_an_idle_card(self):
        window = object.__new__(Window)
        window.focus_widgets = {"idle": SimpleNamespace(asb_thread={"id": "idle", "state": "idle"}),
                                "work": SimpleNamespace(asb_thread={"id": "work", "state": "working"})}
        window.session_action = Mock()
        target = lambda identity: SimpleNamespace(get_string=lambda: identity)
        for identity, body in (("idle", {"next": True}), ("work", None), ("gone", None)):
            window.session_action.reset_mock()
            window.row_action(None, target(identity), "discard-result")
            window.session_action.assert_called_once_with(identity, "discard-result", body)
        for identity in ("idle", "work"):
            window.session_action.reset_mock()
            window.row_action(None, target(identity), "keep-result")
            window.session_action.assert_called_once_with(identity, "keep-result")

    def test_idle_discard_and_keep_wait_half_a_second_after_a_read_and_send_next(self):
        window = object.__new__(Window)
        widget = SimpleNamespace(asb_thread={"id": "a", "state": "idle", "unread": True}, asb_read_generation=1, asb_view="comfortable",
                                 asb_last_read_at=None)
        window.base, window.closed = "http://127.0.0.1:1", False
        window.session_actions, window.open_errors = set(), {}
        window.focus_widgets = window.row_cache = {"a": widget}
        window.dashboard = {"threads": [dict(widget.asb_thread)]}
        window.get_focus = window.focus_key = lambda: None
        window.update_card_actions = window.update_open_state = Mock()
        window.confirm_read = Mock()
        window.refresh = Mock()
        window.render = Mock(side_effect=lambda **_kwargs: setattr(widget, "asb_thread", window.dashboard["threads"][0]))
        request, clock = Mock(), Mock(return_value=10)
        with patch.dict(SCOPE, {"request_async": request, "time": SimpleNamespace(monotonic=clock), "GLib": SimpleNamespace(idle_add=Mock())}):
            window.session_action("a", "mark-read")
            request.call_args.args[2]({"thread": dict(widget.asb_thread, unread=False)}, None)
            # The Read of an Idle card shows the check, then the card has no mark.
            window.confirm_read.assert_called_once_with(widget)
            self.assertEqual(widget.asb_last_read_at, 10)
            request.reset_mock()
            clock.return_value = 10.1
            target = SimpleNamespace(get_string=lambda: "a")
            window.row_action(None, target, "discard-result")
            window.row_action(None, target, "keep-result")
            request.assert_not_called()
            self.assertFalse(window.session_actions)
            clock.return_value = 10.5
            window.row_action(None, target, "discard-result")
            self.assertEqual((request.call_args.args[1], request.call_args.args[4], request.call_args.args[5]),
                             ("/api/threads/a/discard-result", "POST", {"next": True}))
            window.session_actions.clear()
            window.row_action(None, target, "keep-result")
            self.assertEqual((request.call_args.args[1], request.call_args.args[5]), ("/api/threads/a/keep-result", None))

    def test_ellipsis_cut_ends_right_after_the_last_visible_character(self):
        # Cascadia Code NF at 13 px has a 7.64 px advance; Pango's own cut at the Compact capture widths left a space before the ….
        measure = lambda text: len(text) * 7.64
        for title, width, shown in (("Which tax region should invoices use?", 138, "Which tax region…"),
                                    ("Regenerate the API client", 99, "Regenerate…"),
                                    ("Migrate the old settings file", 137, "Migrate the old…"),
                                    ("Write the release notes for 2.4", 158, "Write the release n…")):
            with self.subTest(title=title):
                self.assertEqual(asb.ellipsis_cut(title, width, measure), shown)
        self.assertEqual(asb.ellipsis_cut("Short", 100, measure), "Short")
        self.assertEqual(asb.ellipsis_cut("Short", 5 * 7.64, measure), "Short")  # Exactly fits.
        self.assertEqual(asb.ellipsis_cut("Too long", 3, measure), "…")
        self.assertEqual(asb.ellipsis_cut("   spaced", 2 * 7.64, measure), "…")
        # A cut never falls before a combining mark or inside a joined emoji.
        self.assertEqual(asb.ellipsis_cut("cafe\u0301 bar", 5 * 7.64, measure), "caf…")
        self.assertEqual(asb.ellipsis_cut("ab\U0001F469\u200d\U0001F4BBcd", 5 * 7.64, measure), "ab…")

    def test_card_title_folds_space_and_cuts_long_titles(self):
        self.assertEqual(asb.CARD_TITLE_CHARS, 85)
        self.assertEqual(asb.card_title("Fix the board"), "Fix the board")
        self.assertEqual(asb.card_title("  Fix\n the\t board  "), "Fix the board")
        self.assertEqual(asb.card_title(""), "Untitled session")
        self.assertEqual(asb.card_title(" \n "), "Untitled session")
        self.assertEqual(asb.card_title("a" * 85), "a" * 85)
        for size in (86, 5000):
            self.assertEqual(asb.card_title("a" * size), "a" * 84 + "…")
        self.assertEqual(asb.card_title("a" * 83 + " " + "b" * 10), "a" * 83 + "…")  # No space before the ….
        cut = asb.card_title("a" * 83 + "😀" + "b" * 10)
        self.assertEqual((cut, len(cut)), ("a" * 83 + "😀…", 85))  # The emoji stays whole.

    def test_unknown_cards_say_why_and_a_process_end_has_its_own_alert_words(self):
        model, description = SCOPE["tooltip_model"], SCOPE["tooltip_description"]
        base = {"id": "a", "state": "unknown", "title": "Chat", "providerLabel": "Claude Desktop Code", "canOpen": True}
        for reason in ("The Claude Code process ended during a task.", "The last task has no recent signal.",
                       "A linked child has no current task signal.", "No current task signal is available."):
            value = model({**base, "reason": reason}, 100_000, "/home/test")
            self.assertEqual((value["indicator"], value["note"], value["state_text"].split(" · ")[0]), ("", reason, "Unknown"))
            self.assertEqual(description(value).count(reason), 1)
        ended = {**base, "reason": "The Claude Code process ended during a task.", "processEnded": True}
        unread = {**ended, "unread": True, "pending": True, "alert": True, "failedAttention": True, "pendingSource": "observed-failure"}
        words = "The Claude Code process ended during a task. Not read yet."
        value = model(unread, 100_000, "/home/test")
        self.assertEqual((value["indicator"], value["note"], value["state_text"].split(" · ")[0]), ("alert", words, "Unknown"))
        self.assertIn(words, description(value))
        self.assertNotIn("Failed", description(value))
        self.assertEqual(SCOPE["attention_indicator"](unread), "alert")
        # In the drawer the stored mark is a dot with the same words.
        drawer = {**unread, "unread": False, "alert": False, "drawer": True}
        self.assertEqual((model(drawer, 100_000, "/home/test", drawer_view=True)["note"]), words)
        self.assertEqual(model(ended, 100_000, "/home/test")["note"], "The Claude Code process ended during a task.")
        self.assertEqual(model({**base, "reason": "x", "unread": True, "alert": True, "lastOutcome": "failed"}, 100_000, "/home/test")["note"],
                         "Failed. Not read yet.")

    def test_pending_and_drawer_are_exclusive_and_states_need_no_pill_sync(self):
        window = object.__new__(Window)
        window.pending, window.archived = False, False
        window.states, window.profiles = set(), set()
        window.filter_model = ()
        window.drawer_view = False
        window.drawer_only = SimpleNamespace(active=False, get_active=lambda: window.drawer_only.active,
                                             set_active=lambda value: setattr(window.drawer_only, "active", value))
        window.filter_changed = Mock()
        window.list_body = Mock()
        window.search = Mock(get_text=Mock(return_value=""))
        window.dashboard = {"threads": [
            {"id": "codex-working", "provider": "codex", "state": "working", "pending": True},
            {"id": "claude-working", "provider": "claude-desktop-code", "state": "working", "pending": True},
            {"id": "codex-active", "provider": "codex", "state": "working"},
            {"id": "codex-idle", "provider": "codex", "state": "idle", "pending": True},
            {"id": "archived", "provider": "codex", "state": "working", "pending": True, "archived": True},
        ]}
        window.show_all_cards, window.card_limit = False, 100
        window.set_pending(True)
        self.assertTrue(window.pending)
        window.filter_changed.assert_called()
        window.drawer_only.active = True
        window.drawer_view = True
        window.pending = True
        window.drawer_toggled()
        self.assertFalse(window.pending)
        self.assertTrue(window.drawer_view)
        window.set_pending(True)
        self.assertFalse(window.drawer_only.active)
        self.assertTrue(window.pending)
        window.set_pending(False)
        window.drawer_view = False
        self.assertEqual({row["id"] for row in window.visible_rows()},
                         {"codex-working", "claude-working", "codex-active", "codex-idle"})
        window.set_pending(True)
        self.assertEqual({row["id"] for row in window.visible_rows()},
                         {"codex-working", "claude-working", "codex-idle"})
        window.states = {"working"}
        self.assertEqual({row["id"] for row in window.visible_rows()},
                         {"codex-working", "claude-working", "codex-active", "codex-idle"})
        window.set_pending(False)
        self.assertEqual({row["id"] for row in window.visible_rows()}, {"codex-working", "claude-working", "codex-active"})
        window.states = {"working", "idle"}
        self.assertEqual({row["id"] for row in window.visible_rows()},
                         {"codex-working", "claude-working", "codex-active", "codex-idle"})
    def test_working_pending_union_keeps_unread_and_other_filters(self):
        filtered = SCOPE["filtered_rows"]
        board = {"threads": [dict(provider="codex", **row) for row in (
            {"id": "working-read", "state": "working", "title": "Find work"},
            {"id": "working-unread", "state": "working", "unread": True, "pending": True},
            {"id": "idle-unread", "state": "idle", "unread": True, "title": "Find idle"},
            {"id": "waiting-attention", "state": "waiting", "questionAttention": True},
            {"id": "unknown-unread", "state": "unknown", "unread": True},
            {"id": "idle-read", "state": "idle"},
            {"id": "native-only", "state": "unknown", "nativeUnread": True},
            {"id": "archived-unread", "state": "idle", "unread": True, "archived": True},
        )] + [{"id": "claude-unread", "provider": "claude-desktop-code", "state": "idle", "unread": True, "title": "Find Claude"}]}
        expected = {"working-read", "working-unread", "idle-unread", "waiting-attention", "unknown-unread", "claude-unread"}
        disjoint = {"threads": [board["threads"][0], board["threads"][2]]}
        self.assertEqual({row["id"] for row in filtered(disjoint, state={"working"}, pending_only=True)},
                         {"working-read", "idle-unread"})
        rows = filtered(board, state={"working"}, pending_only=True)
        self.assertEqual({row["id"] for row in rows}, expected)
        self.assertEqual(len(rows), len(expected))
        self.assertEqual({row["id"] for row in filtered(board, state={"working"})}, {"working-read", "working-unread"})
        self.assertEqual([row["id"] for row in filtered(board, pending_only=True)], ["working-unread"])
        self.assertEqual([row["id"] for row in filtered(board, state={"working", "idle"}, pending_only=True)], ["working-unread"])
        self.assertEqual([row["id"] for row in filtered(board, state=set(), pending_only=True)], ["working-unread"])
        self.assertEqual({row["id"] for row in filtered(board, app="codex", state={"working"}, pending_only=True)}, expected - {"claude-unread"})
        self.assertEqual({row["id"] for row in filtered(board, "find", app="codex", state={"working"}, pending_only=True)},
                         {"working-read", "idle-unread"})
        self.assertEqual([row["id"] for row in filtered(board, "cl:find", app="codex", state={"working"}, pending_only=True)],
                         ["claude-unread"])
        self.assertEqual({row["id"] for row in filtered(board, state={"working"}, pending_only=True, archived=True)},
                         expected | {"archived-unread"})

    def test_board_zoom_levels_css_and_layout(self):
        self.assertEqual([asb.zoom_step(100, step) for step in (-3, -1, 0, 1, 2, 9)], [80, 90, 100, 110, 125, 200])
        self.assertEqual(asb.zoom_step(80, -1), 80)
        self.assertEqual(asb.zoom_step(123, 1), 110)  # An unknown level counts from 100.
        self.assertEqual(asb.zoom_wheel_step(0.0, -1), (1, 0.0))
        self.assertEqual(asb.zoom_wheel_step(0.0, .5), (0, .5))
        self.assertEqual(asb.zoom_wheel_step(.5, .5), (-1, 0.0))
        self.assertEqual(asb.zoom_wheel_step(0.0, 39, True), (0, 39))
        self.assertEqual(asb.zoom_wheel_step(39.0, 1, True), (-1, 0.0))
        css = (".asb-column-flow .asb-session { min-height: 22px; font-size: 13px; padding: 2px; }\n"
               ".asb-column-flow.asb-comfortable .asb-session { min-height: 68px; }\n"
               ".asb-column-flow.asb-preferences .asb-x { font-size: 13px; }\n"
               ".asb-tooltip { font-size: 12px; }\n")
        self.assertEqual(asb.zoom_css(css, 100), css)
        self.assertEqual(asb.zoom_css(css, 150),
                         ".asb-column-flow:not(.asb-preferences) .asb-session { min-height: 33px; font-size: 20px; padding: 2px; }\n"
                         ".asb-column-flow.asb-preferences .asb-session { min-height: 22px; font-size: 13px; padding: 2px; }\n"
                         ".asb-column-flow:not(.asb-preferences).asb-comfortable .asb-session { min-height: 102px; }\n"
                         ".asb-column-flow.asb-preferences.asb-comfortable .asb-session { min-height: 68px; }\n"
                         ".asb-column-flow.asb-preferences .asb-x:not(.asb-zoom-none) { font-size: 13px; }\n"
                         ".asb-tooltip:not(.asb-zoom-none) { font-size: 18px; }\n")
        for value in (100, 80, 200):
            self.assertEqual(asb.validate_zoom(value), value)
        for value in (0, 95, 100.0, True, "100", None):
            with self.subTest(value=value), self.assertRaises(ValueError):
                asb.validate_zoom(value)
        with TemporaryDirectory() as directory:
            path = Path(directory) / "layout.json"
            asb.write_layout(path, 240, "compact", zoom=125)
            self.assertEqual((json.loads(path.read_text())["zoom"], asb.read_layout(path)["zoom"]), (125, 125))
            # A save that names no zoom keeps the saved one.
            asb.write_layout(path, 300)
            self.assertEqual(asb.read_layout(path)["zoom"], 125)
            asb.write_layout(path, None, "compact", 100, "absolute", "off", "30m", 100)
            self.assertFalse(path.exists())
            path.write_text(json.dumps({"version": 1, "columnWidth": 240, "zoom": 95}))
            with self.assertRaises(ValueError):
                asb.read_layout(path)

        self.assertEqual(asb.TOOLTIP_WIDTH, 300)
        self.assertEqual(asb.tooltip_path_text("/example/a-b/c_d.e"), "/\u2060example/\u200ba-\u2060b/\u200bc_\u2060d.\u2060e")
        self.assertEqual(asb.tooltip_path_text("/" + "a" * 200), "/\u2060" + "a" * 200)
        self.assertEqual(asb.tooltip_note_text("Asks a question. Open the chat to answer."), "Asks a question. Open the chat to\u00a0answer.")
        # Accessible description keeps plain text without joiners or no-break spaces.
        sample_model = asb.tooltip_model(
            {"id": "x", "provider": "codex", "providerLabel": "Codex", "title": "T", "cwd": "/example/a-b/c_d.e",
             "state": "waiting", "questionPending": True, "questionAttention": True, "pending": True,
             "canOpen": True, "updatedAtMs": NOW - 60_000},
            NOW, Path("/home/example"), "Could not open window.", False, False)
        desc = asb.tooltip_description(sample_model)
        self.assertNotIn("\u2060", desc)
        self.assertNotIn("\u200b", desc)
        self.assertNotIn("\u00a0", desc)

    def test_tooltip_css_is_solid_in_both_palettes_and_keeps_muted_contrast(self):
        loaded = []
        window = object.__new__(Window)
        window.css = SimpleNamespace(load_from_string=lambda text: loaded.append(text))
        window.badge_css = SimpleNamespace(load_from_string=lambda _text: None)
        window.badge_colors, window.row_cache, window.focus_widgets = {}, {}, {}
        window.text_scale, window.board_zoom, window.hover_colors = 1.0, 100, None
        window.card_heights, window.pocket_bottom = (28, 42), 2
        window.caption_px = lambda: 11.0
        window.add_css_class = window.remove_css_class = lambda _name: None
        window.active_filter_chips = lambda: ()
        native = {"background": "#242424", "text": "#ffffff", "accent": "#3584e4", "muted": "#9a9996", "divider": "#383838"}
        window.native_colors = lambda: native
        window.popover_colors = lambda: ("#383838", "#ffffff")
        window.get_application = lambda: None
        window.set_palette(None)
        gnome_css = loaded[-1]
        gnome_rule = re.search(r"tooltip\.background[^{]*\{([^}]*)\}", gnome_css)
        self.assertIsNotNone(gnome_rule)
        self.assertIn("background-color: @popover_bg_color;", gnome_rule.group(1))
        self.assertIn("color: @popover_fg_color;", gnome_rule.group(1))
        self.assertIn("padding: 8px 10px;", gnome_rule.group(1))
        self.assertIn("border-radius: 8px;", gnome_rule.group(1))
        self.assertIn("background-clip: padding-box;", gnome_rule.group(1))
        self.assertNotRegex(gnome_rule.group(1), r"alpha\(|rgba\(")
        gnome_border = re.search(r"border: 1px solid (#[0-9a-f]{6});", gnome_rule.group(1), re.I)
        self.assertIsNotNone(gnome_border)
        gnome_hover = asb.mix_color(native["background"], native["text"], .07)
        self.assertGreaterEqual(asb.contrast(gnome_border.group(1), native["background"]), 3.0)
        self.assertGreaterEqual(asb.contrast(gnome_border.group(1), gnome_hover), 3.0)
        # Type, path line-height, state word weight, and footer alignment rules.
        self.assertRegex(gnome_css, r"\.asb-tooltip \.asb-tooltip-title[^{]*\{[^}]*font-weight:\s*600;")
        self.assertRegex(gnome_css, r"\.asb-tooltip \.asb-tooltip-path[^{]*\{[^}]*line-height:\s*1\.25;")
        self.assertRegex(gnome_css, r"\.asb-tooltip \.asb-tooltip-state-word[^{]*\{[^}]*font-weight:\s*600;")
        self.assertRegex(gnome_css, r"\.asb-tooltip \.asb-tooltip-footer > flowboxchild[^{]*\{[^}]*padding:\s*0;\s*margin:\s*0;")

        blue = {"background": "#10141c", "text": "#e8eaee", "accent": "#7cc4ff", "muted": "#9aa4b2", "divider": "#232a36"}
        window.set_palette(blue)
        custom_css = loaded[-1]
        custom_rule = re.search(r"tooltip\.background[^{]*\{([^}]*)\}", custom_css)
        self.assertIsNotNone(custom_rule)
        expected_surface = asb.mix_color(blue["background"], blue["text"], .06)
        blue_hover = asb.highlight_color(blue)
        expected_border = asb.edge_color(expected_surface, blue["text"], .15, (blue["background"], blue_hover))
        self.assertIn(f"background-color: {expected_surface};", custom_rule.group(1))
        self.assertIn(f"color: {blue['text']};", custom_rule.group(1))
        self.assertIn(f"border: 1px solid {expected_border};", custom_rule.group(1))
        self.assertIn("padding: 8px 10px;", custom_rule.group(1))
        self.assertIn("border-radius: 8px;", custom_rule.group(1))
        self.assertIn("background-clip: padding-box;", custom_rule.group(1))
        self.assertNotRegex(custom_rule.group(1), r"alpha\(|rgba\(")
        self.assertGreaterEqual(asb.contrast(expected_border, blue["background"]), 3.0)
        self.assertGreaterEqual(asb.contrast(expected_border, blue_hover), 3.0)
        muted_match = re.search(r"\.asb-tooltip\.asb-custom \.asb-tooltip-muted[^{]*\{ color: (#[0-9a-f]{6});", custom_css, re.I)
        self.assertIsNotNone(muted_match)
        self.assertGreaterEqual(asb.contrast(muted_match.group(1), expected_surface), 4.5)
        # Custom tooltip separator is mixed toward muted text to at least 1.6:1 on the tooltip surface.
        sep_match = re.search(r"\.asb-tooltip\.asb-custom separator[^{]*\{ background: (#[0-9a-f]{6});", custom_css, re.I)
        self.assertIsNotNone(sep_match)
        self.assertGreaterEqual(asb.contrast(sep_match.group(1), expected_surface), 1.6)
        # Padding and border-radius scale with board zoom.
        window.board_zoom = 150
        window.set_palette(blue)
        zoomed_rule = re.search(r"tooltip\.background[^{]*\{([^}]*)\}", loaded[-1])
        self.assertIsNotNone(zoomed_rule)
        self.assertIn("padding: 12px 15px;", zoomed_rule.group(1))
        self.assertIn("border-radius: 12px;", zoomed_rule.group(1))
        window.board_zoom = 100
        # On a mid-tone popover surface, the GNOME tooltip muted fraction rises above .72 to keep at least 4.5:1.
        window.popover_colors = lambda: ("#686868", "#ffffff")
        window.set_palette(None)
        gnome_muted = re.search(r"\.asb-tooltip \.asb-tooltip-muted[^{]*\{ color: mix\(@popover_bg_color, @popover_fg_color, ([0-9.]+)\);", loaded[-1])
        self.assertIsNotNone(gnome_muted)
        fraction = float(gnome_muted.group(1))
        self.assertGreater(fraction, .72)
        self.assertGreaterEqual(asb.contrast(asb.mix_color("#686868", "#ffffff", fraction), "#686868"), 4.5)

    def test_row_actions_keep_the_target_and_post_to_the_session_route(self):
        window = object.__new__(Window)
        window.base = "http://127.0.0.1:1"
        window.closed, window.session_actions, window.focus_widgets = False, set(), {}
        window.get_focus = window.focus_key = lambda: None
        window.visible_rows = lambda: [{"id": "first", "pinned": True}, {"id": "known/session", "pinned": True},
                                       {"id": "last", "pinned": True}, {"id": "plain"}]
        target = SimpleNamespace(get_string=lambda: "known/session")
        request, dispatch = Mock(), Mock()
        with patch.dict(SCOPE, {"request_async": request, "GLib": SimpleNamespace(idle_add=dispatch)}):
            for name, action, body in (("mark-read", "mark-read", None),
                                      ("mark-unread", "mark-unread", None),
                                      ("pin", "pin", None), ("unpin", "unpin", None),
                                      ("pin-up", "move-pin", {"targetId": "first", "placement": "before"}),
                                      ("pin-down", "move-pin", {"targetId": "last", "placement": "after"})):
                with self.subTest(action=name):
                    request.reset_mock()
                    window.session_actions.clear()
                    window.row_action(None, target, name)
                    request.assert_called_once()
                    base, route, callback, actual_dispatch, method, actual_body = request.call_args.args
                    self.assertEqual((base, route, actual_dispatch, method, actual_body),
                                     (window.base, "/api/threads/known%2Fsession/" + action,
                                      dispatch, "POST", body))
                    self.assertTrue(callable(callback))
            request.reset_mock()
            window.visible_rows = lambda: [{"id": "known/session", "pinned": True}, {"id": "plain"}]
            window.row_action(None, target, "pin-up")
            window.row_action(None, target, "pin-down")
            request.assert_not_called()

    def test_source_token_header_only_on_source_posts_with_a_token(self):
        token = "ab" * 32
        for value, route, method, expected in ((token, "/api/sources", "POST", token),
                                               (token, "/api/sources/one/remove", "POST", token),
                                               (token, "/api/sources", "GET", None),
                                               (token, "/api/dashboard", "GET", None),
                                               (token, "/api/sourcesx", "POST", None),
                                               (token, "/api/threads/a/pin", "POST", None),
                                               ("", "/api/sources", "POST", None)):
            with self.subTest(route=route, method=method, token=bool(value)):
                transport = Mock(open=Mock(side_effect=OSError("closed")))
                with patch.dict(SCOPE, {"LOCAL_HTTP": transport, "SOURCE_TOKEN": value}):
                    with self.assertRaises(RuntimeError) as caught:
                        SCOPE["request_json"]("http://127.0.0.1:1", route, method, {})
                self.assertEqual(transport.open.call_args.args[0].get_header("X-asb-source-token"), expected)
                self.assertNotIn(token, str(caught.exception))
        source = SOURCE.read_text()
        # The environment is read once (a board started by hand). The token is used in the header rule (3 lines), in report_ui and the final UI report, and in the
        # launcher start and reconnect, which set it (a global statement and the assignment each) from stdin.
        self.assertEqual(source.count("ASB_SOURCE_TOKEN"), 1)
        self.assertEqual(source.count("SOURCE_TOKEN"), 10)

    @staticmethod
    def theme_window(path):
        window = object.__new__(Window)
        colors = {"background": "#0f0f0f", "text": "#f6f5f4", "accent": "#cccccc", "muted": "#aaaaaa", "divider": "#444444"}
        window.theme_path, window.syncing_theme = path, False
        mode = window.theme_mode = SimpleNamespace(selected=0)
        mode.get_selected = lambda: mode.selected
        mode.set_selected = lambda value: setattr(mode, "selected", value)
        window.rgba = window.hex_color = lambda value: value
        window.native_colors = lambda: dict(colors)
        window.theme_error, window.set_palette, window.publish_palette = Mock(), Mock(), Mock()
        window.color_buttons = {}
        for key, color in colors.items():
            picker = SimpleNamespace(color=color)
            picker.get_rgba = lambda picker=picker: picker.color
            def set_rgba(value, picker=picker):
                picker.color = value
                window.theme_color_changed(picker, None)
            picker.set_rgba = set_rgba
            window.color_buttons[key] = picker
        return window, colors

    def test_invalid_theme_and_write_or_reset_failure_keep_saved_and_applied_colors(self):
        with TemporaryDirectory(prefix="asb-theme-test-") as temporary:
            window, colors = self.theme_window(Path(temporary) / "theme.json")
            window.theme_mode.set_selected(1)
            window.apply_theme()
            saved = window.theme_path.read_bytes()
            window.set_palette.reset_mock()
            for key, value in (("background", "#ffffff"), ("text", "#333333"), ("muted", "#333333"),
                               ("accent", "#333333"), ("divider", "#12345")):
                window.set_theme_pickers({**colors, key: value})
                window.apply_theme()
                window.set_palette.assert_not_called()
                self.assertEqual(window.theme_path.read_bytes(), saved)
                window.theme_error.add_css_class.assert_called_with("warning")
                self.assertTrue(window.theme_error.set_label.call_args.args[0])
            window.set_theme_pickers({**colors, "background": "#121212"})
            with patch.object(Path, "replace", side_effect=OSError("synthetic write failure")):
                window.apply_theme()
            window.set_palette.assert_not_called()
            self.assertEqual(window.theme_path.read_bytes(), saved)
            self.assertEqual(list(window.theme_path.parent.glob(".asb-*")), [])
            window.theme_error.set_label.assert_called_with("synthetic write failure")
            with patch.object(Path, "unlink", side_effect=OSError("synthetic reset failure")):
                window.reset_theme()
            window.set_palette.assert_not_called()
            self.assertEqual(window.theme_mode.selected, 1)
            self.assertEqual(window.theme_path.read_bytes(), saved)
            window.theme_error.set_label.assert_called_with("Cannot reset the ASB theme. Check its config folder.")

    def test_a_list_reply_trims_the_heap_once_a_minute_on_linux(self):
        find = SCOPE["find_malloc_trim"]
        trim = Mock()
        ctypes = SimpleNamespace(CDLL=Mock(return_value=SimpleNamespace(malloc_trim=trim)))
        with patch.dict(sys.modules, {"ctypes": ctypes}):
            self.assertIs(find("linux"), trim)
            ctypes.CDLL.assert_called_once_with(None)
            for system in ("win32", "darwin"):
                self.assertIsNone(find(system))
            ctypes.CDLL.assert_called_once_with(None)
        for libc in (SimpleNamespace(), SimpleNamespace(malloc_trim=None)):
            with patch.dict(sys.modules, {"ctypes": SimpleNamespace(CDLL=Mock(return_value=libc))}):
                self.assertIsNone(find("linux"))
        with patch.dict(sys.modules, {"ctypes": SimpleNamespace(CDLL=Mock(side_effect=OSError("No C library")))}):
            self.assertIsNone(find("linux"))

        timers = {}
        def timeout(seconds, callback):
            timers[len(timers) + 1] = (seconds, callback)
            return len(timers)
        glib = SimpleNamespace(timeout_add_seconds=Mock(side_effect=timeout), source_remove=Mock(), idle_add=Mock())
        def board():
            window = object.__new__(Window)
            window.preferences_window = None
            window.closed = window.refresh_queued = window.snapshot_pending = False
            window.dashboard, window.signature = {}, []
            window.refresh_interval_ms, window.timer = 5000, None
            window.refresh_button = SimpleNamespace(set_sensitive=Mock())
            window.set_notice = window.sync_unread_setting = window.update_clock = window.report_ui = Mock()
            return window
        window = board()
        with patch.dict(SCOPE, {"GLib": glib, "MALLOC_TRIM": trim}):
            # A 304 (no list) and an error start no timer.
            window.apply_dashboard(None, None)
            window.apply_dashboard(None, "Cannot load sessions")
            self.assertEqual(timers, {})
            # Two lists in one minute start one timer.
            window.apply_dashboard({"threads": []}, None)
            window.apply_dashboard({"threads": []}, None)
            self.assertEqual(list(timers), [1])
            self.assertEqual(timers[1][0], 60)
            self.assertEqual(window.heap_trim, 1)
            self.assertFalse(timers[1][1]())
            trim.assert_called_once_with(0)
            self.assertIsNone(window.heap_trim)
            window.apply_dashboard(None, None)
            self.assertEqual(list(timers), [1])
            window.apply_dashboard({"threads": []}, None)
            self.assertEqual((list(timers), window.heap_trim), ([1, 2], 2))
            # Closing the window removes the pending timer.
            window.events, window.get_display, window.css, window.badge_css = Mock(), Mock(), object(), object()
            window.list_body = Mock()
            window.clock_timer = window.geometry_idle = window.notice_timer = window.surface_signal = window.context_menu = None
            window.focus_widgets, window.row_cache = {}, {}
            with patch.dict(SCOPE, {"Gtk": SimpleNamespace(StyleContext=Mock())}):
                self.assertFalse(window.on_close())
            glib.source_remove.assert_any_call(2)
            self.assertIsNone(window.heap_trim)
        trim.assert_called_once_with(0)
        # Without malloc_trim (another system or C library) a list starts no timer.
        window = board()
        with patch.dict(SCOPE, {"GLib": glib, "MALLOC_TRIM": None}):
            window.apply_dashboard({"threads": []}, None)
        self.assertEqual((list(timers), window.heap_trim), ([1, 2], None))

    def test_absolute_reference_fallback_and_reasons(self):
        full = "asb:1/0123456789abcdef/codex/" + "f" * 32 + "/codex:123e4567-e89b-12d3-a456-426614174000"
        def off(code, **extra):
            return asb.absolute_reference({"referenceUnavailable": code, **extra})
        self.assertEqual(off("unknown-source"), (None, "ASB does not know the profile of this session."))
        self.assertEqual(off("unknown-source", remote=True, machineName="Desk")[1], "Desk did not send the profile of this session.")
        self.assertEqual(off("old-peer", remote=True, machineName="Desk")[1], "Desk has an older ASB. Update ASB on that machine.")
        self.assertEqual(off("no-machine-identity")[1], "This computer has no ASB machine ID. Run asb doctor.")
        self.assertEqual(off("ambiguous-source"), (None, "More than one profile reads this session. ASB cannot pick one."))
        self.assertEqual(off("invalid-app-id"), (None, "This session has an ID in a form that ASB does not know."))
        self.assertEqual(off("unsupported-type"), (None, "This version of ASB does not know this app. Update ASB on this machine."))
        fallback = "ASB cannot make a full reference for this session."
        self.assertEqual(off("new-code"), (None, fallback))
        self.assertEqual(off(["list"]), (None, fallback))
        self.assertEqual(asb.absolute_reference({}), (None, "The ASB engine is older. Quit ASB and start it again."))
        for bad in ("asb:0123/a b", "asb:0123/a\nb", "", "a" * 385, "asb:0123/\u00e9", "\ud800", None, 7):
            self.assertEqual(asb.absolute_reference({"reference": bad}), (None, fallback), repr(bad))
            self.assertEqual(asb.absolute_reference({"compactReference": bad, "reference": full}), (full, None), repr(bad))
            self.assertEqual(asb.absolute_reference({"compactReference": bad}), (None, fallback), repr(bad))
            self.assertEqual(off("unknown-source", compactReference=bad), (None, "ASB does not know the profile of this session."))

class NativeIOAuditChecks(unittest.TestCase):
    def test_event_stream_survives_silence_and_closes_live_blocked_read(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
        import time

        headers_sent, send_event, received, release = (threading.Event() for _ in range(4))
        requests, connections = [], []
        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"
            def do_GET(self):
                requests.append(self.path)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.end_headers()
                self.wfile.flush()
                headers_sent.set()
                if send_event.wait(2):
                    try:
                        self.wfile.write(b'event: dashboard\ndata: {"reason":"source-dirty"}\n\n')
                        self.wfile.flush()
                    except OSError:
                        return
                    release.wait(2)
            def log_message(self, *_args):
                pass

        connection_class = SCOPE["HTTPConnection"]
        def short_connection(*args, **kwargs):
            kwargs["timeout"] = .05
            connection = connection_class(*args, **kwargs)
            connections.append(connection)
            return connection

        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server_thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
            server_thread.start()
            with patch.dict(SCOPE, {"HTTPConnection": short_connection}):
                stream = SCOPE["EventStream"](f"http://127.0.0.1:{server.server_port}", received.set,
                                              lambda callback: callback())
                try:
                    self.assertTrue(headers_sent.wait(1))
                    self.assertFalse(received.wait(.15))
                    self.assertIsNotNone(stream.socket)
                    self.assertIsNone(stream.socket.gettimeout())
                    send_event.set()
                    self.assertTrue(received.wait(1))
                    self.assertEqual(requests, ["/api/events"])
                    self.assertEqual(len(connections), 1)
                    started = time.monotonic()
                    stream.close()
                    stream.worker.join(.5)
                    self.assertFalse(stream.worker.is_alive())
                    self.assertLess(time.monotonic() - started, .5)
                finally:
                    stream.close()
                    send_event.set()
                    release.set()
                    stream.worker.join(1)
                    server.shutdown()
                    server_thread.join(1)

    def test_config_paths_use_home_when_xdg_config_home_is_empty(self):
        assignments = [node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name == "config_dir"
                       or isinstance(node, ast.Assign)
                       and any(isinstance(target, ast.Name) and target.id in ("THEME_PATH", "LAYOUT_PATH")
                               for target in node.targets)]
        code = compile(ast.Module(body=assignments, type_ignores=[]), str(SOURCE), "exec")
        with TemporaryDirectory() as directory:
            home = Path(directory) / "synthetic-home"
            for config in (None, "", str(Path(directory) / "synthetic-config")):
                environment = {"HOME": str(home)}
                if config is not None:
                    environment["XDG_CONFIG_HOME"] = config
                with self.subTest(config=config), patch.dict(SCOPE["os"].environ, environment, clear=True):
                    scope = {"Path": Path, "os": SCOPE["os"], "ntpath": SCOPE["ntpath"]}
                    exec(code, scope)
                    base = Path(config) if config else home / ".config"
                    self.assertEqual(scope["THEME_PATH"], base / "asb" / "theme.json")
                    self.assertEqual(scope["LAYOUT_PATH"], base / "asb" / "layout.json")

    def test_config_dir_uses_appdata_on_windows_and_keeps_the_linux_folder(self):
        roaming = "C:\\Users\\me\\AppData\\Roaming"
        with TemporaryDirectory() as directory, patch.dict(SCOPE["os"].environ, {"HOME": str(Path(directory) / "synthetic-home")}):
            home = Path.home()
            for environment, os_name, expected in (
                    ({"APPDATA": roaming}, "nt", PureWindowsPath(roaming, "asb")),
                    ({"APPDATA": roaming, "XDG_CONFIG_HOME": "/xdg"}, "nt", PureWindowsPath(roaming, "asb")),
                    ({"APPDATA": "Roaming"}, "nt", PureWindowsPath(home, "AppData", "Roaming", "asb")),
                    ({}, "nt", PureWindowsPath(home, "AppData", "Roaming", "asb")),
                    ({"APPDATA": roaming}, "posix", PureWindowsPath(home, ".config", "asb")),
                    ({"XDG_CONFIG_HOME": "/xdg"}, "posix", PureWindowsPath("/xdg", "asb")),
                    ({"XDG_CONFIG_HOME": "relative"}, "posix", PureWindowsPath("relative", "asb")),
                    ({"XDG_CONFIG_HOME": ""}, "posix", PureWindowsPath(home, ".config", "asb"))):
                with self.subTest(environment=environment, os_name=os_name):
                    self.assertEqual(str(PureWindowsPath(SCOPE["config_dir"](environment, os_name))), str(expected))
        self.assertEqual(SCOPE["config_dir"]({"XDG_CONFIG_HOME": "/xdg"}, "posix"), Path("/xdg/asb"))

    def test_tooltip_path_shortens_a_windows_or_a_linux_home(self):
        for home, path, expected in (
                ("/home/me", "/home/me", "~"),
                ("/home/me", "/home/me/src/ASB", "~/src/ASB"),
                ("/home/me", "/home/meow/src", "/home/meow/src"),
                ("/home/me", "/home/me\\src", "/home/me\\src"),
                ("C:\\Users\\me", "C:\\Users\\me", "~"),
                ("C:\\Users\\me", "C:\\Users\\me\\src\\ASB", "~\\src\\ASB"),
                ("C:\\Users\\me", "C:\\Users\\meow", "C:\\Users\\meow"),
                ("C:\\Users\\me", "C:\\Users\\meow\\src", "C:\\Users\\meow\\src"),
                ("C:\\Users\\me", "D:\\Users\\me\\src", "D:\\Users\\me\\src")):
            with self.subTest(home=home, path=path):
                model = SCOPE["tooltip_model"]({"cwd": path}, 0, home)
                self.assertEqual((model["path"], model["full_path"]), (expected, path))

    def test_main_registers_the_unix_signals_only_off_windows(self):
        main = next(node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name == "main")
        code = compile(ast.Module(body=[main], type_ignores=[]), str(SOURCE), "exec")
        for os_name, calls in (("posix", 2), ("nt", 0)):
            scope = {"os": SimpleNamespace(name=os_name), "signal": SCOPE["signal"], "sys": SimpleNamespace(argv=["asb"]),
                     "GLib": Mock(), "unix_signal_add": Mock(), "local_base_url": lambda value: "http://127.0.0.1:1",
                     "SwitchboardApplication": Mock(), "LAUNCHER_START": None}
            exec(code, scope)
            with self.subTest(os_name=os_name):
                scope["main"]()
                self.assertEqual(scope["unix_signal_add"].call_count, calls)
                scope["SwitchboardApplication"].return_value.run.assert_called_once_with(["asb"])

    def test_board_launcher_picks_the_cache_folder_for_the_system(self):
        launcher = ast.parse((SOURCE.parent / "asb-board.py").read_text())
        choice = next(node for node in launcher.body if isinstance(node, ast.If))
        code = compile(ast.Module(body=[choice], type_ignores=[]), "asb-board.py", "exec")
        local = "C:\\Users\\me\\AppData\\Local"
        with TemporaryDirectory() as directory, patch.dict(SCOPE["os"].environ, {"HOME": str(Path(directory) / "synthetic-home")}):
            home = Path.home()
            for os_name, environment, expected in (
                    ("nt", {"LOCALAPPDATA": local}, PureWindowsPath(local, "asb", "cache", "pycache")),
                    ("nt", {"LOCALAPPDATA": "Local"}, PureWindowsPath(home, "AppData", "Local", "asb", "cache", "pycache")),
                    ("nt", {}, PureWindowsPath(home, "AppData", "Local", "asb", "cache", "pycache")),
                    ("posix", {"XDG_CACHE_HOME": "/xdg", "LOCALAPPDATA": local}, PureWindowsPath("/xdg", "asb", "pycache")),
                    ("posix", {"XDG_CACHE_HOME": "relative"}, PureWindowsPath(home, ".cache", "asb", "pycache")),
                    ("posix", {}, PureWindowsPath(home, ".cache", "asb", "pycache"))):
                with self.subTest(os_name=os_name, environment=environment):
                    path_rules = SCOPE["ntpath"] if os_name == "nt" else SCOPE["os"].path
                    scope = {"Path": Path, "os": SimpleNamespace(name=os_name, environ=environment, path=path_rules)}
                    exec(code, scope)
                    self.assertEqual(str(PureWindowsPath(scope["cache"])), str(expected))

    def test_dashboard_tag_is_sent_only_for_dashboard_reads_and_304_is_not_an_error(self):
        import io
        base, sent = "http://127.0.0.1:1", []
        class Reply(io.BytesIO):
            headers = {}
        def transport(tag=None, status=200):
            def open_request(request, timeout):
                sent.append(request)
                if status != 200:
                    raise SCOPE["HTTPError"](request.full_url, status, "Synthetic", {}, io.BytesIO())
                reply = Reply(b'{"threads": [], "changed": true}')
                reply.headers = {"ETag": tag} if tag else {}
                return reply
            return {"LOCAL_HTTP": SimpleNamespace(open=open_request)}
        request = SCOPE["request_json"]
        with patch.dict(SCOPE, transport('"b"')):
            for route in ("/api/dashboard", "/api/dashboard?force=1"):
                etag = ['"a"']
                self.assertEqual(request(base, route, etag=etag)["threads"], [])
                self.assertEqual(sent[-1].get_header("If-none-match"), '"a"')
                self.assertEqual(etag, ['"b"'])
            etag = [None]
            request(base, "/api/dashboard", etag=etag)
            self.assertFalse(sent[-1].has_header("If-none-match"))
            self.assertEqual(etag, ['"b"'])
            for arguments in ((base, "/api/dashboard"), (base, "/api/sources", "GET", None, ['"a"']),
                              (base, "/api/dashboard", "POST", None, ['"a"'])):
                request(*arguments)
                self.assertFalse(sent[-1].has_header("If-none-match"))
        with patch.dict(SCOPE, transport()):
            etag = ['"a"']
            request(base, "/api/dashboard", etag=etag)
            self.assertEqual(etag, [None])
        with patch.dict(SCOPE, transport(status=304)):
            etag, received = ['"a"'], []
            self.assertIsNone(request(base, "/api/dashboard", etag=etag))
            self.assertEqual(etag, ['"a"'])
            REQUEST_ASYNC(base, "/api/dashboard", None, lambda *args: received.append(args), "GET", None, etag).join(1)
            self.assertEqual(received, [(None, None, None)])
            for arguments in ((base, "/api/dashboard"), (base, "/api/dashboard", "GET", None, [None]),
                              (base, "/api/sources", "GET", None, ['"a"'])):
                with self.assertRaises(RuntimeError):
                    request(*arguments)
        with patch.dict(SCOPE, transport(status=500)):
            etag = ['"a"']
            with self.assertRaisesRegex(RuntimeError, "Cannot load sessions"):
                request(base, "/api/dashboard", etag=etag)
            self.assertEqual(etag, ['"a"'])

    def polling_window(self):
        window = object.__new__(Window)
        window.preferences_window = None
        window.base, window.dashboard, window.signature, window.dashboard_etag = "http://127.0.0.1:1", None, None, None
        window.closed = window.loading = window.refresh_queued = window.refresh_force_queued = window.snapshot_pending = False
        window.refresh_interval_ms, window.clock_interval = 5000, 60
        window.events = SimpleNamespace(connected=False)
        window.refresh_button, window.sync_unread_setting, window.set_notice, window.update_clock, window.render, window.count = \
            (Mock() for _ in range(6))
        return window

    def test_unchanged_poll_changes_no_state_and_replaced_dashboard_drops_the_tag(self):
        window, requests, pending = self.polling_window(), [], []
        widgets = (window.sync_unread_setting, window.set_notice, window.update_clock, window.render, window.count)
        def reply(dashboard, error, tag=None):
            _base, route, callback, _dispatch, method, body, etag = requests.pop()
            self.assertEqual((method, body), ("GET", None))
            # A read before the first fresh list also asks for the engine's saved list.
            self.assertEqual(route, "/api/dashboard?stale=1" if window.dashboard is None else "/api/dashboard")
            sent, etag[0] = etag[0], tag if dashboard else etag[0]
            callback(dashboard, error)
            return route, sent
        glib = SimpleNamespace(idle_add=lambda callback, *args: pending.append((callback, args)))
        with patch.dict(SCOPE, {"request_async": lambda *args: requests.append(args), "GLib": glib}):
            first = {"threads": [{"id": "a", "state": "idle"}]}
            window.tick()
            self.assertEqual(reply(first, None, '"one"'), ("/api/dashboard?stale=1", None))
            self.assertIs(window.dashboard, first)
            self.assertEqual(window.dashboard_etag, '"one"')
            window.render.assert_called_once_with()
            for widget in widgets:
                widget.reset_mock()
            before = dict(vars(window))
            window.tick()
            self.assertTrue(window.loading)
            window.source_changed()
            self.assertEqual(reply(None, None), ("/api/dashboard", '"one"'))
            self.assertEqual(vars(window), before)
            for widget in widgets:
                self.assertEqual(widget.mock_calls, [])
            callback, args = pending.pop()
            self.assertEqual((callback, args), (window.refresh, (False,)))
            callback(*args)
            self.assertEqual(reply(None, "Cannot load sessions"), ("/api/dashboard", '"one"'))
            self.assertIs(window.dashboard, first)
            self.assertIsNone(window.dashboard_etag)
            window.set_notice.assert_called_once_with("Cannot load sessions")
            window.count.set_label.assert_not_called()
            window.tick()
            second = {"threads": [{"id": "b", "state": "idle"}]}
            self.assertEqual(reply(second, None, '"two"'), ("/api/dashboard", None))
            self.assertIs(window.dashboard, second)
            window.tick()
            self.assertEqual(reply(dict(second), None), ("/api/dashboard", '"two"'))
            self.assertIsNone(window.dashboard_etag)
            window.tick()
            self.assertEqual(reply(second, None, '"three"'), ("/api/dashboard", None))
            self.assertEqual((pending, window.refresh_button.mock_calls), ([], []))

            window.refresh = Mock()
            window.syncing_unread_setting = window.unread_setting_loading = False
            window.persistent_unread, window.unread_setting_error = Mock(), Mock()
            window.change_unread_setting()
            posted = {"threads": []}
            requests.pop()[2]({"changed": True, "persistentUnread": True, "dashboard": posted}, None)
            self.assertIs(window.dashboard, posted)
            self.assertIsNone(window.dashboard_etag)
            window.refresh.assert_called_once_with(True)
            window.dashboard_etag = '"four"'
            window.session_actions, window.focus_widgets, window.open_errors = set(), {}, {}
            window.get_focus = window.focus_key = lambda: None
            window.session_action("a", "pin")
            requests.pop()[2](None, "Cannot change this session.")
            self.assertEqual(window.dashboard_etag, '"four"')
            window.session_action("a", "pin")
            requests.pop()[2]({"changed": True, "pinnedOrder": []}, None)
            self.assertIsNone(window.dashboard_etag)
            self.assertEqual(window.refresh.call_count, 2)

class SavedListChecks(unittest.TestCase):
    """The board with the engine's saved list: the loading line, no seen or Pending change, no sound, and the first
    request asks with stale=1 until the first fresh list."""

    def board(self):
        window = object.__new__(Window)
        window.preferences_window = None
        window.base, window.dashboard, window.signature, window.dashboard_etag = "http://127.0.0.1:1", None, None, None
        window.closed = window.loading = window.refresh_queued = window.refresh_force_queued = window.snapshot_pending = False
        window.refresh_interval_ms, window.clock_interval, window.engine_generation = 5000, 60, 0
        window.events = SimpleNamespace(connected=False)
        window.sources_revision = None
        window.loading = True
        window.loading_line = SimpleNamespace(text="", set_label=lambda value: setattr(window.loading_line, "text", value),
                                              set_visible=lambda value: setattr(window.loading_line, "shown", value),
                                              set_vexpand=lambda value: None)
        window.scroll = SimpleNamespace(set_visible=lambda value: None)
        window.refresh_button = SimpleNamespace(set_sensitive=lambda value: None)
        window.sync_unread_setting, window.set_notice, window.update_clock, window.render, window.report_ui = (Mock() for _ in range(5))
        window.play_messages = Mock()
        window.message_seen = None
        window.heap_trim = None
        return window

    def reply(self, window, dashboard, error=None, tag=None):
        window.apply_dashboard(dashboard, error, [tag], False)
        self.assertFalse(window.loading)

    def saved(self, **values):
        return {"savedAtMs": time.time() * 1000 - 1_000, "stale": True, "threads": [{"id": "saved", "state": "idle", "pending": True}],
                **values}

    def test_the_loading_line_shows_with_no_list_and_hides_with_the_first_list(self):
        window = self.board()
        self.assertIsNone(window.dashboard)
        self.reply(window, self.saved())
        self.assertTrue(window.saved_dashboard())
        self.assertTrue(window.loading_line.shown)
        self.assertNotIn("list from", window.loading_line.text)
        self.reply(window, {"threads": [{"id": "fresh", "state": "idle"}]})
        self.assertFalse(window.saved_dashboard())
        self.assertFalse(window.loading_line.shown)

    def test_loading_line_stays_visible_after_a_saved_list_refresh_error(self):
        window = self.board()
        saved = self.saved()
        self.reply(window, saved, tag='"saved"')
        self.reply(window, None, "Cannot load sessions")
        self.assertIs(window.dashboard, saved)
        self.assertIsNone(window.dashboard_etag)
        self.assertTrue(window.loading_line.shown)
        window.set_notice.assert_called_with("Cannot load sessions")
        self.reply(window, {"threads": [{"id": "fresh", "state": "idle"}]})
        self.assertFalse(window.loading_line.shown)

    def test_a_saved_list_plays_no_sound_and_no_message_and_the_next_fresh_list_is_silent(self):
        window = self.board()
        window.ui_client_id = "made-up"
        played = []
        with patch.dict(SCOPE, {"play_board_sound": played.append}):
            self.reply(window, self.saved())
            # The message play and the board sound are both skipped for a saved list.
            window.play_messages.assert_not_called()
            window.sound_event("done.wav", "made-up")
        self.assertEqual(played, [])
        self.reply(window, {"threads": [{"id": "fresh", "state": "idle"}],
                            "messages": [{"from": "fresh", "to": "fresh", "atMs": time.time() * 1000}]})
        window.play_messages.assert_not_called()
        # The first fresh list is the message baseline: the next list can play again.
        self.assertIsNotNone(window.message_seen)
        with patch.dict(SCOPE, {"play_board_sound": played.append}):
            window.sound_event("done.wav", "made-up")
        self.assertEqual(played, ["done.wav"])
        # With Sounds off in Preferences > Appearance, this board plays nothing.
        window.sounds = False
        with patch.dict(SCOPE, {"play_board_sound": played.append}):
            window.sound_event("done.wav", "made-up")
        self.assertEqual(played, ["done.wav"])

    def test_no_seen_or_read_report_from_a_saved_reply(self):
        window = self.board()
        posts = []
        def request(_base, route, *_args, **kwargs):
            posts.append(route)
        with patch.dict(SCOPE, {"request_async": request}):
            self.reply(window, self.saved())
        # The reply registers the window (report_ui) and sends no mark-read, mark-unread, or row seen report.
        self.assertIsNone(window.message_seen)
        self.assertTrue(window.report_ui.called)
        self.assertEqual(posts, [])

    def test_a_stream_connection_after_the_first_scan_refreshes_a_saved_list_at_once(self):
        window, requests = self.board(), []
        window.loading = False
        window.apply_dashboard = Mock(return_value=False)
        window.source_changed = Window.source_changed.__get__(window)
        window.sync_tick = Mock()
        window.dashboard = self.saved()
        with patch.dict(SCOPE, {"request_async": lambda *args: requests.append(args), "GLib": SimpleNamespace(idle_add=lambda callback, *args: None)}):
            # The stream calls back after the first scan ended; a saved list then asks again at once with stale=1.
            window.refresh_queued = False
            window.dashboard_etag = '"stale-x"'
            window.stream_connected()
            self.assertIsNone(window.dashboard_etag)
            # The read goes out at once; with the engine's scan in flight it would wait in the queue instead.
            self.assertEqual(requests[-1][1], "/api/dashboard?stale=1")
        # A fresh list keeps its tag and needs no read on the connection.
        window2 = self.board()
        window2.loading, window2.dashboard = False, {"threads": [{"id": "fresh"}]}
        window2.dashboard_etag = '"fresh"'
        window2.refresh_queued = False
        window2.sync_tick = Mock()
        reads = []
        with patch.dict(SCOPE, {"request_async": lambda *args: reads.append(args), "GLib": SimpleNamespace(idle_add=lambda callback, *args: None)}):
            window2.stream_connected()
        # A fresh list keeps its tag and takes the usual read of a connection, with no stale query.
        self.assertEqual((window2.dashboard_etag, reads[-1][1]), ('"fresh"', "/api/dashboard"))

    def test_the_first_request_has_stale_and_a_later_one_does_not(self):
        window, requests, pending = self.board(), [], []
        window.loading = False
        window.apply_dashboard = Mock(return_value=False)
        with patch.dict(SCOPE, {"request_async": lambda *args: requests.append(args), "GLib": SimpleNamespace(idle_add=lambda callback, *args: None)}):
            window.refresh()
            self.assertEqual(requests[-1][1], "/api/dashboard?stale=1")
            window.loading = False
            window.dashboard = {"threads": [{"id": "fresh"}]}
            window.refresh(True)
            self.assertEqual(requests[-1][1], "/api/dashboard?force=1")
            window.loading = False
            window.dashboard = {"threads": [{"id": "fresh"}]}
            window.refresh()
            self.assertEqual(requests[-1][1], "/api/dashboard")
            window.loading = False
            window.dashboard = self.saved()
            window.refresh()
            self.assertEqual(requests[-1][1], "/api/dashboard?stale=1")


class BoardStartChecks(unittest.TestCase):
    """The board starts before the engine is ready (the address argument "-"): the address comes on stdin, the first dashboard loads at
    once in a thread, and the Preferences window is made on its first use."""
    TOKEN = "ab" * 32
    BASE = "http://127.0.0.1:4629"

    def line(self, **values):
        return json.dumps({"url": self.BASE, "token": self.TOKEN, **values}).encode() + b"\n"

    def start(self, data, fetch=None):
        """A LauncherStart that reads data from a real pipe; the end of the data is the end of the input."""
        read, write = os.pipe()
        os.write(write, data)
        os.close(write)
        start = SCOPE["LauncherStart"](read, fetch or Mock(return_value={"threads": []}))
        def close_reader():
            start.worker.join(5)
            os.close(read)
        self.addCleanup(close_reader)
        return start

    def outcome(self, start):
        done, got = threading.Event(), []
        start.deliver(lambda *args: (got.append(args), done.set()), lambda callback, *args: callback(*args))
        self.assertTrue(done.wait(5))
        return got

    def test_reconnect_lines_are_delivered_in_order_and_eof_ends_the_reader(self):
        read, write = os.pipe()
        self.addCleanup(os.close, read)
        got, queued = [], []
        start = SCOPE["LauncherStart"](read, Mock(return_value={"threads": []}))
        start.reconnect(lambda *args: got.append(args), lambda callback, *args: queued.append((callback, args)))
        os.write(write, self.line() + b"invalid\n" + b"x" * 5000 + b"\n\xff\n"
                 + self.line(url="http://127.0.0.1:4631", token="new")
                 + self.line(url="http://127.0.0.1:4632", token="incomplete").rstrip(b"\n"))
        os.close(write)
        start.worker.join(5)
        self.assertFalse(start.worker.is_alive())
        self.assertEqual(start.address(), self.BASE)
        self.assertEqual(got, [])
        self.assertEqual(len(queued), 1)
        queued[0][0](*queued[0][1])
        self.assertEqual(got, [("http://127.0.0.1:4631", "new")])

    def test_the_address_line_gives_the_engine_pid_and_the_node_path_only_when_they_are_valid(self):
        address = SCOPE["launcher_address"]
        self.assertEqual(address(self.line(pid=4242, node="/opt/node")), (self.BASE, self.TOKEN, 4242, "/opt/node"))
        # A line of an older launcher has neither: the board then reads later address lines as before.
        self.assertEqual(address(self.line()), (self.BASE, self.TOKEN, None, None))
        for pid, node in ((0, "/opt/node"), (-3, "/opt/node"), (1.5, "/opt/node"), ("4242", "/opt/node"), (True, "/opt/node"),
                          (None, "/opt/node"), (4242, ""), (4242, 7), (4242, None), (4242, ["/opt/node"])):
            with self.subTest(pid=pid, node=node):
                values = address(self.line(pid=pid, node=node))
                self.assertEqual(values[:2], (self.BASE, self.TOKEN))
                self.assertEqual(values[2], pid if type(pid) is int and pid > 0 else None)
                self.assertEqual(values[3], node if isinstance(node, str) and node else None)

    class Helper:
        """A fake subprocess.Popen for the follow helper: it keeps each call and its stdin, and gives output as its stdout (a list
        gives one item per call). A release event holds the stdout read until it is set or the process is killed."""
        def __init__(self, output=b'{"state":"alive"}\n', code=0, release=None):
            self.output, self.code, self.release = output, code, release
            self.calls, self.inputs, self.kills = [], [], 0

        def __call__(self, args, **kwargs):
            helper, written = self, io.BytesIO()
            self.calls.append((args, kwargs))
            output = self.output.pop(0) if isinstance(self.output, list) else self.output
            class Output(io.BytesIO):
                def read(self, size=-1):
                    if helper.release:
                        helper.release.wait(5)
                    return super().read(size)
            class Process:
                returncode = None
                stdin = SimpleNamespace(write=written.write, close=lambda: self.inputs.append(json.loads(written.getvalue())))
                stdout = Output(output)
                def wait(process):
                    process.returncode = helper.code
                def kill(process):
                    helper.kills += 1
                    helper.release.set()
            return Process()

    def follow(self, helper, line=None, close=None):
        """A LauncherStart of a new launcher line whose follow helper is the fake; reconnects and closes land in got."""
        start = self.start(line or self.line(pid=4242, node="/opt/node"))
        start.worker.join(5)
        got = []
        start.reconnect(lambda *args: got.append(("reconnect", *args)), lambda callback, *args: callback(*args),
                        close or (lambda: got.append(("close",))))
        patcher = patch("subprocess.Popen", helper)
        patcher.start()
        self.addCleanup(patcher.stop)
        return start, got

    def wait_follow(self, start, helper, calls):
        deadline = time.monotonic() + 5
        while (len(helper.calls) < calls or start.following) and time.monotonic() < deadline:
            time.sleep(.01)
        self.assertEqual(len(helper.calls), calls)
        self.assertFalse(start.following)

    def test_a_lost_stream_runs_the_follow_helper_once_and_a_moved_engine_reconnects_with_its_pid_for_the_next_loss(self):
        helper = self.Helper(b'{"state":"moved","url":"http://127.0.0.1:4631","token":"new-token","pid":5151}\n')
        with patch.dict(SCOPE, {"SOURCE_TOKEN": ""}):
            start, got = self.follow(helper)
            start.lost()
            self.wait_follow(start, helper, 1)
            args, kwargs = helper.calls[0]
            self.assertEqual(args, ["/opt/node", str(SOURCE.with_name("asb-desktop.mjs")), "--follow"])
            self.assertEqual(kwargs.get("creationflags"), None)
            self.assertEqual(helper.inputs, [{"pid": 4242, "token": self.TOKEN}])
            self.assertEqual(got, [("reconnect", "http://127.0.0.1:4631", "new-token")])
            start.lost()
            self.wait_follow(start, helper, 2)
            self.assertEqual(helper.inputs[1], {"pid": 5151, "token": "new-token"})

    def test_the_follow_helper_on_windows_has_no_console_window(self):
        helper = self.Helper()
        start, _got = self.follow(helper)
        with patch.object(SCOPE["os"], "name", "nt"), patch("subprocess.CREATE_NO_WINDOW", 0x08000000, create=True):
            start.lost()
            self.wait_follow(start, helper, 1)
        self.assertEqual(helper.calls[0][1]["creationflags"], 0x08000000)

    def test_a_quit_from_the_follow_helper_closes_the_board(self):
        helper = self.Helper(b'{"state":"quit"}\n')
        start, got = self.follow(helper)
        start.lost()
        self.wait_follow(start, helper, 1)
        self.assertEqual(got, [("close",)])

    def test_an_alive_engine_keeps_the_stream_and_the_next_helper_waits_30_seconds(self):
        helper = self.Helper()
        start, got = self.follow(helper)
        start.lost()
        self.wait_follow(start, helper, 1)
        self.assertEqual(got, [])
        self.assertAlmostEqual(start.follow_after - time.monotonic(), 30, delta=2)
        start.lost()
        time.sleep(.05)
        self.assertEqual(len(helper.calls), 1)
        start.follow_after -= 31
        start.lost()
        self.wait_follow(start, helper, 2)

    def test_after_an_alive_answer_the_next_connected_stream_runs_the_helper_again_and_follows_the_new_engine(self):
        # A stopping engine can live on after it closed its streams; the stream then finds the new engine on the same port.
        helper = self.Helper([b'{"state":"alive"}\n', b'{"state":"moved","url":"http://127.0.0.1:4629","token":"new-token","pid":5151}\n'])
        start, got = self.follow(helper)
        start.connected()
        start.lost()
        self.wait_follow(start, helper, 1)
        self.assertEqual(got, [])
        start.connected()
        self.wait_follow(start, helper, 2)
        self.assertEqual(helper.inputs, [{"pid": 4242, "token": self.TOKEN}] * 2)
        self.assertEqual(got, [("reconnect", "http://127.0.0.1:4629", "new-token")])
        self.assertEqual((start.pid, start.token), (5151, "new-token"))
        start.connected()
        time.sleep(.05)
        self.assertEqual(len(helper.calls), 2)

    def test_a_helper_failure_writes_one_stderr_line_and_keeps_the_stream(self):
        for name, helper in (("no line", self.Helper(b"")), ("bad line", self.Helper(b'{"state":"moved","url":"http://example.com:1","token":"t","pid":5}')),
                             ("two lines", self.Helper(b'{"state":"quit"}\n{"state":"quit"}\n')),
                             ("too long", self.Helper(b'{"state":"quit"}' + b" " * 5000)), ("exit code", self.Helper(b'{"state":"quit"}\n', 1)),
                             ("no node", Mock(side_effect=FileNotFoundError(2, "No such file or directory")))):
            with self.subTest(name=name), patch("sys.stderr", io.StringIO()) as errors:
                start, got = self.follow(helper)
                start.lost()
                deadline = time.monotonic() + 5
                while not errors.getvalue() and time.monotonic() < deadline:
                    time.sleep(.01)
                time.sleep(.02)
                self.assertFalse(start.following)
                self.assertEqual(got, [])
                self.assertEqual(len(errors.getvalue().splitlines()), 1)
                self.assertTrue(errors.getvalue().startswith("ASB cannot follow its engine: "))
                self.assertNotIn(self.TOKEN, errors.getvalue())

    def test_a_line_of_an_older_launcher_runs_no_follow_helper(self):
        helper = self.Helper()
        start, _got = self.follow(helper, self.line())
        start.lost()
        time.sleep(.05)
        self.assertEqual(helper.calls, [])
        self.assertFalse(start.following)

    def test_a_late_dashboard_from_the_previous_engine_cannot_set_the_new_etag(self):
        window = object.__new__(Window)
        window.base, window.engine_generation = self.BASE, 0
        window.closed = window.loading = False
        window.dashboard_etag = '"old"'
        window.apply_dashboard = Mock()
        window.refresh_button = Mock()
        # A forced refresh asks the new engine with force too, so that its answer enables the refresh button again.
        for force in (False, True):
            window.loading, window.engine_generation, window.dashboard_etag = False, 0, '"old"'
            refresh = Window.refresh.__get__(window)
            with patch.dict(SCOPE, {"request_async": Mock(), "GLib": Mock()}):
                refresh(force)
                callback = SCOPE["request_async"].call_args.args[2]
            # A replacement engine can use the same port and URL.
            window.engine_generation += 1
            window.dashboard_etag = None
            window.refresh = Mock()
            callback({"threads": []}, None)
            window.apply_dashboard.assert_not_called()
            self.assertIsNone(window.dashboard_etag)
            self.assertFalse(window.loading)
            window.refresh.assert_called_once_with(force, queue=True)

    def test_the_address_line_gives_the_local_url_and_the_token_and_starts_the_first_request(self):
        def fetch(base, route, etag):
            etag[0] = '"tag"'
            return {"threads": [{"id": "a"}]}
        with patch.dict(SCOPE, {"SOURCE_TOKEN": ""}):
            start = self.start(self.line(), Mock(side_effect=fetch))
            self.assertEqual(start.address(), self.BASE)
            self.assertEqual(SCOPE["SOURCE_TOKEN"], self.TOKEN)
            self.assertEqual(self.outcome(start), [({"threads": [{"id": "a"}]}, None, ['"tag"'])])
            # The first request also asks for the engine's saved list; an older engine ignores the query.
            start.fetch.assert_called_once_with(self.BASE, "/api/dashboard?stale=1", etag=['"tag"'])
            # The result is for one window and is not kept: a later delivery gets nothing, so that its window asks for itself.
            self.assertIsNone(start.outcome)
            self.assertFalse(start.deliver(Mock(), Mock()))

    def test_a_line_that_is_not_an_address_stops_the_start_and_sends_no_request(self):
        for data in (b"", b"\n", b"not json\n", b"[]\n", b'{"url": 4, "token": "t"}\n', b'{"url": "%s"}\n' % self.BASE.encode(),
                     b'{"token": "t"}\n', b'{"url": "%s", "token": 5}\n' % self.BASE.encode(), b"x" * 5000,
                     self.line(url="http://example.com:4629"), self.line(url="http://127.0.0.1:4629/path"), self.line(url="")):
            with self.subTest(data=data[:40]), patch.dict(SCOPE, {"SOURCE_TOKEN": "kept"}):
                start = self.start(data)
                with self.assertRaises(ValueError) as caught:
                    start.address()
                self.assertTrue(str(caught.exception))
                self.assertEqual(SCOPE["SOURCE_TOKEN"], "kept")
                self.assertNotIn(self.TOKEN, str(caught.exception))
                start.fetch.assert_not_called()

    def test_the_address_reading_starts_before_the_gtk_import_and_only_for_the_dash_argument(self):
        # NODES holds the code before the GTK import, and the check runs in it with the argv of this test run.
        self.assertIn("LAUNCHER_START", SCOPE)
        self.assertIsNone(SCOPE["LAUNCHER_START"])
        statement = next(node for node in TREE.body if isinstance(node, ast.Assign) and node.targets[0].id == "LAUNCHER_START")
        self.assertEqual(ast.unparse(statement.value), "LauncherStart() if sys.argv[1:] == ['-'] else None")
        self.assertLess(TREE.body.index(statement), next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try)))

    def test_the_preferences_window_is_made_once_on_first_use_and_a_closed_window_makes_none(self):
        window = object.__new__(Window)
        window.closed, window.preferences_window, window.hover_colors = False, None, None
        window.preference_pages = ("sessions page", "appearance page")
        with patch.dict(SCOPE, {"PreferencesWindow": Mock()}):
            made = SCOPE["PreferencesWindow"]
            window.open_preferences()
            window.open_preferences()
            made.assert_called_once_with(window, "sessions page", "appearance page")
            self.assertIs(window.preferences_window, made.return_value)
            self.assertEqual(made.return_value.present.call_count, 2)
            made.return_value.add_css_class.assert_not_called()
            window.preferences_window, window.closed = None, True
            window.open_preferences()
            made.assert_called_once()
            self.assertIsNone(window.preferences_window)

    def main_scope(self, launch):
        main = next(node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name == "main")
        errors = io.StringIO()
        scope = {"os": SimpleNamespace(name="posix"), "signal": SCOPE["signal"], "sys": SimpleNamespace(argv=["asb", "-"], stderr=errors),
                 "GLib": Mock(), "unix_signal_add": Mock(), "local_base_url": Mock(side_effect=AssertionError("The address comes from stdin.")),
                 "SwitchboardApplication": Mock(), "LAUNCHER_START": launch}
        exec(compile(ast.Module(body=[main], type_ignores=[]), str(SOURCE), "exec"), scope)
        return scope, errors

    def test_main_prints_the_problem_and_exits_1_when_the_launcher_sends_no_address(self):
        launch = Mock()
        launch.address.side_effect = ValueError("ASB did not get the engine address from its launcher.")
        scope, errors = self.main_scope(launch)
        self.assertEqual(scope["main"](), 1)
        self.assertEqual(errors.getvalue(), "ASB did not get the engine address from its launcher.\n")
        scope["SwitchboardApplication"].assert_not_called()


class BoardLauncherChecks(unittest.TestCase):
    """The renderer rule of scripts/asb-board.py. The script runs the board at import, so the checks read its code."""
    SOURCE = Path(__file__).parents[1] / "scripts" / "asb-board.py"

    def rule(self, system, nvidia=False):
        function = next(node for node in ast.parse(self.SOURCE.read_text()).body
                        if isinstance(node, ast.FunctionDef) and node.name == "prefer_cairo")
        exists = lambda path: nvidia and path == "/proc/driver/nvidia/version"
        scope = {"os": SimpleNamespace(name=system, path=SimpleNamespace(exists=exists))}
        exec(compile(ast.Module(body=[function], type_ignores=[]), str(self.SOURCE), "exec"), scope)
        return scope["prefer_cairo"]

    def test_windows_uses_cairo_unless_the_user_chose_a_renderer_or_dcomp(self):
        for environ, expected in (
            ({}, "cairo"),
            ({"GSK_RENDERER": ""}, "cairo"),
            ({"GDK_DEBUG": "events"}, "cairo"),
            ({"GDK_DEBUG": ""}, "cairo"),
            ({"GSK_RENDERER": "gl"}, "gl"),
            ({"GSK_RENDERER": "ngl"}, "ngl"),
            ({"GSK_RENDERER": "vulkan", "GDK_DEBUG": "events"}, "vulkan"),
            ({"GSK_RENDERER": "cairo"}, "cairo"),
            ({"GDK_DEBUG": "dcomp"}, None),
            ({"GDK_DEBUG": "events,dcomp"}, None),
            ({"GDK_DEBUG": "DComp"}, None),
        ):
            with self.subTest(environ=environ):
                # The system comes from os.name by default.
                changed = dict(environ)
                self.rule("nt")(changed)
                self.assertEqual(changed.get("GSK_RENDERER"), expected)
                # No other variable changes.
                self.assertEqual({key: value for key, value in changed.items() if key != "GSK_RENDERER"},
                                 {key: value for key, value in environ.items() if key != "GSK_RENDERER"})

    def test_x11_uses_cairo_unless_the_user_chose_a_renderer_or_gdk_disable(self):
        for environ, use_cairo in (
            ({"DISPLAY": ":0"}, True),
            ({"GDK_BACKEND": "x11", "WAYLAND_DISPLAY": "wayland-0"}, True),
            ({"GDK_BACKEND": "x11,wayland"}, True),
            ({"GDK_BACKEND": " x11 ,wayland"}, True),
            ({"GDK_BACKEND": "wayland", "DISPLAY": ":0"}, False),
            ({"GDK_BACKEND": "wayland,x11", "DISPLAY": ":0"}, False),
            ({"GDK_BACKEND": "*", "WAYLAND_DISPLAY": "wayland-0", "DISPLAY": ":0"}, False),
            ({"GDK_BACKEND": "*", "DISPLAY": ":0"}, True),
            ({"GDK_BACKEND": "", "DISPLAY": ":0"}, True),
            ({"WAYLAND_DISPLAY": "wayland-0", "DISPLAY": ":0"}, False),
            ({"WAYLAND_DISPLAY": "", "DISPLAY": ":0"}, True),
            ({}, False),
            ({"DISPLAY": ""}, False),
            ({"DISPLAY": ":0", "GSK_RENDERER": "gl"}, False),
            ({"DISPLAY": ":0", "GSK_RENDERER": ""}, True),
            ({"DISPLAY": ":0", "GDK_DISABLE": "vulkan"}, False),
            ({"DISPLAY": ":0", "GDK_DISABLE": ""}, True),
        ):
            with self.subTest(environ=environ):
                changed = {"UNRELATED": "kept", **environ}
                expected = dict(changed)
                if use_cairo:
                    expected.update(GSK_RENDERER="cairo", GDK_DISABLE="gl,vulkan")
                self.rule("nt")(changed, system="posix")
                self.assertEqual(changed, expected)

    def test_wayland_on_nvidia_uses_vulkan_unless_the_user_chose_a_renderer_or_gdk_disable(self):
        for environ, nvidia, use_vulkan in (
            ({"WAYLAND_DISPLAY": "wayland-0", "DISPLAY": ":0"}, True, True),
            ({"GDK_BACKEND": "wayland", "WAYLAND_DISPLAY": "wayland-0"}, True, True),
            ({"WAYLAND_DISPLAY": "wayland-0"}, False, False),
            ({"WAYLAND_DISPLAY": "wayland-0", "GSK_RENDERER": "ngl"}, True, False),
            ({"WAYLAND_DISPLAY": "wayland-0", "GDK_DISABLE": "vulkan"}, True, False),
            ({"GDK_BACKEND": "x11", "WAYLAND_DISPLAY": "wayland-0"}, True, False),
            ({}, True, False),
        ):
            with self.subTest(environ=environ, nvidia=nvidia):
                changed = {"UNRELATED": "kept", **environ}
                expected = dict(changed)
                if use_vulkan:
                    expected["GSK_RENDERER"] = "vulkan"
                elif environ.get("GDK_BACKEND") == "x11":
                    expected.update(GSK_RENDERER="cairo", GDK_DISABLE="gl,vulkan")
                self.rule("posix", nvidia)(changed)
                self.assertEqual(changed, expected)

    def test_other_systems_keep_their_environment(self):
        for environ in ({}, {"GSK_RENDERER": ""}, {"GDK_DEBUG": "events"}, {"GSK_RENDERER": "gl"}):
            with self.subTest(environ=environ):
                changed = dict(environ)
                self.rule("posix")(changed)
                self.assertEqual(changed, environ)
                self.rule("nt")(changed, "posix")
                self.assertEqual(changed, environ)

    def test_the_rule_runs_before_the_board_code(self):
        calls = [node for node in ast.parse(self.SOURCE.read_text()).body
                 if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call)]
        names = [getattr(node.value.func, "id", None) for node in calls]
        self.assertEqual(names.count("prefer_cairo"), 1)
        self.assertLess(names.index("prefer_cairo"), names.index("exec"))
        self.assertEqual(ast.unparse(calls[names.index("prefer_cairo")].value), "prefer_cairo(os.environ)")

    def test_linux_limits_malloc_arenas_unless_the_user_set_a_rule(self):
        tree = ast.parse(self.SOURCE.read_text())
        function = next(node for node in tree.body if isinstance(node, ast.FunctionDef) and node.name == "limit_malloc_arenas")
        scope = {"sys": SimpleNamespace(platform="linux")}
        exec(compile(ast.Module(body=[function], type_ignores=[]), str(self.SOURCE), "exec"), scope)
        rule = scope["limit_malloc_arenas"]
        for system, environ, enabled in (
                ("linux", {}, True), ("win32", {}, False), ("darwin", {}, False),
                ("linux", {"MALLOC_ARENA_MAX": "4"}, False), ("linux", {"MALLOC_ARENA_MAX": ""}, False),
                ("linux", {"GLIBC_TUNABLES": "glibc.malloc.arena_max=4"}, False),
                ("linux", {"GLIBC_TUNABLES": ""}, False), ("linux", {"GLIBC_TUNABLES": "glibc.cpu.hwcaps=-AVX2"}, False)):
            libc = SimpleNamespace(mallopt=Mock(return_value=1))
            ctypes = SimpleNamespace(CDLL=Mock(return_value=libc), c_int=object())
            with self.subTest(system=system, environ=environ), patch.dict(sys.modules, {"ctypes": ctypes}):
                before = dict(environ)
                rule(environ, system)
                self.assertEqual(environ, before)
                self.assertEqual(libc.mallopt.call_args_list, [call(-8, 2)] if enabled else [])
                self.assertEqual(ctypes.CDLL.call_args_list, [call(None)] if enabled else [])
        for libc in (SimpleNamespace(), SimpleNamespace(mallopt=None)):
            ctypes = SimpleNamespace(CDLL=Mock(return_value=libc), c_int=object())
            with self.subTest(libc=libc), patch.dict(sys.modules, {"ctypes": ctypes}):
                rule({})
        ctypes = SimpleNamespace(CDLL=Mock(side_effect=OSError("No C library")), c_int=object())
        with patch.dict(sys.modules, {"ctypes": ctypes}):
            rule({})
        calls = [node.value for node in tree.body if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call)]
        names = [getattr(node.func, "id", None) for node in calls]
        self.assertEqual(names.count("limit_malloc_arenas"), 1)
        self.assertEqual(ast.unparse(calls[names.index("limit_malloc_arenas")]), "limit_malloc_arenas(os.environ)")
        self.assertLess(names.index("limit_malloc_arenas"), names.index("exec"))

    def test_app_id_is_set_only_on_windows(self):
        function = next(node for node in ast.parse(self.SOURCE.read_text()).body
                        if isinstance(node, ast.FunctionDef) and node.name == "use_app_id")
        scope = {"os": SimpleNamespace(name="posix")}
        exec(compile(ast.Module(body=[function], type_ignores=[]), str(self.SOURCE), "exec"), scope)
        for system in ("nt", "posix"):
            ctypes = SimpleNamespace(windll=Mock())
            with self.subTest(system=system), patch.dict(sys.modules, {"ctypes": ctypes}):
                scope["use_app_id"](system)
                self.assertEqual(ctypes.windll.mock_calls,
                                 [call.shell32.SetCurrentProcessExplicitAppUserModelID("local.asb.AgentSwitchBoard")]
                                 if system == "nt" else [])

    def test_app_id_is_set_before_the_board_code(self):
        calls = [node.value for node in ast.parse(self.SOURCE.read_text()).body
                 if isinstance(node, ast.Expr) and isinstance(node.value, ast.Call)]
        names = [getattr(node.func, "id", None) for node in calls]
        self.assertEqual(names.count("use_app_id"), 1)
        self.assertEqual(ast.unparse(calls[names.index("use_app_id")]), "use_app_id()")
        self.assertEqual(names.index("use_app_id"), names.index("limit_malloc_arenas") + 1)
        self.assertLess(names.index("use_app_id"), names.index("exec"))


class WindowsIconChecks(unittest.TestCase):
    """The real icon helper runs with fake Windows and GI modules, without GTK or Windows."""

    def setUp(self):
        function = next(node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name == "set_windows_icon")
        self.gi = SimpleNamespace(require_version=Mock())
        self.gdk = SimpleNamespace(Win32Surface=SimpleNamespace(get_handle=Mock(return_value=4321)))
        self.user32 = Mock()
        self.user32.GetSystemMetrics.side_effect = {11: 40, 49: 20}.__getitem__
        self.user32.LoadImageW.side_effect = [111, 222]
        self.wintypes = SimpleNamespace(**{name: object() for name in
                                          ("HINSTANCE", "LPCWSTR", "UINT", "HANDLE", "HWND", "WPARAM", "LPARAM")})
        self.ctypes = SimpleNamespace(WinDLL=Mock(return_value=self.user32), wintypes=self.wintypes, c_int=object())
        self.modules = {"ctypes": self.ctypes, "gi": self.gi,
                        "gi.repository": SimpleNamespace(GdkWin32=self.gdk)}
        self.scope = {"gi": self.gi, "Path": Path, "__file__": str(SOURCE)}
        exec(compile(ast.Module(body=[function], type_ignores=[]), str(SOURCE), "exec"), self.scope)
        self.window = Mock()

    def run_icon(self):
        with patch.dict(sys.modules, self.modules):
            self.scope["set_windows_icon"](self.window)

    def test_big_and_small_icons_use_system_sizes_and_pointer_safe_types(self):
        self.run_icon()
        self.gi.require_version.assert_called_once_with("GdkWin32", "4.0")
        self.gdk.Win32Surface.get_handle.assert_called_once_with(self.window.get_surface.return_value)
        self.ctypes.WinDLL.assert_called_once_with("user32")
        self.assertEqual(self.user32.GetSystemMetrics.call_args_list, [call(11), call(49)])
        icon_file = str(SOURCE.parents[1] / "assets" / "icons" / "asb.ico")
        self.assertEqual(self.user32.LoadImageW.call_args_list,
                         [call(None, icon_file, 1, 40, 40, 0x10), call(None, icon_file, 1, 20, 20, 0x10)])
        self.assertEqual(self.user32.SendMessageW.call_args_list,
                         [call(4321, 0x80, 1, 111), call(4321, 0x80, 0, 222)])
        types = self.wintypes
        self.assertEqual(self.user32.LoadImageW.argtypes,
                         [types.HINSTANCE, types.LPCWSTR, types.UINT, self.ctypes.c_int, self.ctypes.c_int, types.UINT])
        self.assertIs(self.user32.LoadImageW.restype, types.HANDLE)
        self.assertEqual(self.user32.SendMessageW.argtypes, [types.HWND, types.UINT, types.WPARAM, types.LPARAM])
        self.assertIs(self.user32.SendMessageW.restype, types.LPARAM)

    def test_missing_gdk_win32_returns_before_ctypes_calls(self):
        self.gi.require_version.side_effect = ValueError("Synthetic missing GdkWin32")
        self.run_icon()
        self.gi.require_version.assert_called_once_with("GdkWin32", "4.0")
        self.gdk.Win32Surface.get_handle.assert_not_called()
        self.ctypes.WinDLL.assert_not_called()
        self.assertEqual(self.user32.mock_calls, [])

    def test_realize_handler_is_connected_only_on_windows(self):
        init = next(node for node in WINDOW.body if isinstance(node, ast.FunctionDef) and node.name == "__init__")
        icon_index = next(index for index, node in enumerate(init.body)
                          if isinstance(node, ast.Expr) and ast.unparse(node) == "self.set_icon_name(APP_ID)")
        choice = init.body[icon_index + 1]
        self.assertIsInstance(choice, ast.If)
        self.assertEqual(ast.unparse(choice.test), "os.name == 'nt'")
        code = compile(ast.Module(body=[choice], type_ignores=[]), str(SOURCE), "exec")
        for system in ("nt", "posix"):
            window, handler = Mock(), Mock()
            with self.subTest(system=system):
                exec(code, {"os": SimpleNamespace(name=system), "self": window, "set_windows_icon": handler})
                self.assertEqual(window.mock_calls, [call.connect("realize", handler)] if system == "nt" else [])


MESSAGE_SAMPLE = Path(__file__).with_name("fixtures") / "activity" / "messages-sample.json"


def sample_messages(sample, period, extra=()):
    """The contract 2.1 reply of the preview's sample data for a period (buckets in UTC)."""
    now = sample["nowMs"]
    count, size = {"24h": (24, 3_600_000), "7d": (7, 86_400_000), "30d": (30, 86_400_000)}[period]
    starts = [now // size * size - (count - 1 - index) * size for index in range(count)]
    records = [record for record in sample["messages"] + list(extra) if record[3] >= starts[0]]
    machine = {seat["id"]: seat["machineId"] for seat in sample["seats"]}
    ends = {record[1] for record in records} | {record[2] for record in records}
    return {"period": period, "nowMs": now, "buckets": {"unit": "hour" if period == "24h" else "day", "startsMs": starts},
            "machines": sample["machines"], "seats": [dict(seat, order=index) for index, seat in enumerate(sample["seats"]) if seat["id"] in ends],
            "messages": [{"id": record[0], "from": record[1], "to": record[2], "atMs": record[3], "status": record[4], "reason": record[5],
                          "local": "desk" in (machine[record[1]], machine[record[2]])} for record in records], "truncated": False}


class MessagesLogicChecks(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.sample = json.loads(MESSAGE_SAMPLE.read_text())

    def reply(self, period="7d", extra=()):
        return sample_messages(self.sample, period, extra)

    def test_the_ledger_follows_the_consistency_rules(self):
        for period in ("24h", "7d", "30d"):
            with self.subTest(period=period):
                reply = self.reply(period)
                view = asb.messages_view(reply)
                records = reply["messages"]
                self.assertGreater(len(records), 0)
                self.assertEqual(view["total"], len(records))
                self.assertEqual(sum(view["by_status"].values()), len(records))
                self.assertEqual(sum(sum(row) for row in view["matrix"]), len(records))
                self.assertEqual(sum(row["count"] for row in view["machine_rows"]), len(records))
                for seat in reply["seats"]:
                    self.assertEqual(view["counts"][seat["id"]], {"sent": sum(record["from"] == seat["id"] for record in records),
                                                                 "received": sum(record["to"] == seat["id"] for record in records)})
                self.assertEqual(view["recent"], sorted(records, key=lambda record: record["atMs"])[-6:][::-1])

    def test_seats_go_to_the_most_recent_sessions(self):
        reply = self.reply()
        view = asb.messages_view(reply)
        newest = {}
        for record in reply["messages"]:
            for seat_id in (record["from"], record["to"]):
                newest[seat_id] = max(newest.get(seat_id, 0), record["atMs"])
        circle = [seat["id"] for seat in sorted(reply["seats"], key=lambda seat: (["desk", "laptop", "studio"].index(seat["machineId"]), seat["order"]))]
        self.assertEqual(view["circle"], circle)
        recent = sorted(newest, key=lambda seat_id: (-newest[seat_id], circle.index(seat_id)))[:12]
        self.assertEqual(view["seated"], [seat_id for seat_id in circle if seat_id in recent])
        # A selected seat outside the 12 gets a seat, and the seat count stays 12.
        outside = next(seat_id for seat_id in circle if seat_id not in view["seated"])
        chosen = asb.messages_view(reply, (outside,))
        self.assertIn(outside, chosen["seated"])
        self.assertEqual(len(chosen["seated"]), 12)
        self.assertEqual(set(view["seated"]) - set(chosen["seated"]), {recent[-1]})
        # A seat with no message in the period never sits, also when it is selected.
        quiet = dict(reply, seats=reply["seats"] + [{"id": "quiet", "title": "quiet", "app": "codex", "machineId": "desk", "order": 99}])
        self.assertNotIn("quiet", asb.messages_view(quiet, ("quiet",))["seated"])
        self.assertEqual(asb.messages_view(quiet)["active"], 18)
        self.assertEqual(len(asb.messages_view(reply, limit=8)["seated"]), 8)

    def test_chords_join_seated_pairs(self):
        for period in ("24h", "7d", "30d"):
            with self.subTest(period=period):
                reply = self.reply(period)
                view = asb.messages_view(reply)
                seated = set(view["seated"])
                expected = {frozenset((record["from"], record["to"])) for record in reply["messages"] if record["from"] in seated and record["to"] in seated}
                chords = {frozenset(key) for key, pair in view["pairs"].items() if pair["a"] in seated and pair["b"] in seated}
                self.assertEqual(chords, expected)
                for key, pair in view["pairs"].items():
                    mine = [record for record in reply["messages"] if {record["from"], record["to"]} == set(key)]
                    self.assertEqual((pair["n"], pair["ab"], pair["ba"]), (len(mine), sum(record["from"] == pair["a"] for record in mine),
                                                                           sum(record["from"] == pair["b"] for record in mine)))
                    self.assertLess(view["circle"].index(pair["a"]), view["circle"].index(pair["b"]))

    def test_the_other_row_and_column_only_when_needed(self):
        reply = self.reply()
        self.assertNotIn("", asb.messages_view(reply)["apps"])
        other = dict(reply, seats=reply["seats"] + [{"id": "unknown:laptop", "title": "Other sessions", "app": "", "machineId": "laptop", "order": 0}],
                     messages=reply["messages"] + [{"id": "z", "from": "unknown:laptop", "to": "docs", "atMs": reply["nowMs"] - 5000, "status": "accepted"}])
        view = asb.messages_view(other)
        self.assertEqual(view["apps"], ["codex", "claude", "opencode", ""])
        self.assertEqual(view["matrix"][3], [0, 1, 0, 0])
        self.assertEqual(sum(sum(row) for row in view["matrix"]), view["total"])
        self.assertEqual(view["app_pairs"], 8)

    def test_thread_headers_count_the_records(self):
        reply = self.reply()
        seats = {seat["id"]: seat for seat in reply["seats"]}
        records = reply["messages"]
        pair = [record for record in records if {record["from"], record["to"]} == {"release-plan", "parser-review"}]
        forward = sum(record["from"] == "release-plan" for record in pair)
        header = asb.message_thread(records, seats, "pair", ("release-plan", "parser-review"))
        self.assertEqual((header["route"], header["counts"], header["total"]),
                         ("release-plan ⇄ parser-review", f"→ {forward}  ← {len(pair) - forward}", len(pair)))
        self.assertEqual(header["counts"], "→ 75  ← 64")
        mine = [record for record in records if "parser-review" in (record["from"], record["to"])]
        sent = sum(record["from"] == "parser-review" for record in mine)
        header = asb.message_thread(records, seats, "session", "parser-review")
        self.assertEqual((header["route"], header["counts"]), ("parser-review", f"Outgoing {sent} · 1 not sent   Incoming {len(mine) - sent}"))
        self.assertEqual(header["counts"], "Outgoing 81 · 1 not sent   Incoming 109")
        self.assertEqual(asb.message_thread(records, {}, "session", "gone")["counts"], "Outgoing 0   Incoming 0")
        self.assertEqual(asb.message_thread(records, {}, "session", "gone")["route"], "This session")
        out, back = next(record for record in mine if record["from"] == "parser-review"), next(record for record in mine if record["to"] == "parser-review")
        self.assertEqual(asb.message_block(header, out, seats), (False, "To " + out["to"]))
        self.assertEqual(asb.message_block(header, back, seats), (True, "From " + back["from"]))
        pair_header = asb.message_thread(records, seats, "pair", ("release-plan", "parser-review"))
        self.assertEqual(asb.message_block(pair_header, pair[0], seats), (pair[0]["from"] == "release-plan", pair[0]["from"]))
        # A status thread: the status label, its count, and blocks that name both ends at the left.
        failed = [record for record in records if record["status"] == "not-sent"]
        status = asb.message_thread(records, seats, "status", "not-sent")
        self.assertEqual((status["route"], status["counts"], status["total"]), ("Not sent", f"{len(failed)} messages", len(failed)))
        self.assertEqual(asb.message_thread(records[:0], seats, "status", "held")["counts"], "0 messages")
        self.assertEqual(asb.message_thread([dict(failed[0])], seats, "status", "not-sent")["counts"], "1 message")
        self.assertEqual(asb.message_block(status, failed[0], seats), (True, f"{failed[0]['from']} → {failed[0]['to']}"))

    def test_unknown_ends_show_the_name_from_the_message(self):
        seats = {"docs": {"id": "docs", "title": "docs"}, "unknown:m2": {"id": "unknown:m2", "title": "Other sessions"}}
        record = {"id": "x", "from": "unknown:m2", "to": "docs", "fromLabel": "beta-helper", "toLabel": ""}
        self.assertEqual(asb.message_end_title(record, "from", seats), "beta-helper")
        self.assertEqual(asb.message_end_title(record, "to", seats), "docs")
        # Without a name, or with a name on a known end, the session title or Unlisted sessions shows.
        self.assertEqual(asb.message_end_title(dict(record, fromLabel=""), "from", seats), "Other sessions")
        self.assertEqual(asb.message_end_title({"from": "unknown:m9", "to": "docs"}, "from", {}), "Unlisted sessions")
        self.assertEqual(asb.message_end_title(dict(record, toLabel="not-this"), "to", seats), "docs")
        self.assertEqual(asb.message_end_title({"from": "gone", "to": "docs"}, "from", seats), "Unlisted sessions")
        session = {"kind": "session", "key": "docs"}
        self.assertEqual(asb.message_block(session, record, seats), (True, "From beta-helper"))
        self.assertEqual(asb.message_block(session, {"from": "docs", "to": "unknown:m2", "toLabel": "gamma-helper"}, seats), (False, "To gamma-helper"))
        self.assertEqual(asb.message_block({"kind": "pair", "key": ("unknown:m2", "docs")}, record, seats), (True, "beta-helper"))

    def test_pairs_count_each_status_and_the_busiest_pairs_rank_by_count_newest_and_circle(self):
        reply = self.reply()
        view = asb.messages_view(reply)
        for key, pair in view["pairs"].items():
            mine = [record for record in reply["messages"] if {record["from"], record["to"]} == set(key)]
            self.assertEqual(pair["by"], {status: count for status in asb.ACTIVITY_STATUSES if (count := sum(asb.message_status(record) == status for record in mine))})
            self.assertEqual(pair["last"], max(record["atMs"] for record in mine))
        circle = view["circle"]
        expected = sorted((pair for pair in view["pairs"].values() if pair["a"] != pair["b"]),
                          key=lambda pair: (-pair["n"], -pair["last"], circle.index(pair["a"]), circle.index(pair["b"])))[:5]
        self.assertEqual(view["busiest"], expected)
        self.assertEqual([(pair["key"], pair["n"]) for pair in view["busiest"]][:2], [(("release-plan", "parser-review"), 139), (("release-plan", "docs"), 80)])
        # Equal counts: the newer newest message first, then circle order.
        seats = [{"id": f"s{index}", "title": f"s{index}", "app": "codex", "machineId": "m", "order": index} for index in range(5)]
        base = {"nowMs": 10_000, "machines": [{"machineId": "m", "name": "M", "state": "local"}], "seats": seats}
        records = [{"id": "x", "from": "s2", "to": "s3", "atMs": 4000, "status": "accepted"}, {"id": "y", "from": "s0", "to": "s1", "atMs": 5000, "status": "accepted"},
                   {"id": "z", "from": "s3", "to": "s4", "atMs": 5000, "status": "accepted"}]
        self.assertEqual([pair["key"] for pair in asb.messages_view(dict(base, messages=records))["busiest"]], [("s0", "s1"), ("s3", "s4"), ("s2", "s3")])
        self.assertEqual(asb.messages_view(dict(base, messages=[]))["busiest"], [])

    def test_D9_buckets_use_the_reply_starts_and_count_not_sent(self):
        # A 23-hour day (a daylight saving change): the reply starts decide each bucket, not a fixed step.
        starts = [0, 86_400_000, 86_400_000 + 23 * 3_600_000]
        reply = {"buckets": {"unit": "day", "startsMs": starts}, "messages": [
            {"atMs": -1, "status": "accepted"}, {"atMs": 0, "status": "accepted"}, {"atMs": 86_399_999, "status": "not-sent"},
            {"atMs": 86_400_000 + 23 * 3_600_000 - 1, "status": "written"}, {"atMs": 86_400_000 + 23 * 3_600_000, "status": "not-sent"},
            {"atMs": 86_400_000 + 23 * 3_600_000 + 5, "status": "held"}]}
        self.assertEqual(asb.message_buckets(reply), [(0, 2, 1), (86_400_000, 1, 0), (86_400_000 + 23 * 3_600_000, 2, 1)])
        self.assertEqual(asb.message_buckets({"messages": [{"atMs": 1, "status": "accepted"}]}), [])
        day = datetime(2026, 10, 22, 12, 0).timestamp() * 1000
        self.assertEqual(asb.message_bucket_tip(day, 84, 2, "day"), "Oct 22: 84 messages, 2 not sent")
        self.assertEqual(asb.message_bucket_tip(datetime(2026, 10, 22, 14, 0).timestamp() * 1000, 9, 0, "hour"), "14:00: 9 messages")
        self.assertEqual(asb.message_bucket_tip(day, 1, 0, "day"), "Oct 22: 1 message")
        self.assertEqual(asb.message_bucket_tip(day, 1234, 1, "day"), "Oct 22: 1,234 messages, 1 not sent")

    def test_a_not_sent_message_shows_its_reason_and_text_may_be_missing(self):
        for reason in ("Machine offline", "Too large", "Rate limited", "Refused"):
            self.assertEqual(asb.message_status_label({"status": "not-sent", "reason": reason}), f"Not sent · {reason}")
        self.assertEqual((asb.MESSAGE_NO_TEXT, asb.MESSAGE_NO_TEXT_TIP), ("Text not available", "ASB has no copy of this text."))
        self.assertEqual(asb.message_status_label({"status": "not-sent", "reason": ""}), "Not sent")
        self.assertEqual(asb.message_status_label({"status": "not-sent"}), "Not sent")
        self.assertEqual([asb.message_status_label({"status": status, "reason": "Refused"}) for status in ("accepted", "written", "held", "unknown", "odd")],
                         ["Accepted", "No receipt", "On hold", "Status unknown", "Status unknown"])
        self.assertEqual(asb.message_text({"text": "One\nTwo"}), "One\nTwo")
        self.assertEqual(asb.message_text({"text": ""}), "")
        self.assertIsNone(asb.message_text({"text": None}))
        self.assertIsNone(asb.message_text({}))
        self.assertIsNone(asb.message_text({"text": 3}))
        self.assertFalse(hasattr(asb, "message_feed") or hasattr(asb, "MESSAGE_ROWS_STEP"))
        source = Path(asb.__file__).read_text()
        self.assertNotIn("Body not shared", source)

    def test_arrivals_are_new_and_recent(self):
        reply = self.reply()
        now = reply["nowMs"]
        fresh = ["m-new", "release-plan", "parser-review", now - 1000, "accepted", "", None]
        stale = ["m-old", "docs", "release-plan", now - 121_000, "accepted", "", None]
        later = self.reply(extra=[fresh, stale])
        self.assertEqual([record["id"] for record in asb.message_arrivals(reply, later)], ["m-new"])
        self.assertEqual(asb.message_arrivals(later, later), [])
        self.assertEqual(asb.message_arrivals(None, later), [])
        edge = self.reply(extra=[["m-edge", "docs", "release-plan", now - 120_000, "accepted", "", None]])
        self.assertEqual([record["id"] for record in asb.message_arrivals(reply, edge)], ["m-edge"])

    # The three looks of the round 6 captures (user, stock GNOME dark, blue): the window, the text, and the accent.
    LOOKS = (("#000000", "#ffffff", "#ffb900"), ("#222226", "#ffffff", "#78aeed"), ("#10141c", "#e8eaee", "#7cc4ff"))

class BoardWindowsLogicChecks(unittest.TestCase):
    """The Board side of the Messages and Usage windows: the saved sizes, the tray event, and the start variable."""

    def test_window_sizes_read_and_write_next_to_the_layout(self):
        with TemporaryDirectory() as directory:
            path = Path(directory) / "activity-windows.json"
            self.assertEqual(asb.read_window_sizes(path), {})
            asb.write_window_size(path, "messages", 1000, 700, False)
            self.assertEqual(json.loads(path.read_text()), {"version": 1, "messages": {"width": 1000, "height": 700, "maximized": False}})
            asb.write_window_size(path, "usage", 360, 16384, True)
            self.assertEqual(asb.read_window_sizes(path), {"messages": (1000, 700, False), "usage": (360, 16384, True)})
            # Values out of range, of the wrong type, or of an unknown kind change nothing.
            for args in (("messages", 359, 700, False), ("messages", 1000, 16385, False), ("messages", 1000.0, 700, False),
                         ("messages", True, 700, False), ("messages", 1000, 700, 0), ("board", 1000, 700, False)):
                with self.subTest(args=args):
                    asb.write_window_size(path, *args)
                    self.assertEqual(asb.read_window_sizes(path), {"messages": (1000, 700, False), "usage": (360, 16384, True)})
            # A broken or invalid file gives no sizes and raises nothing; the next write makes a valid file.
            for text in ("{", "[]", '{"version": 2, "messages": {"width": 1000, "height": 700, "maximized": false}}',
                         '{"version": 1, "messages": {"width": "1000", "height": 700, "maximized": false}}',
                         '{"version": 1, "messages": {"width": 1000, "height": 700}}'):
                with self.subTest(text=text):
                    path.write_text(text)
                    self.assertEqual(asb.read_window_sizes(path), {})
            path.write_text('{"version": 1, "messages": [], "usage": {"width": 948, "height": 760, "maximized": false}}')
            self.assertEqual(asb.read_window_sizes(path), {"usage": (948, 760, False)})
            path.write_text("{")
            asb.write_window_size(path, "messages", 968, 760, True)
            self.assertEqual(json.loads(path.read_text()), {"version": 1, "messages": {"width": 968, "height": 760, "maximized": True}})
            self.assertEqual(asb.read_window_sizes(Path(directory) / "missing" / "activity-windows.json"), {})

    def test_event_stream_passes_only_valid_show_window_events(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        events = (b'event: show-window\ndata: {"window":"usage","clientId":"board-b"}\n\n'
                  b'event: show-window\ndata: {"window":"preferences","clientId":"board-a"}\n\n'
                  b'event: show-window\ndata: ["usage", "board-a"]\n\n'
                  b'event: show-window\ndata: {"window":"usage"}\n\n'
                  b'event: show-window\ndata: {"window":"usage","clientId":7}\n\n'
                  b'event: show-window\ndata: not json\n\n'
                  b'event: show-window\ndata: {"window":"messages","clientId":"board-a"}\n\n'
                  b'event: show-window\ndata: {"window":"board","clientId":"board-a"}\n\n'
                  b'event: show-window\ndata: {"window":"search","clientId":"board-a"}\n\n'
                  b'event: dashboard\ndata: {"reason":"source-dirty"}\n\n')
        requests, done = [], threading.Event()

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                requests.append(self.path)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.end_headers()
                self.wfile.write(events)
                self.wfile.flush()
                done.wait(2)

            def log_message(self, *_args):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server_thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
            server_thread.start()
            base = f"http://127.0.0.1:{server.server_port}"
            board_calls, board_dashboards, activity_dashboards = [], threading.Event(), threading.Event()
            board = SCOPE["EventStream"](base, board_dashboards.set, lambda callback, *args: callback(*args),
                                         lambda window, client: board_calls.append((window, client)))
            # An activity window passes no on_show_window: its stream ignores the event.
            activity = SCOPE["EventStream"](base, activity_dashboards.set, lambda callback, *args: callback(*args))
            try:
                self.assertTrue(board_dashboards.wait(2))
                self.assertTrue(activity_dashboards.wait(2))
                # The bad data did not drop the connection: one request each, and the dashboard after it still came.
                self.assertEqual(requests, ["/api/events", "/api/events"])
                self.assertEqual(board_calls, [("usage", "board-b"), ("messages", "board-a"), ("board", "board-a"), ("search", "board-a")])
            finally:
                done.set()
                for stream in (board, activity):
                    stream.close()
                    stream.worker.join(1)
                server.shutdown()
                server_thread.join(1)

    def test_board_opens_a_tray_window_only_for_its_own_client_id(self):
        window = object.__new__(Window)
        window.ui_client_id, window.closed = "board-a", False
        application = Mock()
        window.get_application = lambda: application
        for client in ("board-b", "", "BOARD-A"):
            self.assertFalse(window.show_window_event("usage", client))
        application.show_activity.assert_not_called()
        self.assertFalse(window.show_window_event("usage", "board-a"))
        application.show_activity.assert_called_once_with("usage")
        calls = []
        window.present = lambda: calls.append("present")
        window.open_search = lambda: calls.append("search")
        window.show_window_event("board", "board-a")
        window.show_window_event("search", "board-a")
        self.assertEqual(calls, ["present", "present", "search"])
        window.closed = True
        window.show_window_event("messages", "board-a")
        application.show_activity.assert_called_once_with("usage")

    def test_event_stream_passes_only_valid_sound_events(self):
        from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

        events = (b'event: sound\ndata: {"file":"opencode_staplebops_01.wav","clientId":"board-a"}\n\n'
                  b'event: sound\ndata: {"file":"other.wav","clientId":"board-a"}\n\n'
                  b'event: sound\ndata: {"file":"../opencode_nope_03.wav","clientId":"board-a"}\n\n'
                  b'event: sound\ndata: {"file":"opencode_nope_03.wav","clientId":7}\n\n'
                  b'event: sound\ndata: {"file":"opencode_nope_03.wav"}\n\n'
                  b'event: sound\ndata: not json\n\n'
                  b'event: sound\ndata: ["opencode_nope_03.wav", "board-a"]\n\n'
                  b'event: sound\ndata: {"file":"opencode_staplebops_02.wav","clientId":"board-b"}\n\n'
                  b'event: sound\ndata: {"file":"opencode_staplebops_04.wav","clientId":"board-a"}\n\n'
                  b'event: sound\ndata: {"file":"opencode_nope_03.wav","clientId":"board-a"}\n\n'
                  b'event: dashboard\ndata: {"reason":"source-dirty"}\n\n')
        requests, done = [], threading.Event()

        class Handler(BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def do_GET(self):
                requests.append(self.path)
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream; charset=utf-8")
                self.end_headers()
                self.wfile.write(events)
                self.wfile.flush()
                done.wait(2)

            def log_message(self, *_args):
                pass

        with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
            server_thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": .01}, daemon=True)
            server_thread.start()
            sounds, dashboards = [], threading.Event()
            stream = SCOPE["EventStream"](f"http://127.0.0.1:{server.server_port}", dashboards.set, lambda callback, *args: callback(*args),
                                          on_sound=lambda file, client: sounds.append((file, client)))
            try:
                self.assertTrue(dashboards.wait(2))
                # The bad data did not drop the connection: one request, and the later events still came.
                self.assertEqual(requests, ["/api/events"])
                self.assertEqual(sounds, [("opencode_staplebops_01.wav", "board-a"), ("opencode_staplebops_02.wav", "board-b"),
                                          ("opencode_staplebops_04.wav", "board-a"), ("opencode_nope_03.wav", "board-a")])
            finally:
                done.set()
                stream.close()
                stream.worker.join(1)
                server.shutdown()
                server_thread.join(1)

    def test_board_plays_a_sound_only_for_its_own_client_id(self):
        window = object.__new__(Window)
        window.ui_client_id, window.closed = "board-a", False
        play = Mock()
        with patch.dict(SCOPE, {"play_board_sound": play}):
            for client in ("board-b", "", "BOARD-A"):
                self.assertFalse(window.sound_event("opencode_nope_03.wav", client))
            play.assert_not_called()
            self.assertFalse(window.sound_event("opencode_nope_03.wav", "board-a"))
            play.assert_called_once_with("opencode_nope_03.wav")
            window.closed = True
            window.sound_event("opencode_staplebops_01.wav", "board-a")
        play.assert_called_once_with("opencode_nope_03.wav")

    def test_the_board_plays_windows_sounds_with_winsound(self):
        sound = SimpleNamespace(SND_FILENAME=0x20000, SND_ASYNC=1, SND_NODEFAULT=2, PlaySound=Mock())
        folder = Path(SOURCE).parents[1] / "assets" / "sounds"
        with patch.dict(sys.modules, {"winsound": sound}), patch.dict(SCOPE, {"SOUND_ERROR_SHOWN": False, "os": SimpleNamespace(name="nt")}), \
                patch("sys.stderr", new_callable=io.StringIO) as errors:
            SCOPE["play_board_sound"]("opencode_staplebops_02.wav")
            sound.PlaySound.assert_called_once_with(str(folder / "opencode_staplebops_02.wav"), 0x20003)
            self.assertEqual(errors.getvalue(), "")
            sound.PlaySound.side_effect = RuntimeError("no device")
            SCOPE["play_board_sound"]("opencode_nope_03.wav")
            SCOPE["play_board_sound"]("opencode_nope_03.wav")
        self.assertEqual(errors.getvalue(), "ASB cannot play a sound: no device\n")
        imports = Mock(side_effect=AssertionError("winsound imported"))
        with patch.dict(SCOPE, {"os": SimpleNamespace(name="posix")}), patch("builtins.__import__", imports):
            SCOPE["play_board_sound"]("opencode_nope_03.wav")
        imports.assert_not_called()

    def test_cli_open_resume_label_caption_and_number_key(self):
        row = {"id": "cli", "surface": "cli", "provider": "codex", "canOpen": False, "state": "idle"}
        self.assertTrue(SCOPE["is_view_only"](row))
        row["canResume"] = True
        self.assertFalse(SCOPE["is_view_only"](row))
        self.assertEqual(SCOPE["RESUME_LABEL"], "Resume in kitty")
        self.assertEqual(SCOPE["tooltip_model"](row, NOW, "/home/test")["flags"], "CLI session. Resumes in a new kitty window.")
        self.assertEqual(SCOPE["number_key_rows"]([row], {"cli": (0, 0, 10, 10)}, (20, 20)), ["cli"])

    def test_opencode_open_target_badge_and_tooltip(self):
        row = {"provider": "opencode", "state": "idle", "opensInRune": True, "canOpen": True}
        active = dict(row, inRune=True)
        self.assertEqual(SCOPE["row_where"](active), ("asb-opencode-symbolic", "Rune"))
        self.assertEqual(SCOPE["tooltip_model"](active, NOW, "/home/test")["flags"], "Open in Rune now.")
        self.assertEqual(SCOPE["tooltip_model"](row, NOW, "/home/test")["flags"], "Opens in the OpenCode app.")
        self.assertEqual(SCOPE["tooltip_model"](dict(row, openChoice=True), NOW, "/home/test")["flags"],
                         "Opens in the OpenCode app. Can open on the CLI.")

    def test_activation_body_takes_a_wayland_token_only(self):
        activation_body = SCOPE["activation_body"]
        token = "asb_1a2B-3c4D:5e6F"

        def display(kind="GdkWaylandDisplay", value=token):
            context = Mock()
            context.get_startup_notify_id = Mock(return_value=value)
            shown = Mock()
            shown.__gtype__ = SimpleNamespace(name=kind)
            shown.get_app_launch_context = Mock(return_value=context)
            return shown, context

        shown, context = display()
        self.assertEqual(activation_body(shown), json.dumps({"activationToken": token}).encode())
        context.get_startup_notify_id.assert_called_once_with(None, [])
        self.assertEqual(json.loads(activation_body(shown, "cli")), {"activationToken": token, "via": "cli"})
        # X11: a startup ID and no Wayland token, or a display without the call: no body.
        for kind in ("GdkX11Display", "GdkBroadwayDisplay", ""):
            self.assertIsNone(activation_body(display(kind)[0]))
        self.assertIsNone(activation_body(Mock(spec=[])))
        # A Wayland display with no token, a raising call, or a value that the engine would refuse: no body.
        for value in (None, ""):
            self.assertIsNone(activation_body(display(value=value)[0]))
        shown, context = display()
        context.get_startup_notify_id.side_effect = TypeError("wrong arguments")
        self.assertIsNone(activation_body(shown))
        for value in ("has space", "x" * 257, "bad\u0007token", 7):
            self.assertIsNone(activation_body(display(value=value)[0]))

    def test_board_sound_files_match_the_engine_sounds(self):
        text = (Path(SOURCE).parents[1] / "src" / "asb-sounds.mjs").read_text()
        names = re.findall(r"'([\w.-]+\.wav)'", text)
        self.assertEqual(len(names), 4)
        self.assertEqual(sorted(SCOPE["BOARD_SOUND_FILES"]), sorted(names))

    def test_open_window_variable_opens_the_window_after_the_board(self):
        application = object.__new__(SCOPE["SwitchboardApplication"])
        order = []
        board = Mock()
        board.present.side_effect = lambda: order.append("board")
        board.open_search.side_effect = lambda: order.append("search")
        application.get_active_window = lambda: board
        application.show_activity = Mock(side_effect=lambda kind: order.append(kind))
        with patch.dict(SCOPE, {"GLib": SimpleNamespace(idle_add=lambda callback: order.append("idle") or callback())}):
            for value, expected in (("usage", ["board", "idle", "usage"]), ("messages", ["board", "idle", "messages"]),
                                    ("search", ["board", "search"]), ("board", ["board"]), ("x", ["board"]), ("", ["board"])):
                with self.subTest(value=value), patch.dict(os.environ, {"ASB_OPEN_WINDOW": value}):
                    order.clear()
                    application.on_activate()
                    self.assertEqual(order, expected)
                    self.assertNotIn("ASB_OPEN_WINDOW", os.environ)


class OldPythonSyntaxChecks(unittest.TestCase):
    @unittest.skipIf(sys.version_info < (3, 12), "the tokenizer splits f-strings only from Python 3.12")
    def test_f_strings_parse_on_python_3_10(self):
        # Python 3.10 and 3.11 (Ubuntu 22.04, Debian 12) refuse the quote of an f-string and a backslash inside its replacement fields.
        import tokenize
        found = []
        for path in sorted(itertools.chain(SOURCE.parent.glob("*.py"), Path(__file__).parent.glob("*.py"))):
            quotes = []
            with open(path, "rb") as file:
                for token in tokenize.tokenize(file.readline):
                    if token.type == tokenize.FSTRING_START:
                        quote = token.string.lstrip("rRfF")
                        if quotes and quote.startswith(quotes[-1]):
                            found.append((path.name, token.start[0]))
                        quotes.append(quote)
                    elif token.type == tokenize.FSTRING_END:
                        quotes.pop()
                    elif quotes and token.type == tokenize.STRING and (token.string.lstrip("rRbBuU").startswith(quotes[-1]) or "\\" in token.string):
                        found.append((path.name, token.start[0]))
        self.assertEqual(found, [])


class PythonFloorChecks(unittest.TestCase):
    def test_no_evaluated_union_annotation_without_the_future_import(self):
        # Python 3.9 (the documented board floor) evaluates `X | None` in a def annotation at load and raises TypeError.
        for path in sorted((Path(__file__).parents[1] / "scripts").glob("*.py")):
            tree = ast.parse(path.read_text())
            if any(isinstance(node, ast.ImportFrom) and node.module == "__future__" and any(alias.name == "annotations" for alias in node.names) for node in tree.body):
                continue
            for node in ast.walk(tree):
                if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)):
                    arguments = node.args.posonlyargs + node.args.args + node.args.kwonlyargs + [node.args.vararg, node.args.kwarg]
                    annotations = [node.returns] + [argument.annotation for argument in arguments if argument]
                elif isinstance(node, ast.AnnAssign):
                    annotations = [node.annotation]
                else:
                    continue
                for annotation in filter(None, annotations):
                    unions = [part for part in ast.walk(annotation) if isinstance(part, ast.BinOp) and isinstance(part.op, ast.BitOr)]
                    self.assertEqual(unions, [], f"{path.name}:{node.lineno}")


if __name__ == "__main__":
    unittest.main()
