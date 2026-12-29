#!/usr/bin/env python3
"""Makes board-usage-parts.json: pure oracle for P14 usage parts (bars, facts, key lines, rows, ring, time chart).

Use:
    TZ=America/New_York ASB_BASELINE=<worktree of 1.26.0> python3 make-board-usage-parts.py [COUNT] > board-usage-parts.json
Another seed (default COUNT=100, rings=COUNT//2; use 1000 for a full run):
    SEED=99 TZ=America/New_York ASB_BASELINE=<worktree of 1.26.0> python3 make-board-usage-parts.py 1000 > /tmp/alt.json
    ASB_BOARD_USAGE_PARTS=/tmp/alt.json rcargo test --offline -p asb-board --test baseline usage_parts
"""
import ast
import copy
from datetime import datetime
import hashlib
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

COUNT = int(sys.argv[1]) if len(sys.argv) > 1 else 100
RING_COUNT = max(1, COUNT // 2)
SEED = int(os.environ.get("SEED", "14"))
RANDOM = random.Random(SEED)
pick = RANDOM.choice
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
sys.argv = ["asb"]

# --- Pure fake GTK/Pango/Gsk/Graphene/Adw/GLib layer so real 1.26.0 classes run with zero display ---

PANGO_SCALE = 1024

# Deterministic made-up font metrics table shared with Rust (written into the fixture).
METRICS = {
    "baseCharWidth": 7,
    "wideCharWidth": 13,
    "spaceWidth": 4,
    "boldBonus": 1,
    "semiboldBonus": 1,
    "monoWidth": 8,
    "baseHeight": 14,
    "baselineRatio": 0.78,
}


def measure_text(text, size_px, weight, mono, wrap_width_px=-1, max_lines=0):
    """Deterministic text layout size (width, height, baseline_pango) from METRICS."""
    scale = size_px / 11.0 if size_px > 0 else 1.0
    line_h = max(1, int(math.ceil(METRICS["baseHeight"] * scale)))
    baseline = int(round(line_h * METRICS["baselineRatio"] * PANGO_SCALE))
    bonus = METRICS["boldBonus"] if weight >= 700 else (METRICS["semiboldBonus"] if weight >= 600 else 0)

    def char_w(ch):
        if mono:
            return max(1, int(round((METRICS["monoWidth"] + bonus) * scale)))
        if ch in (" ", "\u00a0"):
            return max(1, int(round(METRICS["spaceWidth"] * scale)))
        if ord(ch) > 0x2000:
            return max(1, int(round((METRICS["wideCharWidth"] + bonus) * scale)))
        return max(1, int(round((METRICS["baseCharWidth"] + bonus) * scale)))

    def raw_line_width(line):
        return sum(char_w(ch) for ch in line)

    lines = text.split("\n") if text else [""]
    if wrap_width_px >= 0:
        wrapped = []
        limit = max(1, wrap_width_px)
        for line in lines:
            w = raw_line_width(line)
            if w <= limit:
                wrapped.append(w)
            else:
                count = max(1, int(math.ceil(w / limit)))
                for _ in range(count):
                    wrapped.append(min(w, limit))
        lines_w = wrapped
    else:
        lines_w = [raw_line_width(line) for line in lines]

    if max_lines < 0:
        lines_w = lines_w[: -max_lines]
    width = max(lines_w, default=0)
    height = line_h * max(1, len(lines_w))
    return width, height, baseline


class FakePoint:
    def init(self, x, y):
        self.x, self.y = float(x), float(y)
        return self


class FakeSize:
    def init(self, w, h):
        self.w, self.h = float(w), float(h)
        return self


class FakeRect:
    def init(self, x, y, w, h):
        self.x, self.y, self.w, self.h = float(x), float(y), float(w), float(h)
        return self


class FakeRoundedRect:
    def init(self, bounds, tl, tr, br, bl):
        self.bounds = bounds
        self.radius = tl.w
        return self

    def init_from_rect(self, bounds, radius):
        self.bounds = bounds
        self.radius = float(radius)
        return self


class FakeTransform:
    @classmethod
    def new(cls):
        return cls()

    def __init__(self):
        self.tx = 0.0
        self.ty = 0.0

    def translate(self, pt):
        self.tx += pt.x
        self.ty += pt.y
        return self


def fbits(value):
    """Hex IEEE-754 bits of a float for exact bit comparison."""
    return struct.pack(">d", float(value)).hex()


def number(value):
    """An int as it is, and the bits of a float: `sum` treats the two in different ways."""
    return value if isinstance(value, int) else fbits(value)


class FakePathBuilder:
    @classmethod
    def new(cls):
        return cls()

    def __init__(self):
        self.ops = []

    def add_circle(self, pt, radius):
        self.ops.append(f"O {fbits(pt.x)} {fbits(pt.y)} {fbits(radius)}")

    def move_to(self, x, y):
        self.ops.append(f"M {fbits(x)} {fbits(y)}")

    def line_to(self, x, y):
        self.ops.append(f"L {fbits(x)} {fbits(y)}")

    def cubic_to(self, x1, y1, x2, y2, x3, y3):
        self.ops.append(f"C {fbits(x1)} {fbits(y1)} {fbits(x2)} {fbits(y2)} {fbits(x3)} {fbits(y3)}")

    def close(self):
        self.ops.append("Z")

    def to_path(self):
        return ";".join(self.ops)


class FakeSnapshot:
    def __init__(self):
        self.ops = []

    def push_rounded_clip(self, rounded):
        b = rounded.bounds
        self.ops.append(("clip", fbits(b.x), fbits(b.y), fbits(b.w), fbits(b.h), fbits(rounded.radius)))

    def append_color(self, color, bounds):
        self.ops.append(("color", color, fbits(bounds.x), fbits(bounds.y), fbits(bounds.w), fbits(bounds.h)))

    def pop(self):
        self.ops.append(("pop",))


class FakeLayout:
    def __init__(self, text, size_px=11.0, weight=400, mono=False):
        self._text = text
        self._size_px = float(size_px)
        self._weight = weight
        self._mono = mono
        self._width = -1
        self._height = 0
        self._ellipsize = 0

    def set_text(self, text, _len=-1):
        self._text = text

    def set_width(self, width):
        self._width = width

    def get_width(self):
        return self._width

    def set_height(self, height):
        self._height = height

    def set_alignment(self, _align):
        pass

    def set_wrap(self, _wrap):
        pass

    def set_ellipsize(self, mode):
        self._ellipsize = mode

    def set_attributes(self, _attrs):
        pass

    def set_font_description(self, _font):
        pass

    def _measure(self):
        wrap_w = self._width // PANGO_SCALE if self._width >= 0 else -1
        if self._ellipsize and wrap_w >= 0 and self._height == 0:
            w, h, b = measure_text(self._text, self._size_px, self._weight, self._mono, -1, 0)
            return min(w, wrap_w), h, b
        return measure_text(self._text, self._size_px, self._weight, self._mono, wrap_w, self._height)

    def get_pixel_size(self):
        w, h, _ = self._measure()
        return w, h

    def get_pixel_extents(self):
        w, h, _ = self._measure()
        rect = SimpleNamespace(x=0, y=0, width=w, height=h)
        return rect, rect

    def get_baseline(self):
        return self._measure()[2]


class FakeAnimation:
    @classmethod
    def new(cls, widget, start, end, duration, target):
        return cls(target)

    def __init__(self, target):
        self.target = target
        self.playing = False
        self.resets = 0
        self.plays = 0

    def set_easing(self, _easing):
        pass

    def reset(self):
        self.playing = False
        self.resets += 1

    def play(self):
        self.playing = True
        self.plays += 1


class FakeController:
    def connect(self, *_args):
        pass


class FakeWidget:
    def __init__(self, **_kwargs):
        self._width = 0
        self._height = 0
        self._scale_factor = 1
        self._has_focus = False
        self._has_tooltip = False
        self._accessible_label = ""
        self._root = SimpleNamespace(palette={"win": "#242424", "text": "#ffffff", "dim": "#9a9996", "accent": "#3584e4", "rule": "#383838", "popup": "#666666", "float": "#303030"}, colors=None)
        self._size_request = (-1, -1)
        self._tooltip_queries = 0

    def connect(self, *_args):
        pass

    def add_controller(self, *_args):
        pass

    def queue_draw(self):
        pass

    def queue_resize(self):
        pass

    def set_has_tooltip(self, value):
        self._has_tooltip = bool(value)

    def get_has_tooltip(self):
        return self._has_tooltip

    def set_size_request(self, w, h):
        self._size_request = (int(w), int(h))

    def get_width(self):
        return self._width

    def get_height(self):
        return self._height

    def get_scale_factor(self):
        return self._scale_factor

    def has_focus(self):
        return self._has_focus

    def get_root(self):
        return self._root

    def trigger_tooltip_query(self):
        self._tooltip_queries += 1

    def update_property(self, props, values):
        for prop, val in zip(props, values):
            if prop == "label":
                self._accessible_label = val

    def create_pango_layout(self, text):
        return FakeLayout(text)

    @classmethod
    def set_css_name(cls, _name):
        pass


class FakeLabel(FakeWidget):
    def __init__(self, **kwargs):
        super().__init__(**kwargs)
        self._base_label = kwargs.get("label", "")
        self._base_min_w = 0

    def set_attributes(self, _attrs):
        pass

    def set_label(self, text):
        self._base_label = text

    def get_label(self):
        return self._base_label

    def do_measure(self, orientation, for_size):
        if orientation == "H":
            return self._base_min_w, self._base_min_w, -1, -1
        return 14, 14, -1, -1

    def do_size_allocate(self, width, height, baseline):
        self._width = width
        self._height = height


class FakeLayoutManager:
    pass


class FakeTooltip:
    def __init__(self):
        self.text = None

    def set_text(self, text):
        self.text = text


# Build fake GTK namespaces matching scripts/asb-native.py
FakeGtk = SimpleNamespace(
    Widget=FakeWidget,
    Label=FakeLabel,
    Box=FakeWidget,
    BinLayout=FakeLayoutManager,
    LayoutManager=FakeLayoutManager,
    Align=SimpleNamespace(CENTER=0, START=1),
    Orientation=SimpleNamespace(HORIZONTAL="H", VERTICAL="V"),
    SizeRequestMode=SimpleNamespace(HEIGHT_FOR_WIDTH="HFW", CONSTANT_SIZE="CS"),
    AccessibleRole=SimpleNamespace(IMG="img"),
    AccessibleProperty=SimpleNamespace(LABEL="label"),
    EventControllerMotion=FakeController,
    EventControllerKey=FakeController,
    EventControllerFocus=FakeController,
    StateFlags=SimpleNamespace(FOCUS_VISIBLE=1),
)
FakeGdk = SimpleNamespace(
    RGBA=type("FakeRGBA", (), {}),
    KEY_Left=1, KEY_KP_Left=2, KEY_Right=3, KEY_KP_Right=4,
    KEY_Home=5, KEY_KP_Home=6, KEY_End=7, KEY_KP_End=8,
)
FakePango = SimpleNamespace(
    SCALE=PANGO_SCALE,
    WrapMode=SimpleNamespace(WORD_CHAR=2, WORD=0),
    Alignment=SimpleNamespace(CENTER=1),
    EllipsizeMode=SimpleNamespace(END=3, MIDDLE=2),
    Weight=SimpleNamespace(NORMAL=400, SEMIBOLD=600, BOLD=700),
)
FakeGsk = SimpleNamespace(
    PathBuilder=FakePathBuilder,
    RoundedRect=FakeRoundedRect,
    Transform=FakeTransform,
    FillRule=SimpleNamespace(WINDING=0),
)
FakeGraphene = SimpleNamespace(Point=FakePoint, Size=FakeSize, Rect=FakeRect)
FakeAdw = SimpleNamespace(
    TimedAnimation=FakeAnimation,
    CallbackAnimationTarget=SimpleNamespace(new=lambda fn: fn),
    Easing=SimpleNamespace(EASE_OUT_CUBIC=1, LINEAR=0),
)
FakeGLib = SimpleNamespace(idle_add=lambda fn: 1)

# Load pure functions + target classes from baseline scripts/asb-native.py
TREE = ast.parse(SOURCE.read_text())
pure_nodes = TREE.body[: next(i for i, n in enumerate(TREE.body) if isinstance(n, ast.Try))]
wanted_funcs = {"usage_rect", "monotone_tangents", "smooth_curve"}
wanted_classes = {"UsageBar", "FactsLabel", "KeyLineLayout", "UsageRowLayout", "UsageRound", "UsageChart"}
extra_nodes = [
    copy.deepcopy(n)
    for n in TREE.body
    if (isinstance(n, ast.FunctionDef) and n.name in wanted_funcs)
    or (isinstance(n, ast.ClassDef) and n.name in wanted_classes)
]

asb = {
    "__file__": str(SOURCE),
    "Gtk": FakeGtk,
    "Gdk": FakeGdk,
    "Pango": FakePango,
    "Gsk": FakeGsk,
    "Graphene": FakeGraphene,
    "Adw": FakeAdw,
    "GLib": FakeGLib,
    "ACTIVITY_PATHS": True,
    "no_hyphens": lambda attrs=None: None,
    "alpha_color": lambda value, alpha=1: f"{value}@{alpha}",
    "activity_layout": lambda _widget, text, size, weight=400, mono=False: FakeLayout(text, size, weight, mono),
}
exec(compile(ast.Module(body=pure_nodes + extra_nodes, type_ignores=[]), str(SOURCE), "exec"), asb)
A = SimpleNamespace(**asb)

OUT = {"seed": SEED, "metrics": METRICS}


# --- 1. Bars ---
bar_cases = []
COLORS = ["#d97757", "#c9ccd1", "#4f8fe0", "#7cc48a", "#c678dd", "#e8e46a", "#e0705a"]
for i in range(COUNT):
    has_track = pick([True, False])
    least = pick([0, 0, 2, 4, 1.5, 10])
    # The first bar has another edge at x 81 when the 2 is a float.
    values = [7.2, 2, 5.2] if i == 0 else None
    n_seg = len(values) if values else pick([0, 1, 2, 3, 4, 5, 8])
    segments = []
    for j in range(n_seg):
        val = values[j] if values else pick([0, 0.0, -1.0, 0.001, RANDOM.randint(1, 40), round(RANDOM.uniform(0, 40), 1), 1e-6, 1e12, RANDOM.uniform(-5, 500)])
        color = COLORS[j % len(COLORS)]
        tip = f"tip {j}" if pick([True, False]) else None
        segments.append([val, color, tip])
    fraction = 1.0 if values else pick([-0.5, -0.0, 0.0, 0.0001, 0.5, 1.0, 1.5, RANDOM.uniform(-0.2, 1.3)])
    width = 164 if values else pick([0, 1, 4, 10, 50, 100, 120, 200, RANDOM.randrange(0, 400)])
    height = pick([6, 10])

    bar = A.UsageBar(height, track="#333333" if has_track else None, width=-1, least=least)
    bar._width = width
    bar._height = height
    bar.set_segments([(v, c, t) if t is not None else (v, c) for v, c, t in segments], fraction)

    filled = bar.filled(width)
    xs = [80.0, 81.0, 82.0, 83.0] if values else [0.0, -1.0, float(width), float(width) - 0.5, filled / 2.0, filled, RANDOM.uniform(-2, width + 2)]
    hits = [[fbits(x), bar.segment_at(x)] for x in xs]
    snap = FakeSnapshot()
    bar.do_snapshot(snap)
    bar_cases.append({
        "track": has_track,
        "least": fbits(least),
        "segments": [[number(v), c, t] for v, c, t in segments],
        "fraction": fbits(fraction),
        "width": width,
        "height": height,
        "hasTooltip": bar.get_has_tooltip(),
        "filled": fbits(filled),
        "hits": hits,
        "ops": snap.ops,
    })
OUT["bars"] = bar_cases


# --- 2. Facts (1,000 cases) ---
FACT_PARTS = [
    "Offline", "Local", "Connected", "seen Oct 25, 14:30", "if paid at API prices",
    "without 1 unpriced model", "without 3 unpriced models", "still reading",
    "2 of 3 machines", "superlongwordwithnospacesatall1234567890", "café 東京 🚀", "",
]
fact_cases = []
for i in range(COUNT):
    n = pick([0, 1, 2, 3, 4])
    raw = " · ".join(pick(FACT_PARTS) for _ in range(n)) if n > 0 else ""
    init_w = pick([0, -1, 50, 150, 300])
    min_w = pick([0, 10, 24])
    lbl = A.FactsLabel()
    lbl._width = init_w
    lbl._base_min_w = min_w
    lbl.set_label(raw)
    widths = [-1, 0, 20, 60, 120, 200, 400, RANDOM.randrange(1, 350)]
    texts = [[w, lbl.text_for(w)] for w in widths]
    m_h = list(lbl.do_measure("H", -1))
    m_vs = [[w, list(lbl.do_measure("V", w))] for w in [-1, 0, 50, 150, 300]]
    fact_cases.append({
        "raw": raw,
        "initWidth": init_w,
        "baseMin": min_w,
        "plain": lbl.get_label(),
        "baseLabel": FakeLabel.get_label(lbl),
        "texts": texts,
        "measureH": m_h,
        "measureV": m_vs,
    })
OUT["facts"] = fact_cases


# --- 3. Key lines (1,000 cases) ---
class FakeKeyChild:
    def __init__(self, idx, visible, min_w, nat_w, nat_h):
        self.idx = idx
        self._visible = visible
        self._min_w = min_w
        self._nat_w = nat_w
        self._nat_h = nat_h
        self._next = None
        self.alloc = None

    def get_visible(self):
        return self._visible

    def get_next_sibling(self):
        return self._next

    def measure(self, orientation, _for_size):
        if orientation == "H":
            return self._min_w, self._nat_w, -1, -1
        return self._nat_h, self._nat_h, -1, -1

    def allocate(self, width, height, _baseline, transform):
        self.alloc = [self.idx, int(transform.tx), int(transform.ty), width, height]


key_cases = []
for i in range(COUNT):
    col = pick([12, 15, 18, 24, 0, RANDOM.randrange(0, 30)])
    row = pick([4, 6, 8, 0])
    n = pick([0, 1, 2, 3, 5, 8, 12])
    specs = []
    children = []
    for j in range(n):
        vis = pick([True, True, True, False])
        mw = RANDOM.randrange(0, 60)
        nw = mw + RANDOM.randrange(0, 120)
        nh = RANDOM.randrange(10, 36)
        specs.append([vis, mw, nw, nh])
        children.append(FakeKeyChild(j, vis, mw, nw, nh))
    for j in range(len(children) - 1):
        children[j]._next = children[j + 1]
    box = SimpleNamespace(get_first_child=lambda c=children: c[0] if c else None)
    layout = A.KeyLineLayout(col, row)
    mh = list(layout.do_measure(box, "H", -1))
    test_widths = [-1, 0, 50, 150, 212, 320, RANDOM.randrange(1, 500)]
    mvs = [[w, list(layout.do_measure(box, "V", w))] for w in test_widths]
    alloc_w = pick([0, 50, 150, 212, 320, RANDOM.randrange(1, 500)])
    for c in children:
        c.alloc = None
    layout.do_allocate(box, alloc_w, 100, -1)
    allocs = [c.alloc for c in children if c.alloc is not None]
    key_cases.append({
        "col": col,
        "row": row,
        "children": specs,
        "measureH": mh,
        "measureV": mvs,
        "allocWidth": alloc_w,
        "allocs": allocs,
    })
OUT["keyLines"] = key_cases


# --- 4. Rows (1,000 cases) ---
class FakeRowChild:
    def __init__(self, h_min, h_nat, v_base, v_wrap_factor=0, zeros_w=0):
        self.h_min = h_min
        self.h_nat = h_nat
        self.v_base = v_base
        self.v_wrap_factor = v_wrap_factor
        self.zeros_w = zeros_w
        self.alloc = None

    def measure(self, orientation, for_size):
        if orientation == "H":
            return self.h_min, self.h_nat, -1, -1
        if for_size >= 0 and self.v_wrap_factor > 0 and for_size < self.h_nat:
            lines = max(1, int(math.ceil(self.h_nat / max(1, for_size))))
            h = self.v_base * lines
        else:
            h = self.v_base
        return h, h, -1, -1

    def create_pango_layout(self, _text):
        return SimpleNamespace(get_pixel_size=lambda: (self.zeros_w, 14))

    def allocate(self, width, height, _baseline, transform):
        self.alloc = [int(transform.tx), int(transform.ty), width, height]


row_cases = []
for i in range(COUNT):
    small = pick([True, False])
    scale = pick([1.0, 1.25, 1.5, 2.0])
    has_state = pick([True, False])
    slot_w = pick([16, 20, 24, 32, RANDOM.randrange(0, 40)])
    slot_h = pick([7, 14, 16, 20, 28])
    value_w = pick([0, 40, 60, 95, RANDOM.randrange(0, 140)])
    zeros_w = pick([42, 52, 63, 84])
    share_w = pick([0, 36, 42, 60, 90])
    name_min = pick([0, 12, 24])
    name_nat = name_min + RANDOM.randrange(10, 300)
    name_h = pick([16, 20, 24, 32])
    state_nat = RANDOM.randrange(20, 350) if has_state else 0
    state_h = pick([14, 18, 22]) if has_state else 0
    state_wrap = pick([0, 1]) if has_state else 0
    bar_h = 10
    val_h = pick([16, 20, 24])
    share_h = pick([14, 18, 22])

    row = SimpleNamespace(
        asb_slot=FakeRowChild(slot_w, slot_w, slot_h),
        asb_name=FakeRowChild(name_min, name_nat, name_h),
        asb_state=FakeRowChild(0, state_nat, state_h, state_wrap) if has_state else None,
        asb_bar=FakeRowChild(0, 0, bar_h),
        asb_value=FakeRowChild(value_w, value_w, val_h),
        asb_share=FakeRowChild(share_w, share_w, share_h, zeros_w=zeros_w),
        asb_value_width=value_w,
    )
    layout = A.UsageRowLayout(row, small, scale)
    test_w = pick([0, 150, 200, 250, 332, 340, 524, 1000, RANDOM.randrange(0, 1200)])
    parts = layout.widths(test_w)
    mh = list(layout.do_measure(None, "H", -1))
    mv_neg = list(layout.do_measure(None, "V", -1))
    mv_at = list(layout.do_measure(None, "V", test_w))
    alloc_h = max(mv_at[1], pick([34, 42, 60, mv_at[1] + 10]))
    layout.do_allocate(None, test_w, alloc_h, -1)
    row_cases.append({
        "small": small,
        "scale": fbits(scale),
        "hasState": has_state,
        "slotW": slot_w, "slotH": slot_h,
        "valueW": value_w, "valH": val_h,
        "zerosW": zeros_w, "shareW": share_w, "shareH": share_h,
        "nameMin": name_min, "nameNat": name_nat, "nameH": name_h,
        "stateNat": state_nat, "stateH": state_h, "stateWrap": state_wrap,
        "barH": bar_h,
        "testW": test_w,
        "allocH": alloc_h,
        "widths": {k: [fbits(v[0]), fbits(v[1])] for k, v in parts.items()},
        "measureH": mh,
        "measureVNeg": mv_neg,
        "measureVAt": mv_at,
        "allocs": {
            "slot": row.asb_slot.alloc,
            "name": row.asb_name.alloc,
            "state": row.asb_state.alloc if has_state else None,
            "bar": row.asb_bar.alloc,
            "value": row.asb_value.alloc,
            "share": row.asb_share.alloc,
        },
    })
OUT["rows"] = row_cases


# --- 5. Rings (500 cases with step lists) ---
KEYS = ["Left", "Right", "Home", "End", "KP_Left", "KP_Right", "KP_Home", "KP_End"]
KEY_MAP = {
    "Left": FakeGdk.KEY_Left, "Right": FakeGdk.KEY_Right, "Home": FakeGdk.KEY_Home, "End": FakeGdk.KEY_End,
    "KP_Left": FakeGdk.KEY_KP_Left, "KP_Right": FakeGdk.KEY_KP_Right, "KP_Home": FakeGdk.KEY_KP_Home, "KP_End": FakeGdk.KEY_KP_End,
}


def make_ring_arcs(dup=False):
    n_machines = pick([0, 1, 2, 3, 4])
    arcs = []
    if n_machines == 0:
        return arcs
    span = (360.0 - (1.5 * n_machines if n_machines > 1 else 0.0)) / n_machines
    start = -90.0
    for m in range(n_machines):
        mid = f"m{m}"
        val = pick([0.5, 12.34, 99999.99, 1e9, RANDOM.uniform(1, 5000)])
        tip = f"Machine {m}: ${val:.2f}, 50.0% of total" if pick([True, True, False]) else ""
        arcs.append({
            "id": mid, "label": f"Machine {m}", "value": val, "r0": 109.0, "r1": 131.0,
            "a0": start, "a1": start + span, "color": COLORS[m % len(COLORS)],
            "tip": tip, "share": "50.0% of total",
        })
        n_apps = pick([1, 2, 3])
        aspan = (span - 0.6 * (n_apps - 1)) / n_apps
        astart = start
        for a in range(n_apps):
            aval = val / n_apps
            arcs.append({
                "id": f"{mid}/app{a}", "label": f"App {a} on Machine {m}", "value": aval,
                "r0": 134.0, "r1": 146.0, "a0": astart, "a1": astart + aspan,
                "color": COLORS[(m + a + 1) % len(COLORS)],
                "tip": f"Machine {m} · App {a}: ${aval:.2f}, 33.3% of Machine {m}",
                "share": f"33.3% of Machine {m}",
            })
            astart += aspan + 0.6
        start += span + (1.5 if n_machines > 1 else 0.0)
    if dup and len(arcs) >= 2:
        # Deliberately include an equal-value copy to prove object identity vs value equality
        arcs.append(dict(arcs[0]))
    return arcs


def ring_snapshot(ring):
    center = list(ring.center())
    layouts = []
    for item, x, y, color in ring.center_layouts():
        layouts.append([item._text, fbits(item._size_px), item._width, fbits(x), fbits(y), color])
    hover_idx = None
    if ring.hover is not None:
        for idx, arc in enumerate(ring.arcs):
            if arc is ring.hover:
                hover_idx = idx
                break
    return {
        "size": fbits(ring.size),
        "origin": fbits(ring.origin),
        "limit": fbits(ring.limit),
        "fill": ring.fill,
        "hover": hover_idx,
        "raised": fbits(ring.raised),
        "label": ring._accessible_label,
        "focusRadius": fbits(ring.focus_radius()),
        "measureH": list(ring.do_measure("H", -1)),
        "measureV": list(ring.do_measure("V", 280)),
        "center": center,
        "layouts": layouts,
        "plays": ring.animation.plays,
        "resets": ring.animation.resets,
    }


ring_cases = []
for i in range(RING_COUNT):
    ring = A.UsageRound()
    steps = []
    # Initial setup
    scale = pick([1.0, 1.25, 1.5, 2.0])
    ring.text_scale = scale
    fill = pick([True, False])
    limit = 320.0 * scale
    if fill:
        ring.set_fill(limit)
    else:
        ring.set_size(320.0)
    alloc_w = pick([160, 292, 320, 400, 600])
    alloc_h = pick([200, 320, 480, 640])
    ring.do_size_allocate(alloc_w, alloc_h, -1)

    arcs = make_ring_arcs(dup=(i % 25 == 0))
    total_text = pick(["$0.00", "$1,234.56", "$987,654,321.00", "99.4M", "3.33B"])
    sub_text = pick(["if paid at API prices", "processed tokens"])
    note_text = pick(["", "still\u00a0reading", "still\u00a0reading · 2\u00a0of\u00a03\u00a0machines", "still\u00a0reading · 2\u00a0of\u00a03\u00a0machines · without\u00a05\u00a0unpriced\u00a0models"])
    fmt = A.format_cost
    ring.set_arcs(arcs, total_text, sub_text, fmt, note_text)

    init = {
        "scale": fbits(scale),
        "fill": fill,
        "limit": fbits(limit),
        "allocW": alloc_w,
        "allocH": alloc_h,
        "arcs": [[a["id"], a["label"], fbits(a["value"]), fmt(a["value"]), fbits(a["r0"]), fbits(a["r1"]), fbits(a["a0"]), fbits(a["a1"]), a["color"], a["tip"], a["share"]] for a in arcs],
        "totalText": total_text,
        "subText": sub_text,
        "noteText": note_text,
        "state": ring_snapshot(ring),
    }

    for _ in range(pick([4, 5, 6])):
        action = pick(["motion", "leave", "key", "focus", "focus_leave", "advance", "resize", "mode", "arcs", "tooltip"])
        if action == "motion":
            x, y = RANDOM.uniform(-10, alloc_w + 10), RANDOM.uniform(-10, alloc_h + 10)
            ring.pointer_motion(None, x, y)
            steps.append(["motion", fbits(x), fbits(y), ring_snapshot(ring)])
        elif action == "leave":
            ring.pointer_leave()
            steps.append(["leave", ring_snapshot(ring)])
        elif action == "key":
            k = pick(KEYS)
            handled = ring.key_pressed(None, KEY_MAP[k], 0, 0)
            steps.append(["key", k, handled, ring_snapshot(ring)])
        elif action == "focus":
            f = pick([True, False])
            ring._has_focus = f
            steps.append(["focus", f, ring_snapshot(ring)])
        elif action == "focus_leave":
            ring._has_focus = False
            if ring.pointer is None:
                ring.set_hover(None)
            steps.append(["focus_leave", ring_snapshot(ring)])
        elif action == "advance":
            v = pick([0.0, 0.25, 0.5, 1.0, RANDOM.random()])
            ring.advance(v)
            steps.append(["advance", fbits(v), ring_snapshot(ring)])
        elif action == "resize":
            alloc_w = pick([0, 120, 292, 320, 480, 800])
            alloc_h = pick([0, 160, 320, 640])
            ring.do_size_allocate(alloc_w, alloc_h, -1)
            steps.append(["resize", alloc_w, alloc_h, ring_snapshot(ring)])
        elif action == "mode":
            fill = pick([True, False])
            scale = pick([1.0, 1.25, 1.5, 2.0])
            ring.text_scale = scale
            limit = 320.0 * scale
            if fill:
                ring.set_fill(limit)
            else:
                ring.set_size(320.0)
            ring.do_size_allocate(alloc_w, alloc_h, -1)
            steps.append(["mode", fill, fbits(scale), fbits(limit), alloc_w, alloc_h, ring_snapshot(ring)])
        elif action == "arcs":
            new_arcs = make_ring_arcs(dup=(RANDOM.randrange(10) == 0))
            new_note = pick(["", "still\u00a0reading", "2\u00a0of\u00a03\u00a0machines"])
            ring.set_arcs(new_arcs, total_text, sub_text, fmt, new_note)
            steps.append([
                "arcs",
                [[a["id"], a["label"], fbits(a["value"]), fmt(a["value"]), fbits(a["r0"]), fbits(a["r1"]), fbits(a["a0"]), fbits(a["a1"]), a["color"], a["tip"], a["share"]] for a in new_arcs],
                new_note,
                ring_snapshot(ring),
            ])
        elif action == "tooltip":
            kb = pick([True, False])
            x, y = RANDOM.uniform(0, max(1, alloc_w)), RANDOM.uniform(0, max(1, alloc_h))
            tt = FakeTooltip()
            ok = ring.query_tooltip(None, x, y, kb, tt)
            steps.append(["tooltip", fbits(x), fbits(y), kb, ok, tt.text])

    ring_cases.append({"init": init, "steps": steps})
OUT["rings"] = ring_cases


# --- 6. Charts (1,000 cases with step lists) ---
SERIES_POOL = [
    ("codex", "Codex", "#c9ccd1"),
    ("claude", "Claude Code", "#d97757"),
    ("opencode", "OpenCode", "#7d848c"),
    ("antigravity", "Antigravity", "#4f8fe0"),
    ("grok", "Grok", "#e8e46a"),
    ("pi", "Pi", "#c678dd"),
    ("mcode", "MiniMax Code", "#e0705a"),
    ("other", "Other", "#5d6268"),
    ("extra", "SuperLongMachineName", "#7cc48a"),
]
BASE_MS = int(datetime(2026, 7, 13, 0, 0).timestamp() * 1000)


def make_chart_data(same_starts=None):
    if same_starts is not None:
        buckets = dict(same_starts)
        n_buckets = len(buckets["startsMs"])
    else:
        unit = pick(["hour", "day", "week", "month"])
        n_buckets = pick([1, 2, 3, 7, 8, 12, 13, 24, 30, 31, 32, 52, 60] if RANDOM.random() < 0.5 else [RANDOM.randint(1, 60)])
        if unit == "hour":
            starts = [BASE_MS + i * 3_600_000 for i in range(n_buckets)]
            step_ms = 3_600_000
        elif unit == "day":
            starts = [BASE_MS + i * 86_400_000 for i in range(n_buckets)]
            step_ms = 86_400_000
        elif unit == "week":
            starts = [BASE_MS + i * 7 * 86_400_000 for i in range(n_buckets)]
            step_ms = 7 * 86_400_000
        else:
            starts = [int(datetime(2024 + (6 + i) // 12, (6 + i) % 12 + 1, 1).timestamp() * 1000) for i in range(n_buckets)]
            step_ms = 30 * 86_400_000
        first_ms = None
        if unit in ("week", "month") and pick([True, False]):
            first_ms = starts[0] + pick([0, 3 * 86_400_000 + 3_600_000])
        now_choice = pick(["none", "in", "before", "after"])
        if now_choice == "none":
            now_ms = None
        elif now_choice == "in":
            now_ms = starts[-1] + RANDOM.randrange(0, step_ms)
        elif now_choice == "before":
            now_ms = starts[-1] - 3_600_000
        else:
            now_ms = starts[-1] + step_ms * 2
        buckets = {"unit": unit, "startsMs": starts}
        if first_ms is not None:
            buckets["firstMs"] = first_ms
        if now_ms is not None:
            buckets["nowMs"] = now_ms

    n_series = pick([0, 1, 2, 3, 5, 9] if RANDOM.random() < 0.6 else [RANDOM.randint(0, 9)])
    series = [list(s) for s in SERIES_POOL[:n_series]]
    metric = pick(["cost", "tokens"])
    mode = pick(["normal", "zeros", "equal", "huge"])
    bars = []
    for b in range(n_buckets):
        bar = {}
        eq_val = pick([0.0, 10.0, 42.5, 1e6])
        for s_id, _lbl, _col in series:
            if mode == "zeros":
                v = 0.0
            elif mode == "equal":
                v = eq_val
            elif mode == "huge":
                v = pick([0.0, 1e9, 5e11, RANDOM.uniform(0, 1e12)])
            else:
                v = pick([0, 0.0, RANDOM.randint(1, 60), round(RANDOM.uniform(0, 60), 3), RANDOM.uniform(0, 500)])
            if v != 0 or pick([True, False]):
                bar[s_id] = v
        bars.append(bar)
    return series, bars, buckets, metric


def pack_path(text):
    if text is None or len(text) <= 200:
        return text
    return "sha256:" + hashlib.sha256(text.encode("utf-8")).hexdigest()


def chart_snapshot(chart, include_paths=True):
    chart.series_paths()
    centers = [fbits(c) for c in chart.centers()]
    keys, ends, tops = chart.end_label_tops(False)
    fkeys, fends, ftops = chart.end_label_tops(True)
    end_labels = [[k, t, fbits(l), fbits(tp), w, fbits(h)] for k, t, l, tp, w, h in chart.end_labels()]
    key_entries = [[k, n, v, fbits(l), fbits(tp), fbits(w)] for k, n, v, l, tp, w in chart.key_entries()]
    hp = chart.header_place()
    header_place = [hp[0], fbits(hp[1]), fbits(hp[2])] if hp else None
    tip = None
    if chart.tip is not None:
        t = chart.tip
        tip = [t["index"], t["title"], [list(r) for r in t["rows"]], fbits(t["total"]), t["total_text"], [fbits(b) for b in t["bounds"]], list(t["colors"])]
    full_labels = []
    if chart.bars:
        sample_indices = sorted({0, len(chart.bars) // 2, len(chart.bars) - 1})
        full_labels = [[idx, chart.full_label(idx)] for idx in sample_indices]
    drawn = [[10.0, 5.0, 50.0, 20.0], [chart.LEFT, chart.BOTTOM + 6.0, chart.LEFT + 30.0, chart.BOTTOM + 20.0]]
    chart.drawn = drawn
    rbox = [fbits(v) for v in chart.ring_box()]
    snap = {
        "narrow": chart.narrow,
        "left": fbits(chart.left if hasattr(chart, "left") else chart.LEFT),
        "right": fbits(chart.RIGHT),
        "top": fbits(chart.TOP),
        "bottom": fbits(chart.BOTTOM),
        "height": fbits(chart.HEIGHT),
        "heightFor": fbits(chart.height_for(chart.get_width())),
        "measureV": list(chart.do_measure("V", chart.get_width())),
        "step": fbits(chart.step),
        "axis": list(chart.axis),
        "order": list(chart.order),
        "progress": fbits(chart.progress),
        "hover": chart.hover,
        "label": chart._accessible_label,
        "labelStep": chart.label_step(),
        "dotted": chart.dotted_ends(),
        "centers": centers,
        "endTops": [keys, [fbits(v) for v in ends], [fbits(v) for v in tops]],
        "finalEndTops": [fkeys, [fbits(v) for v in fends], [fbits(v) for v in ftops]],
        "endLabels": end_labels,
        "keyEntries": key_entries,
        "headerPlace": header_place,
        "tip": tip,
        "fullLabels": full_labels,
        "ringBox": rbox,
        "pathBuilds": chart.path_builds,
    }
    if include_paths:
        snap["paths"] = [[k, c, pack_path(line), pack_path(area)] for k, c, line, area in chart.paths]
        snap["current"] = [[k, c, pack_path(dash), pack_path(ring), pack_path(casing)] for k, c, dash, ring, casing in chart.current]
        snap["firstRings"] = [[k, c, pack_path(ring)] for k, c, ring in chart.first_rings]
        snap["dots"] = pack_path(chart.dots)
    return snap


# A cost of whole dollars is an int. As a float, the first chart shows another total, and the second one has another order of its lines.
WHOLE = [
    [{"codex": 2.0, "claude": 1.0, "opencode": 0.5}, {"codex": 15.855, "claude": 38, "opencode": 17.87}],
    [{"codex": 2.1, "claude": 3.3}, {"codex": 3, "claude": 3}, {"codex": 3.3, "claude": 2.1}],
]
chart_cases = []
for i in range(COUNT):
    chart = A.UsageChart()
    width = pick([160, 260, 416, 519, 520, 650, 900, 1300, RANDOM.randint(160, 1300)])
    height = pick([180, 220, 300, 420])
    scale = pick([1.0, 1.25, 1.5, 2.0])
    scale_factor = pick([1, 2])
    chart._width = width
    chart._height = height
    chart._scale_factor = scale_factor
    chart.set_text_scale(scale)
    chart.do_size_allocate(width, height, -1)

    series, bars, buckets, metric = make_chart_data()
    if i < len(WHOLE):
        bars, metric = WHOLE[i], "cost"
        series = [list(item) for item in SERIES_POOL if item[0] in bars[0]]
        buckets = {"unit": "hour", "startsMs": [BASE_MS + index * 3_600_000 for index in range(len(bars))]}
    fmt = A.format_cost if metric == "cost" else A.format_tokens
    chart.set_data([tuple(s) for s in series], bars, buckets, fmt, metric, False)

    # Keep full path comparison on first step and on every path-changing step; every step checks all numbers, texts, and path_builds.
    init = {
        "width": width,
        "height": height,
        "scale": fbits(scale),
        "scaleFactor": scale_factor,
        "series": series,
        "bars": [{k: number(v) for k, v in bar.items()} for bar in bars],
        "buckets": {
            "unit": buckets["unit"],
            "startsMs": [fbits(v) for v in buckets["startsMs"]],
            "firstMs": fbits(buckets["firstMs"]) if "firstMs" in buckets else None,
            "nowMs": fbits(buckets["nowMs"]) if "nowMs" in buckets else None,
        },
        "metric": metric,
        "state": chart_snapshot(chart, include_paths=True),
    }

    steps = []
    n_steps = 4 if len(bars) <= 20 else 3
    for _ in range(n_steps):
        action = pick(["data_anim", "data_noanim", "data_new_buckets", "advance", "pointer", "leave", "key", "focus", "focus_leave", "width", "scale", "now"])
        if action in ("data_anim", "data_noanim", "data_new_buckets"):
            same = buckets if action != "data_new_buckets" else None
            series, bars, buckets, metric = make_chart_data(same_starts=same)
            fmt = A.format_cost if metric == "cost" else A.format_tokens
            anim = action == "data_anim"
            chart.set_data([tuple(s) for s in series], bars, buckets, fmt, metric, anim)
            steps.append([
                "data", anim, metric, series,
                [{k: number(v) for k, v in bar.items()} for bar in bars],
                {
                    "unit": buckets["unit"],
                    "startsMs": [fbits(v) for v in buckets["startsMs"]],
                    "firstMs": fbits(buckets["firstMs"]) if "firstMs" in buckets else None,
                    "nowMs": fbits(buckets["nowMs"]) if "nowMs" in buckets else None,
                },
                chart_snapshot(chart, include_paths=True),
            ])
        elif action == "advance":
            v = pick([0.0, 0.25, 0.5, 0.75, 1.0, RANDOM.random()])
            chart.advance(v)
            steps.append(["advance", fbits(v), chart_snapshot(chart, include_paths=True)])
        elif action == "pointer":
            x = RANDOM.uniform(-5, width + 5)
            y = RANDOM.uniform(0, max(1, chart.BOTTOM + 20))
            chart.pointer_motion(None, x, y)
            steps.append(["pointer", fbits(x), fbits(y), chart_snapshot(chart, include_paths=False)])
        elif action == "leave":
            chart.pointer_leave()
            steps.append(["leave", chart_snapshot(chart, include_paths=False)])
        elif action == "key":
            k = pick(KEYS)
            handled = chart.key_pressed(None, KEY_MAP[k], 0, 0)
            steps.append(["key", k, handled, chart_snapshot(chart, include_paths=False)])
        elif action == "focus":
            f = pick([True, False])
            chart._has_focus = f
            steps.append(["focus", f, chart_snapshot(chart, include_paths=False)])
        elif action == "focus_leave":
            chart._has_focus = False
            if chart.pointer is None:
                chart.set_hover(None)
            steps.append(["focus_leave", chart_snapshot(chart, include_paths=False)])
        elif action == "width":
            width = pick([160, 400, 519, 520, 800, 1300, RANDOM.randint(160, 1300)])
            chart._width = width
            chart.do_size_allocate(width, height, -1)
            steps.append(["width", width, chart_snapshot(chart, include_paths=True)])
        elif action == "scale":
            scale = pick([1.0, 1.25, 1.5, 2.0])
            chart.set_text_scale(scale)
            chart.do_size_allocate(width, height, -1)
            steps.append(["scale", fbits(scale), chart_snapshot(chart, include_paths=True)])
        elif action == "now":
            last_start = buckets["startsMs"][-1] if buckets["startsMs"] else BASE_MS
            new_now = pick([None, last_start + 60_000, last_start + 3_700_000, last_start + 90_000_000])
            chart.set_now(new_now)
            steps.append(["now", fbits(new_now) if new_now is not None else None, chart_snapshot(chart, include_paths=False)])

    chart_cases.append({"init": init, "steps": steps})
OUT["charts"] = chart_cases

json.dump(OUT, sys.stdout, separators=(",", ":"), ensure_ascii=False)
sys.stdout.write("\n")
