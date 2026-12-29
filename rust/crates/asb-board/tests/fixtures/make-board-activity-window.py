#!/usr/bin/env python3
"""Makes board-activity-window.json: pure oracle for P11 round table rules (no display).

Use:
    TZ=America/New_York ASB_BASELINE=<worktree of 1.26.0> python3 make-board-activity-window.py [COUNT] > board-activity-window.json
Full 400-view run with another seed:
    SEED=83 TZ=America/New_York ASB_BASELINE=<worktree of 1.26.0> python3 make-board-activity-window.py 400 > /tmp/p11.json
    ASB_BOARD_ACTIVITY_WINDOW=/tmp/p11.json rcargo test --offline -p asb-board --test baseline activity_window
"""
import ast
import copy
from datetime import datetime
import json
import math
import os
from pathlib import Path
import random
import struct
import sys
from types import SimpleNamespace

if os.environ.get("TZ") != "America/New_York":
    sys.exit("Run with TZ=America/New_York.")

COUNT = int(sys.argv[1]) if len(sys.argv) > 1 else 60
SEED = int(os.environ.get("SEED", "11"))
RANDOM = random.Random(SEED)
pick = RANDOM.choice
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
sys.argv = ["asb"]

PANGO_SCALE = 1024

METRICS = {
    "baseCharWidth": 7,
    "wideCharWidth": 13,
    "spaceWidth": 4,
    "semiboldBonus": 1,
    "baseHeight": 14,
    "inkLeft": 1,
    "inkTop": 2,
    "inkRightTrim": 2,
    "inkBottomTrim": 3,
}


def measure_text(text, size_px, weight):
    scale = size_px / 11.0 if size_px > 0 else 1.0
    line_h = max(1, int(math.ceil(METRICS["baseHeight"] * scale)))
    bonus = METRICS["semiboldBonus"] if weight >= 600 else 0

    def char_w(ch):
        if ch in (" ", "\u00a0"):
            return max(1, int(round(METRICS["spaceWidth"] * scale)))
        if ord(ch) > 0x2000:
            return max(1, int(round((METRICS["wideCharWidth"] + bonus) * scale)))
        return max(1, int(round((METRICS["baseCharWidth"] + bonus) * scale)))

    lines = text.split("\n") if text else [""]
    w = max((sum(char_w(ch) for ch in line) for line in lines), default=0)
    h = line_h * max(1, len(lines))
    ink_w = max(0, w - METRICS["inkRightTrim"])
    ink_h = max(1, h - METRICS["inkBottomTrim"])
    return (METRICS["inkLeft"], METRICS["inkTop"], ink_w, ink_h), (0, 0, w, h)


def fbits(value):
    return f"{struct.unpack('>Q', struct.pack('>d', float(value)))[0]:016x}"


class FakeRect:
    def __init__(self, x=0, y=0, width=0, height=0):
        self.x = x
        self.y = y
        self.width = width
        self.height = height


class FakeLayout:
    def __init__(self, text, size_px=11.0, weight=400):
        self._text = text
        self._size_px = float(size_px)
        self._weight = weight

    def set_alignment(self, _align):
        pass

    def get_text(self):
        return self._text

    def get_pixel_extents(self):
        ink, logical = measure_text(self._text, self._size_px, self._weight)
        return FakeRect(*ink), FakeRect(*logical)


class FakeController:
    def __init__(self, **_kw):
        pass

    def connect(self, *_args):
        return 1


class FakeWidget:
    def __init__(self, **_kw):
        self._width = 0
        self._height = 0
        self._visible = True
        self._mapped = True
        self._tooltip = None
        self._accessible_label = None
        self._accessible_desc = None
        self._focused = False

    def add_css_class(self, _c):
        pass

    def add_controller(self, _c):
        pass

    def connect(self, *_args):
        return 1

    def set_child(self, _c):
        pass

    def add_overlay(self, _c):
        pass

    def remove_overlay(self, _c):
        pass

    def set_layout_manager(self, _m):
        pass

    def get_width(self):
        return self._width

    def get_height(self):
        return self._height

    def get_visible(self):
        return self._visible

    def get_mapped(self):
        return self._mapped

    def get_child_visible(self):
        return True

    def set_tooltip_text(self, text):
        self._tooltip = text

    def get_tooltip_text(self):
        return self._tooltip

    def update_property(self, props, values):
        for prop, val in zip(props, values):
            if prop == "label":
                self._accessible_label = val
            elif prop == "desc":
                self._accessible_desc = val

    def reset_property(self, prop):
        if prop == "desc":
            self._accessible_desc = None

    def queue_allocate(self):
        pass

    def queue_draw(self):
        pass

    def queue_resize(self):
        pass

    def add_tick_callback(self, _fn):
        return 1

    def remove_tick_callback(self, _tid):
        pass

    def grab_focus(self):
        self._focused = True

    @classmethod
    def set_css_name(cls, _name):
        pass


class FakeReader(FakeWidget):
    def __init__(self, visible=False, height=0):
        super().__init__()
        self._visible = visible
        self._measure_h = height

    def measure(self, _orientation, _for_size):
        return self._measure_h, self._measure_h, -1, -1


FAKE_NOW_US = 10_000_000

FakeGtk = SimpleNamespace(
    Widget=FakeWidget,
    Overlay=FakeWidget,
    Box=FakeWidget,
    Overflow=SimpleNamespace(HIDDEN=1),
    Orientation=SimpleNamespace(HORIZONTAL="H", VERTICAL="V"),
    SizeRequestMode=SimpleNamespace(HEIGHT_FOR_WIDTH="HFW", CONSTANT_SIZE="CS"),
    AccessibleRole=SimpleNamespace(BUTTON="button"),
    AccessibleProperty=SimpleNamespace(LABEL="label", DESCRIPTION="desc"),
    EventControllerMotion=FakeController,
    EventControllerKey=FakeController,
    EventControllerFocus=FakeController,
    GestureClick=FakeController,
)
FakeGdk = SimpleNamespace(
    KEY_Right=1, KEY_KP_Right=2, KEY_Left=3, KEY_KP_Left=4,
    KEY_Home=5, KEY_KP_Home=6, KEY_End=7, KEY_KP_End=8,
    KEY_Down=9, KEY_KP_Down=10, KEY_Up=11, KEY_KP_Up=12,
    KEY_Return=13, KEY_KP_Enter=14, KEY_space=15, KEY_KP_Space=16,
)
FakePango = SimpleNamespace(
    SCALE=PANGO_SCALE,
    Alignment=SimpleNamespace(CENTER=1),
    Weight=SimpleNamespace(NORMAL=400, SEMIBOLD=600, BOLD=700),
)
FakeGsk = SimpleNamespace(LineCap=SimpleNamespace(ROUND=1, BUTT=0))
FakeGLib = SimpleNamespace(
    PRIORITY_HIGH_IDLE=100,
    idle_add=lambda *_a, **_kw: 1,
    get_monotonic_time=lambda: FAKE_NOW_US,
)

TREE = ast.parse(SOURCE.read_text())
pure_nodes = TREE.body[: next(i for i, n in enumerate(TREE.body) if isinstance(n, ast.Try))]
wanted_classes = {"MessageProxy", "TableCanvas", "RoundTable"}
extra_nodes = [
    copy.deepcopy(n)
    for n in TREE.body
    if (isinstance(n, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "TABLE_KEYS" for t in n.targets))
    or (isinstance(n, ast.ClassDef) and n.name in wanted_classes)
]

asb = {
    "__file__": str(SOURCE),
    "Gtk": FakeGtk,
    "Gdk": FakeGdk,
    "Pango": FakePango,
    "Gsk": FakeGsk,
    "GLib": FakeGLib,
    "ACTIVITY_PATHS": True,
    "CenterLayout": lambda: None,
    "animations_enabled": lambda _w: True,
    "activity_layout": lambda _w, text, size, weight=400, mono=False: FakeLayout(text, size, weight),
}
exec(compile(ast.Module(body=pure_nodes + extra_nodes, type_ignores=[]), str(SOURCE), "exec"), asb)
A = SimpleNamespace(**asb)


class FakeWindow:
    def __init__(self, scale, data, thread, reader_visible, reader_height):
        self.text_scale = scale
        self.data = data
        self.thread = thread
        self.reader = FakeReader(reader_visible, reader_height)
        self.palette = A.activity_palette({
            "background": "#242424", "text": "#ffffff", "accent": "#78aeed", "muted": "#9a9996", "divider": "#383838"
        })

    def machine_hue(self, index):
        return A.accent_guard(A.machine_hue(index), self.palette["accent"], self.palette["win"])

    def table_size_changed(self):
        pass

    def render_center(self):
        pass


TITLES = [
    "docs", "release-plan", "parser-review", "ui-polish", "a-b", "fix_bug_now",
    "short", "", "very-long-session-title-over-twenty-four-characters",
    "café-e\u0301-review", "東京-build-task", "rocket-🚀-deploy",
    "one.two.three.four", "alpha beta gamma delta", "----tail",
    "exact24characterslong123", "exact25characterslong1234",
    "elevenchars", "ninechars", "eightchr", "twelve-words",
    "worker-01", "worker-02", "backend-api-migration",
]
APPS = ["codex", "claude", "opencode", "pi", "antigravity", "mcode", ""]
STATES = ["local", "online", "offline", "other"]
STATUSES = ["accepted", "written", "held", "not-sent", "unknown"]
BASE_MS = int(datetime(2026, 7, 13, 8, 0).timestamp() * 1000)


def make_reply():
    n_machines = pick([1, 2, 3, 4, 5, 6])
    machines = []
    for m in range(n_machines):
        name = pick([f"Desk-{m}", f"Studio Workstation {m}", f"Node {m}", f"Mac-{m}"])
        state = "local" if m == 0 and pick([True, False]) else pick(STATES)
        machines.append({"machineId": f"m{m}", "name": name, "state": state})

    n_seats = pick([0, 1, 2, 3, 5, 8, 12, 16, 24] if RANDOM.random() < 0.7 else [RANDOM.randint(0, 24)])
    seats = []
    for s in range(n_seats):
        if s == n_seats - 1 and pick([True, False, False]):
            sid = f"unknown:m{s % n_machines}"
            title = ""
        else:
            sid = f"s{s}"
            title = pick(TITLES)
        mid = "missing-m" if (s == 0 and RANDOM.random() < 0.08) else f"m{s % n_machines}"
        seats.append({"id": sid, "title": title, "app": pick(APPS), "machineId": mid, "order": s})

    unit = pick(["hour", "day"])
    step_ms = 3_600_000 if unit == "hour" else 86_400_000
    n_buckets = pick([6, 24]) if unit == "hour" else pick([3, 7])
    starts = [BASE_MS + i * step_ms for i in range(n_buckets)]
    now_ms = starts[-1] + step_ms // 2

    messages = []
    if n_seats >= 1 and pick([True, True, True, False]):
        pair_mode = pick(["sparse", "dense", "equal", "bad_mix"])
        n_msgs = pick([1, 4, 15, 40, 90])
        seat_ids = [s["id"] for s in seats]
        if pair_mode == "equal" and len(seat_ids) >= 3:
            # Deliberately equal counts across multiple pairs
            for idx in range(min(6, len(seat_ids) - 1)):
                a, b = seat_ids[0], seat_ids[idx + 1]
                for k in range(3):
                    messages.append({
                        "id": f"msg-{len(messages)}", "from": a if k % 2 == 0 else b, "to": b if k % 2 == 0 else a,
                        "atMs": starts[idx % len(starts)] + k * 60_000,
                        "status": "accepted", "reason": "", "fromLabel": "", "toLabel": "",
                    })
        else:
            for k in range(n_msgs):
                a = pick(seat_ids)
                b = pick(seat_ids)
                if pair_mode == "bad_mix":
                    st = pick(["not-sent", "not-sent", "accepted", "written", "held", "unknown"])
                else:
                    st = pick(["accepted", "accepted", "accepted", "written", "held", "not-sent", "unknown"])
                fl = pick(["helper-1", "helper-2", "helper-3", "helper-4", "helper-5", "helper-6", ""]) if a.startswith("unknown:") else ""
                tl = pick(["helper-a", "helper-b", ""]) if b.startswith("unknown:") else ""
                messages.append({
                    "id": f"msg-{k}", "from": a, "to": b,
                    "atMs": pick(starts) + RANDOM.randrange(0, step_ms),
                    "status": st, "reason": "Machine offline" if st == "not-sent" else "",
                    "fromLabel": fl, "toLabel": tl,
                })

    return {
        "nowMs": now_ms,
        "machines": machines,
        "seats": seats,
        "messages": messages,
        "buckets": {"unit": unit, "startsMs": starts},
    }


def make_thread(reply, view, chord_keys):
    kind = pick(["none", "none", "all", "status", "time", "pair", "session"])
    if kind == "none":
        return None
    if kind == "all":
        return {"kind": "all", "key": None}
    if kind == "status":
        return {"kind": "status", "key": pick(STATUSES)}
    if kind == "time":
        starts = reply["buckets"]["startsMs"]
        step = 3_600_000 if reply["buckets"]["unit"] == "hour" else 86_400_000
        s = pick(starts)
        return {"kind": "time", "key": (s, s + step)}
    if kind == "pair" and chord_keys:
        return {"kind": "pair", "key": pick(chord_keys)}
    if kind == "session" and view["seated"]:
        return {"kind": "session", "key": pick(view["seated"])}
    return None


def encode_thread(t):
    if t is None:
        return None
    if t["kind"] == "all":
        return ["all"]
    if t["kind"] == "status":
        return ["status", t["key"]]
    if t["kind"] == "time":
        return ["time", fbits(t["key"][0]), fbits(t["key"][1])]
    if t["kind"] == "pair":
        return ["pair", list(t["key"])]
    return ["session", t["key"]]


def encode_hover(h):
    return {
        "seat": h["seat"],
        "chord": list(h["chord"]) if h["chord"] else None,
        "focus": h["focus"],
        "chord_focus": list(h["chord_focus"]) if h["chord_focus"] else None,
        "row": list(h["row"]) if h["row"] else None,
    }


def snapshot_labels_and_key(table):
    labels = {}
    for sid in table.pins:
        lbl = table.labels[sid]
        proxy = table.proxies[("pin", sid)]
        labels[sid] = {
            "shown": lbl["shown"],
            "box": [fbits(v) for v in lbl["box"]],
            "text": lbl["text"],
            "place": lbl["place"],
            "ring": fbits(lbl["ring"]),
            "tip": proxy.get_tooltip_text(),
        }
    key = None
    if table.key is not None:
        k = table.key
        key = {
            "shown": k["shown"],
            "box": [fbits(v) for v in k["box"]],
            "middle": fbits(k["middle"]),
            "widths": [fbits(k["widths"][0]), fbits(k["widths"][1])],
            "accent": k["accent"],
            "desc": table._accessible_desc,
            "items": [
                {
                    "kind": it["kind"],
                    "x": fbits(it["x"]),
                    "text": it["layout"].get_text(),
                    "tx": fbits(it["tx"]),
                    "w": fbits(it["w"]),
                    "h": fbits(it["h"]),
                    "groups": [
                        {"x": fbits(g["x"]), "width": fbits(g["width"]), "text": g["layout"].get_text(), "tx": fbits(g["tx"]), "h": fbits(g["h"])}
                        for g in it.get("groups", [])
                    ],
                }
                for it in k["items"]
            ],
        }
    return labels, key


def snapshot_state_and_crossings(table):
    st = table.state()
    open_chords, open_pins = table.open_lit()
    ring_pins = table.ring_pins()
    th = table.thread_hover(st)
    lit_chords, lit_pins = table.lit(st)
    tones = [[list(c["key"]), table.chord_tone(c, st, (lit_chords, lit_pins))] for c in table.chords]
    hot = frozenset(c["key"] for c, t in ((c, table.chord_tone(c, st, (lit_chords, lit_pins))) for c in table.chords) if t in ("hover", "lit", "top"))
    table.over_memo = None
    over = table.plate_crossings(hot)
    return {
        "state": {
            "chord": list(st[0]) if st[0] else None,
            "seat": st[1],
            "thread": encode_thread(st[2]),
            "flying": sorted(list(k) for k in st[3]),
            "pin": st[4],
        },
        "openLit": [sorted(list(k) for k in open_chords), sorted(open_pins)],
        "ringPins": sorted(ring_pins),
        "threadHover": [th[0], list(th[1])] if th else None,
        "lit": [sorted(list(k) for k in lit_chords), sorted(lit_pins)],
        "hoverDimsPtr": table.hover_dims(st, True),
        "hoverDimsFocus": table.hover_dims(st, False),
        "tones": tones,
        "chosen": table.chosen_seats(),
        "plateCrossings": {
            "litOver": {s: [list(k) for k in ks] for s, ks in table.lit_over.items()},
            "restOver": {s: [list(k) for k in ks] for s, ks in table.rest_over.items()},
            "over": {s: [list(k) for k in ks] for s, ks in over.items()},
        },
    }


def mixed_stroke_py(chord, width, scale):
    if not chord["fails"] or chord["trim"][1] <= chord["trim"][0]:
        return None
    low, high = chord["trim"]
    gap = (2 * scale + width / 2) / chord["table"][1][-1]
    low, high = low + (gap if low else 0), high - (gap if high < 1 else 0)
    steps = max(2, math.ceil((high - low) * chord["table"][1][-1] / 4))
    pts = [A.curve_point(chord["table"], low + (high - low) * index / steps) for index in range(steps + 1)]
    return [[fbits(p[0]), fbits(p[1])] for p in pts]


STEPS_LIST = ["next", "previous", "first", "last", "down", "up"]
OUT = {"seed": SEED, "metrics": METRICS, "views": []}

for idx in range(COUNT):
    reply = make_reply()
    all_ids = [s["id"] for s in reply["seats"]]
    selected = RANDOM.sample(all_ids, min(len(all_ids), pick([0, 0, 1, 2]))) if all_ids else []
    view = A.messages_view(reply, selected)

    width = pick([200, 320, 440, 480, 560, 720, 968, 1400, RANDOM.randint(200, 1400)])
    height = pick([200, 320, 440, 480, 560, 720, 1000, RANDOM.randint(200, 1400)])
    narrow = pick([True, False])
    scale = pick([1.0, 1.25, 1.5, 2.0])
    reader_visible = narrow and pick([True, False])
    reader_height = pick([0, 40, 96, 180]) if reader_visible else 0

    placed_set = set(view["seated"])
    c_keys = [k for k, p in view["pairs"].items() if p["a"] in placed_set and p["b"] in placed_set and p["a"] != p["b"]]
    thread = make_thread(reply, view, c_keys)

    FAKE_NOW_US = 10_000_000
    win = FakeWindow(scale, reply, thread, reader_visible, reader_height)
    table = A.RoundTable(win)
    table.narrow = narrow
    table.canvas._width = width
    table.canvas._height = height

    # Initial hover/focus and flights
    hover_init = {"seat": None, "chord": None, "focus": None, "chord_focus": None, "row": None}
    if view["seated"] and pick([True, False]):
        hover_init["seat"] = pick(view["seated"])
    if c_keys and pick([True, False]):
        hover_init["chord"] = pick(c_keys)
    if view["seated"] and pick([True, False]):
        hover_init["focus"] = pick(view["seated"])
    if c_keys and pick([True, False]):
        hover_init["chord_focus"] = pick(c_keys)
    if c_keys and pick([True, False]):
        hover_init["row"] = pick(c_keys)
    table.hover = dict(hover_init)

    init_flights = []
    if c_keys and pick([True, False, False]):
        for f_i in range(pick([1, 2])):
            fk = pick(c_keys)
            f_start = FAKE_NOW_US + pick([-500_000, 0, 200_000])
            init_flights.append({"key": fk, "from": fk[0], "to": fk[1], "end": pick([1, 0.85]), "start": f_start, "ringed": False})
    table.flights = copy.deepcopy(init_flights)

    table.update(view)

    g = table.geometry
    geom_snap = {
        "W": fbits(g["W"]), "H": fbits(g["H"]), "KH": fbits(g["KH"]), "S": fbits(g["S"]),
        "cx": fbits(g["cx"]), "cy": fbits(g["cy"]),
        "Ro": fbits(g["Ro"]), "Ri": fbits(g["Ri"]), "Rp": fbits(g["Rp"]), "Rc": fbits(g["Rc"]),
        "ids": list(g["ids"]),
        "mach": [[m, fbits(a["start"]), fbits(a["end"]), fbits(a["mid"])] for m, a in g["mach"].items()],
        "seat": [[s, fbits(a)] for s, a in g["seat"].items()],
        "slot": fbits(g["slot"]),
    }

    chords_snap = []
    for c in table.chords:
        proxy = table.proxies[("chord", c["key"])]
        chords_snap.append({
            "key": list(c["key"]),
            "points": [[fbits(p[0]), fbits(p[1])] for p in c["points"]],
            "bad": c["bad"],
            "width": fbits(c["width"]),
            "fails": [[[fbits(p[0]), fbits(p[1])] for p in pts] for pts in c["fails"]],
            "trim": [fbits(c["trim"][0]), fbits(c["trim"][1])],
            "endWidth": fbits(c["end_width"]),
            "ends": [c["a"] in c["ends"], c["b"] in c["ends"]],
            "bounds": list(proxy.bounds),
            "mixedStroke": mixed_stroke_py(c, c["width"], scale),
        })

    mach_items_snap = [
        [mid, [[it["layout"].get_text(), fbits(it["x"]), fbits(it["y"]), fbits(it["w"]), fbits(it["h"]), it["role"]] for it in entries]]
        for mid, entries in table.machine_items.items()
    ]

    pin_texts_snap = {
        sid: {
            "names": [t["layout"].get_text() for t in pin["texts"]],
            "whole": pin["whole"],
            "late": pin["late"],
        }
        for sid, pin in table.pins.items()
    }

    proxies_snap = []
    for proxy in table.proxy_order:
        k = ["pin", proxy.key[1]] if proxy.key[0] == "pin" else ["chord", list(proxy.key[1])]
        proxies_snap.append([k, proxy.name, proxy.get_tooltip_text()])

    labels_snap, key_snap = snapshot_labels_and_key(table)
    sc_snap = snapshot_state_and_crossings(table)
    init_reader_top, init_reader_extra = table.reader_top, table.reader_extra

    # The reader made the table taller: the next layout with the labels of now, and then the reader hides.
    grown_snap = None
    if init_reader_extra:
        table.canvas._height = height + init_reader_extra
        grown_snap = []
        for is_shown in (True, False):
            win.reader._visible = is_shown
            table.layout_table(preserve_labels=True)
            grown_labels, grown_key = snapshot_labels_and_key(table)
            grown_snap.append({
                "KH": fbits(table.geometry["KH"]), "S": fbits(table.geometry["S"]), "cy": fbits(table.geometry["cy"]),
                "seat": [[s, fbits(a)] for s, a in table.geometry["seat"].items()],
                "labels": grown_labels, "key": grown_key, "readerTop": table.reader_top, "readerExtra": table.reader_extra,
            })
        win.reader._visible = True
        table.canvas._height = height
        table.reader_top = table.reader_extra = 0
        table.layout_table(preserve_labels=False)

    # Hit test points
    hit_pts = []
    if g["ids"]:
        s0 = g["ids"][0]
        hit_pts.append(A.table_point(g, g["Rp"], g["seat"][s0]))
        if table.labels[s0]["shown"]:
            bx = table.labels[s0]["box"]
            hit_pts.append(((bx[0] + bx[2]) / 2, (bx[1] + bx[3]) / 2))
    if table.chords:
        hit_pts.append(table.chords[0]["table"][0][32])
    for _ in range(3):
        hit_pts.append((RANDOM.uniform(0, width), RANDOM.uniform(0, height)))
    hits_snap = []
    for hx, hy in hit_pts:
        hs, hc = table.hit(hx, hy)
        hits_snap.append([fbits(hx), fbits(hy), hs, list(hc) if hc else None])

    # seat_chords and step_focus
    seat_chords_snap = [[sid, [list(k) for k in table.seat_chords(sid)]] for sid in list(table.pins)[:3]]
    focus_steps_snap = []
    if table.pins:
        test_pin = pick(list(table.pins))
        for st_name in STEPS_LIST:
            table.chord_from = None
            for p in table.proxies.values():
                p._focused = False
            table.step_focus(("pin", test_pin), st_name)
            focused_key = next((k for k, p in table.proxies.items() if p._focused), None)
            fk_enc = (["pin", focused_key[1]] if focused_key[0] == "pin" else ["chord", list(focused_key[1])]) if focused_key else None
            focus_steps_snap.append([["pin", test_pin], None, st_name, fk_enc, table.chord_from])
    if table.chords:
        test_chord = pick(table.chords)["key"]
        for cfrom in (None, test_chord[0], test_chord[1]):
            for st_name in STEPS_LIST:
                table.chord_from = cfrom
                for p in table.proxies.values():
                    p._focused = False
                table.step_focus(("chord", test_chord), st_name)
                focused_key = next((k for k, p in table.proxies.items() if p._focused), None)
                fk_enc = (["pin", focused_key[1]] if focused_key[0] == "pin" else ["chord", list(focused_key[1])]) if focused_key else None
                focus_steps_snap.append([["chord", list(test_chord)], cfrom, st_name, fk_enc, table.chord_from])
        # Also test proxy_focus chord accessible label with and without chord_from
        cproxy = table.proxies[("chord", test_chord)]
        chord_focus_labels = []
        for cfrom in (None, test_chord[0], test_chord[1]):
            table.chord_from = cfrom
            table.proxy_focus(cproxy, True)
            chord_focus_labels.append([list(test_chord), cfrom, cproxy._accessible_label])
            table.proxy_focus(cproxy, False)
    else:
        chord_focus_labels = []

    # Preserve step list (3 steps mutating thread / hover / focus with preserve=True)
    preserve_steps = []
    # Re-reset hover to hover_init and re-layout clean before preserve sequence
    table.hover = dict(hover_init)
    table.reader_top = table.reader_extra = 0
    table.layout_table(preserve_labels=False)
    for _ in range(3):
        new_thread = make_thread(reply, view, table.chord_keys)
        win.thread = new_thread
        new_hover = {"seat": None, "chord": None, "focus": None, "chord_focus": None, "row": None}
        if table.pins and pick([True, False]):
            new_hover["focus"] = pick(list(table.pins))
        if table.chord_keys and pick([True, False]):
            new_hover["chord_focus"] = pick(table.chord_keys)
        if table.pins and pick([True, False]):
            new_hover["seat"] = pick(list(table.pins))
        if table.chord_keys and pick([True, False]):
            new_hover["chord"] = pick(table.chord_keys)
        table.hover = new_hover
        table.place_labels(preserve=True)
        pl, pk = snapshot_labels_and_key(table)
        psc = snapshot_state_and_crossings(table)
        preserve_steps.append({
            "thread": encode_thread(new_thread),
            "hover": encode_hover(new_hover),
            "labels": pl,
            "keyShown": pk["shown"] if pk else None,
            "keyDesc": pk["desc"] if pk else None,
            "state": psc,
        })

    # Frame test on every 4th view
    frame_case = None
    if idx % 4 == 0 and len(reply["seats"]) >= 2:
        reply2 = make_reply()
        view2 = A.messages_view(reply2, [])
        if view2["seated"] != view["seated"]:
            win.data = reply2
            win.thread = None
            table.reader_top = table.reader_extra = 0
            FAKE_NOW_US = 20_000_000
            table.update(view2, animate=True)
            if table.move is not None:
                frames = []
                for dt_ms in (-50, 0, 50, 100, 149, 150, 199, 200, 299, 300, 400, 500, 600):
                    t_us = 20_000_000 + dt_ms * 1000
                    f_seats, f_arcs, _f_items, f_chords, f_leaving, f_enter = table.frame(t_us)
                    frames.append({
                        "nowUs": t_us,
                        "seats": [[s, fbits(a)] for s, a in f_seats.items()],
                        "arcs": [[m, fbits(a["start"]), fbits(a["end"]), fbits(a["mid"])] for m, a in f_arcs.items()],
                        "usePrevChords": f_chords[0][0] is table.move["previous"]["chords"],
                        "chordFade": fbits(f_chords[0][1]),
                        "leaving": [[s, fbits(a)] for s, a in f_leaving],
                        "enter": [[s, fbits(a)] for s, a in f_enter.items()],
                    })
                frame_case = {"reply2": reply2, "moveStartUs": 20_000_000, "frames": frames}

    # Fly + tick test on every 8th view
    flight_case = None
    if idx % 8 == 0 and table.chord_keys:
        table.stop_motion()
        records = []
        for r_i in range(8):
            if r_i < 7:
                a, b = pick(table.chord_keys)
                if pick([True, False]):
                    a, b = b, a
            else:
                a, b = "not-seated-a", "not-seated-b"
            records.append({
                "id": f"f-{r_i}", "from": a, "to": b, "atMs": BASE_MS + r_i * 1000,
                "status": "not-sent" if r_i % 3 == 0 else "accepted", "reason": "", "fromLabel": "", "toLabel": "",
            })
        FAKE_NOW_US = 50_000_000
        table.fly(records)
        ticks = []
        for dt_ms in (0, 150, 160, 899, 900, 1050, 1200, 1320, 1500):
            FAKE_NOW_US = 50_000_000 + dt_ms * 1000
            keep = table.tick(None, None)
            ticks.append({
                "nowUs": FAKE_NOW_US,
                "keep": keep,
                "flights": [[list(f["key"]), f["from"], f["to"], fbits(f["end"]), f["start"], f["ringed"]] for f in table.flights],
                "rings": [[r["seat"], r["start"]] for r in table.rings],
                "sendUntil": sorted(table.send_until.items()),
            })
        flight_case = {"startUs": 50_000_000, "records": records, "ticks": ticks}

    OUT["views"].append({
        "reply": reply,
        "selected": selected,
        "width": width,
        "height": height,
        "narrow": narrow,
        "scale": fbits(scale),
        "readerVisible": reader_visible,
        "readerHeight": reader_height,
        "thread": encode_thread(thread),
        "hover": encode_hover(hover_init),
        "flights": [[list(f["key"]), f["from"], f["to"], fbits(f["end"]), f["start"], f["ringed"]] for f in init_flights],
        "nowUs": 10_000_000,
        "init": {
            "geometry": geom_snap,
            "chords": chords_snap,
            "machineItems": mach_items_snap,
            "pinTexts": pin_texts_snap,
            "proxies": proxies_snap,
            "labels": labels_snap,
            "key": key_snap,
            "readerTop": init_reader_top,
            "readerExtra": init_reader_extra,
            "grown": grown_snap,
            "state": sc_snap,
            "hits": hits_snap,
            "seatChords": seat_chords_snap,
            "focusSteps": focus_steps_snap,
            "chordFocusLabels": chord_focus_labels,
        },
        "preserveSteps": preserve_steps,
        "frameCase": frame_case,
        "flightCase": flight_case,
    })

# --- 200 random palettes and text scales for ActivityWindow CSS byte-for-byte comparison ---
def rand_hex():
    return f"#{RANDOM.randrange(256):02x}{RANDOM.randrange(256):02x}{RANDOM.randrange(256):02x}"


def build_baseline_activity_css(colors, is_custom, css_scope, s, extra_css):
    palette = A.activity_palette(colors)
    if not is_custom:
        palette["divider"] = palette["rule"]
    scope = ".asb-activity" + css_scope
    ring = palette["accent"] if is_custom else "@accent_color"
    raised = palette["track"]
    checked = A.contrast_floor(palette["accent"], palette["text"], raised)
    unchecked = A.contrast_floor(palette["dim"], palette["text"], A.mix_color(palette["win"], palette["text"], .10))
    icon = round(16 * s)
    give = (icon - 16) // 2
    spacing = 4 - give // 2
    controls = (
        f"{scope} .asb-activity-toolbar windowcontrols button image {{ padding: {max(0, 4 - give)}px; }}\n"
        f"{scope} .asb-activity-toolbar .asb-period-menu > button > box {{ border-spacing: {max(0, 6 - give)}px; }}\n"
    ) if give else ""
    mhue = lambda idx: A.accent_guard(A.machine_hue(idx), palette["accent"], palette["win"])
    hues = "".join(
        f"{scope} .asb-activity-hue-{index} {{ background: {mhue(index)}; }}\n"
        f"{scope} .asb-activity-hue-{index}.asb-activity-hollow {{ background: none; border: 1.5px solid {mhue(index)}; min-width: 4px; min-height: 4px; }}\n"
        for index in range(len(A.MACHINE_HUES))
    )
    css = hues + f"""
{scope} {{ background: {palette['win']}; color: {palette['text']}; }}
{scope}.asb-custom .top-bar {{ background: {palette['win']}; color: {palette['text']}; box-shadow: none; }}
{scope}.asb-custom .linked > button {{ background: alpha({palette['text']}, .08); color: {palette['text']}; }}
{scope}.asb-custom .linked > button:hover:not(:checked) {{ background: alpha({palette['text']}, .14); }}
{scope} .linked > button:checked {{ background: {raised}; color: {checked}; font-weight: 700; }}
{scope} .linked > button:not(:checked) {{ color: {unchecked}; font-weight: 400; }}
{scope} .linked > button:not(:checked):hover {{ color: {palette['text']}; }}
{scope}.asb-custom :focus-visible {{ outline-color: {palette['accent']}; }}
{scope} button:focus-visible, {scope} checkbutton:focus-visible,
{scope} expander-widget:focus-visible > box > title {{ outline: 2px solid {ring}; outline-offset: 1px; }}
{scope} checkbutton:focus-visible > check {{ outline: none; }}
{scope} button.suggested-action {{ background: {palette['accent']}; color: {palette['win']}; }}
{scope} .asb-activity-toolbar {{ background: {palette['win']}; }}
{scope} .asb-activity-toolbar windowcontrols button {{ min-height: 24px; min-width: 22px; padding: 2px; }}
{scope} .asb-activity-toolbar windowcontrols button image, {scope} .asb-activity-toolbar .asb-period-menu arrow {{ -gtk-icon-size: {icon}px; }}
{scope} .asb-activity-toolbar .asb-period-menu arrow {{ min-width: {icon}px; min-height: {icon}px; }}
{controls}{scope} .asb-activity-toolbar .asb-period-menu > button, {scope} .asb-activity-toolbar .linked > button,
{scope} .asb-activity-toolbar menubutton > button {{ min-height: {24 * s:g}px; padding: 0 8px; font-size: {12 * s:g}px; }}
{scope} .asb-activity-toolbar .asb-period-menu > button, {scope} .asb-activity-toolbar .linked > button,
{scope} .asb-activity-toolbar menubutton > button {{ padding: 0 {max(0, 8 - give)}px; }}
{scope} .asb-period-menu > popover {{ padding: 0; }}
{scope} .asb-period-item {{ font-size: {13 * s:g}px; min-height: {28 * s:g}px; }}
{scope} .asb-period-shortcut {{ font-size: {12 * s:g}px; }}
{scope}.asb-custom popover > contents, {scope}.asb-custom popover > arrow {{ background: {palette['float']}; color: {palette['text']};
  border: 1px solid {palette['popup']}; }}
{scope}.asb-scroll-edge .top-bar {{ box-shadow: inset 0 -1px {palette['rule']}; }}
{scope} .asb-dim {{ color: {palette['dim']}; }}
{scope} .asb-mono {{ font-feature-settings: "tnum"; }}
{scope} .asb-paths-note {{ font-size: {12 * s:g}px; }}
{scope} .asb-error-title {{ font-size: {26 * s:g}px; font-weight: 700; }}
{scope}.asb-status-compact .asb-error-title {{ font-size: {20 * s:g}px; }}
{scope} .asb-error-text {{ font-size: {13 * s:g}px; }}
{scope} .asb-error-reason {{ font-size: {12 * s:g}px; }}
{scope} .asb-error-command {{ font-family: monospace; font-size: {13 * s:g}px; background: {palette['rule']}; border-radius: {4 * s:g}px;
  padding: {2 * s:g}px {6 * s:g}px; }}
{scope} .asb-activity-dot {{ min-width: 7px; min-height: 7px; border-radius: 50%; }}
""" + extra_css
    return palette, icon, spacing, css


CSS_SCALES = [0.75, 0.9, 1.0, 1.1, 1.2, 1.25, 1.3333, 1.5, 1.75, 2.0, 2.25, 2.5]
css_cases = []
for ci in range(200):
    colors = {
        "background": pick(["#000000", "#171c22", "#242424", "#fafafa", "#ffffff", rand_hex()]),
        "text": pick(["#ffffff", "#f2f5f7", "#111111", "#242424", rand_hex()]),
        "accent": pick(["#3584e4", "#f3c66b", "#b692c3", "#00898a", rand_hex()]),
        "muted": pick(["#9a9996", "#666666", "#aaaaaa", rand_hex()]),
        "divider": pick(["#383838", "#e0e0e0", "#000000", rand_hex()]),
    }
    is_custom = pick([True, False])
    css_scope = f".asb-activity-{ci + 1}"
    s = pick(CSS_SCALES)
    extra = f"{css_scope} .asb-extra {{ padding: {ci % 7}px; }}\n" if ci % 3 == 0 else ""
    pal, icon, spacing, css = build_baseline_activity_css(colors, is_custom, css_scope, s, extra)
    css_cases.append({
        "colors": colors,
        "custom": is_custom,
        "scope": css_scope,
        "scale": fbits(s),
        "extra": extra,
        "divider": pal["divider"],
        "icon": icon,
        "spacing": spacing,
        "css": css,
    })
OUT["cssCases"] = css_cases

json.dump(OUT, sys.stdout, separators=(",", ":"), ensure_ascii=False)
sys.stdout.write("\n")
