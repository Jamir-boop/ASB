#!/usr/bin/env python3
"""Makes board-activity.json: the results of the baseline for the logic of the Messages and Usage windows (always the same input).

Use: TZ=America/New_York ASB_BASELINE=<worktree of 1.26.0> python3 make-board-activity.py [<cases for each function>] > board-activity.json
A larger count or another SEED gives a longer check: `ASB_BOARD_ACTIVITY=<file> cargo test -p asb-board --test baseline activity::oracle`.
stderr has the count of the labels of each step, so a change of the cases shows a step that they do not reach. Made with Python 3.13."""
import ast
import collections
import copy
from datetime import datetime
from decimal import Decimal
import json
import math
import os
from pathlib import Path
import random
import re
import sys
from types import SimpleNamespace

if os.environ.get("TZ") != "America/New_York":
    sys.exit("Run with TZ=America/New_York.")
COUNT = int(sys.argv[1]) if len(sys.argv) > 1 else 30
RANDOM = random.Random(int(os.environ.get("SEED", "12")))
pick = RANDOM.choice
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
sys.argv = ["asb"]
TREE = ast.parse(SOURCE.read_text())
# The code before the GTK import, the functions that follow it, and the placing methods of the round table on a fake table.
nodes = TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))]
nodes += [node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name in ("monotone_tangents", "smooth_curve")]
table = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "RoundTable"))
METHODS = {"pin_info", "thread_counts", "layout_table", "machine_labels", "label_overflow", "chosen_seats", "place_labels", "pin_ring", "open_lit",
           "label_place_with", "label_plate"}
table.bases, table.body = [], [node for node in table.body if isinstance(node, ast.FunctionDef) and node.name in METHODS]
asb = {"__file__": str(SOURCE), "Gtk": SimpleNamespace(AccessibleProperty=SimpleNamespace(DESCRIPTION=0)), "ACTIVITY_PATHS": True,
       "GLib": SimpleNamespace(idle_add=lambda *_: None), "Pango": SimpleNamespace(Alignment=SimpleNamespace(CENTER=0), Weight=SimpleNamespace(SEMIBOLD=600, NORMAL=400))}
exec(compile(ast.Module(body=nodes + [table], type_ignores=[]), str(SOURCE), "exec"), asb)
A = SimpleNamespace(**asb)
NOW = int(datetime(2026, 11, 1, 12, 30).timestamp() * 1000)  # The day of the change from daylight saving time
HOUR = 3_600_000
OUT = {}


def many(make):
    return [make() for _ in range(COUNT)]


def failure(call):
    """The result, or the text of the error as Rust gives it."""
    try:
        return call()
    except KeyError as error:
        return {"error": f"KeyError: {error}"}
    except ValueError as error:
        return {"error": f"ValueError: {error}"}
    except (TypeError, AttributeError, OverflowError):
        return {"error": None}


# Curves and numbers.
def number(most=500):
    return pick([lambda: RANDOM.uniform(-most, most), lambda: float(RANDOM.randrange(-most, most)), lambda: RANDOM.uniform(-1, 1) * 10.0 ** RANDOM.randrange(-12, 9), lambda: 0.0])()


def point():
    return number(), number()


hypots = [[number() for _ in range(pick([1, 2, 2, 2, 3]))] for _ in range(COUNT * 8)] + [[3e200, 4e200], [5e-324, 1e-310], [math.inf, 1.0], [1e-320, 3.0], [1.7e308, 1.0]]
OUT["hypot"] = [[parts, math.hypot(*parts)] for parts in hypots if math.isfinite(math.hypot(*parts))]
OUT["sum"] = [[parts, sum(parts)] for parts in many(lambda: [number() for _ in range(RANDOM.randrange(9))]) + [[1e16, 1.0, -1e16], [.1] * 10]]
curves = []
for start, control, end in [((0.0, 0.0), (50.0, 100.0), (100.0, 0.0)), ((1.0, 1.0),) * 3] + many(lambda: (point(), point(), point())):
    made = A.curve_table(start, control, end)
    fractions = [-1.0, 0.0, .5, 1.0, 2.0, RANDOM.random()]
    spots = [(50.0, 60.0), start, point()]
    curves.append([[start, control, end], made[1][-1], [[f, A.curve_point(made, f)] for f in fractions], [[spot, A.curve_distance(made, *spot)] for spot in spots]])
OUT["curves"] = curves
OUT["easing"] = [[x, A.ease_flight(x), A.ease_bars(x)] for x in [-1.0, 0.0, .5, 1.0, 2.0] + many(RANDOM.random)]
lines = [[], [(1.0, 2.0)], [(0.0, 5.0), (0.0, 9.0), (10.0, 9.0)]] + many(lambda: [(12.5 * index, pick([0.0, 40.0, RANDOM.uniform(0, 200)])) for index in range(RANDOM.randrange(2, 12))])
OUT["smooth"] = [[points, A.monotone_tangents(points), A.smooth_curve(points)] for points in lines]
box = lambda: (lambda x, y, w, h: (x, y, x + w, y + h))(number(), number(), RANDOM.uniform(0, 400), RANDOM.uniform(0, 400))  # noqa: E731
OUT["inside"] = [[a, b, area, A.segment_inside(a, b, area)] for a, b, area in
                 [((0.0, 0.0), (10.0, 0.0), (2.0, -1.0, 5.0, 1.0)), ((3.0, 9.0), (3.0, -9.0), (3.0, 0.0, 4.0, 1.0)), ((0.0, 0.0), (0.0, 0.0), (-1.0, -1.0, 1.0, 1.0))]
                 + [(point(), point(), box()) for _ in range(COUNT * 3)]]
OUT["labelOffset"] = [[angle, half, scale, A.seat_label_offset(angle, half, scale)] for angle in (0.0, 45.0, 90.0, -90.0, 89.5, 180.0, 213.7) for half in (0.0, 40.0, 81.5) for scale in (1.0, 1.25, 2.0)]
OUT["labelText"] = [[title, A.seat_label_text(title)] for title in ("", "a" * 23, "a" * 24, "a" * 25, "\U0001f980" * 24, "\U0001f980" * 25, "e\u0301" * 13)]
OUT["chordWidth"] = [[count, largest, A.status_chord_width(count, largest)] for count, largest in ((1, 1), (7, 7), (8, 8), (1, 14), (14, 14), (3, 139), (139, 139))]

# Colors.
color = lambda: "#" + "".join(f"{RANDOM.randrange(256):02x}" for _ in range(3))  # noqa: E731
LOOKS = [("#000000", "#ffffff", "#ffb900"), ("#242424", "#ffffff", "#3584e4"), ("#fafafa", "#1e1e1e", "#3584e4"), ("#1b2130", "#dbe2f0", "#f5a090"), ("#111111", "#eeeeee", "#5d6268")]


def palette():
    win, text, accent = pick(LOOKS + [(color(), color(), color())])
    return {"win": win, "text": text, "dim": pick(["#999999", color()]), "accent": accent, "warn": pick(["#e0b45a", color()]), "bad": pick(["#f5a090", color()])}


shades = ["#000000", "#ffffff", "#ffb900", "#808080"] + many(color)
OUT["oklab"] = [[shade, A.oklab(shade)] for shade in shades]
OUT["oklch"] = [[l, c, h, A.oklch_color(l, c, h)] for l, c, h in [(0.0, 0.0, 0.0), (1.0, .3, 90.0), (.5, 0.0, 10.0), (.7, .4, 359.9)] + many(lambda: (RANDOM.random(), RANDOM.random() * .4, RANDOM.random() * 360))]
OUT["marks"] = [[win, text, hue, fills, A.chord_gray(win, text, fills), A.dim_mark(win, hue, fills), A.offline_band_color(win, hue), A.offline_ring_color(win, text, hue)]
                for win, text, hue, fills in [("#000000", "#ffffff", "#ffb900", ["#111111"]), ("#000000", "#ffffff", "#00898a", [])] + many(lambda: (*pick(LOOKS)[:2], color(), [color() for _ in range(RANDOM.randrange(3))]))]
status_colors = []
for looks in [{"win": "#000000", "text": "#ffffff", "dim": "#999999", "accent": "#ffb900", "warn": "#e0b45a", "bad": "#f5a090"}] + many(palette):
    surface, hue = pick(["#333333", color()]), pick([*A.MACHINE_HUES, color()])
    status_colors.append([looks, surface, hue, [A.message_status_colors(looks)[status] for status in A.ACTIVITY_STATUSES],
                          [A.message_status_text_color(looks, status) for status in A.ACTIVITY_STATUSES],
                          [A.status_text_on(looks, status, surface) for status in A.ACTIVITY_STATUSES], A.message_block_surface(looks, hue)])
OUT["statusColors"] = status_colors
OUT["ramp"] = [[accent, window, list(A.usage_token_ramp(accent, window).values())] for accent, window in [("#ffb900", "#000000"), ("#000000", "#ffffff"), ("#ffffff", "#ffffff")] + many(lambda: (color(), pick(LOOKS)[0]))]

# Messages.
TITLES = ["docs", "ui-polish", "release-plan", "parser-review", "a very long session title that needs a cut", "migrations_of 2026.v2", "ci", "Fix the login page redirect", "\U0001f980 crab",
          "", "caf\u00e9 \u6771\u4eac", "\ud83d lone", "x" * 25, "notes for the week"]
APPS = ["codex", "claude", "opencode", "pi", ""]
REASONS = ["", "Machine offline", "Refused", "Too large", "Rate limited", "odd", None]


def messages_reply(seat_count, machine_count, message_count, unit="day"):
    machines = [{"machineId": f"m{index}", "name": pick(["Desk", "Laptop", "Studio \u00e9", ""]), "state": pick(["local", "online", "offline"])} for index in range(machine_count)]
    seats = []
    for index in range(seat_count):
        seat = {"id": f"s{index:02}", "title": pick(TITLES), "app": pick(APPS), "machineId": f"m{RANDOM.randrange(max(1, machine_count))}", "order": RANDOM.randrange(6)}
        for key in ("title", "app", "machineId", "order"):
            if RANDOM.random() < .03:
                del seat[key]
        seats.append(seat)
    for index in range(machine_count):
        if seat_count > 2 and RANDOM.random() < .4:
            seats.append({"id": f"unknown:m{index}", "title": "Other sessions", "app": "", "machineId": f"m{index}", "order": 99})
    RANDOM.shuffle(seats)
    ends = [seat["id"] for seat in seats] or ["gone"]
    hub = RANDOM.sample(ends, min(len(ends), 3))
    messages = []
    for index in range(message_count):
        source, target = pick(hub if RANDOM.random() < .5 else ends), pick(ends)
        if RANDOM.random() < .02:
            target = pick(["gone", "unknown:m9", source])
        at = NOW - RANDOM.randrange(6 * 24 * HOUR) // pick([1, 1, HOUR])
        messages.append({"id": f"r{index}", "from": source, "to": target, "atMs": at, "status": pick([*A.ACTIVITY_STATUSES, "accepted", "accepted", "not-sent", "odd", None]), "reason": pick(REASONS),
                         "fromLabel": pick(["", "alpha", "beta", None]), "toLabel": pick(["", "gamma", "delta"])})
        if RANDOM.random() < .05:
            del messages[-1]["status"]
    count, size = (24, HOUR) if unit == "hour" else (7, 24 * HOUR)
    first = int(datetime(2026, 10, 31, 13).timestamp() * 1000) if unit == "hour" else int(datetime(2026, 10, 26).timestamp() * 1000)
    starts = [first + index * size + (HOUR if unit == "day" and index == 7 else 0) for index in range(count)]
    return {"period": "7d", "nowMs": NOW, "machines": machines, "seats": seats, "messages": messages, "buckets": {"unit": unit, "startsMs": starts}, "truncated": False}


def pair_out(pair):
    return [pair["a"], pair["b"], pair["n"], pair["ab"], pair["ba"], pair["bad"], pair["badAB"], pair["badBA"], [pair["by"].get(status, 0) for status in A.ACTIVITY_STATUSES], pair["last"]]


def view_out(view):
    return {"busiest": [pair_out(pair) for pair in view["busiest"]], "total": view["total"], "by": list(view["by_status"].values()),
            "seats": {key: [seat.get("title", ""), seat.get("labels", []), A.message_app(seat), A.unlisted_tip(seat.get("labels", []))] for key, seat in view["seats"].items()}, "circle": view["circle"],
            "counts": {key: [item["sent"], item["received"]] for key, item in view["counts"].items()}, "pairs": [pair_out(pair) for pair in view["pairs"].values()], "apps": view["apps"],
            "matrix": view["matrix"], "appPairs": view["app_pairs"], "machineRows": [[list(row["ids"]), row["label"], row["count"]] for row in view["machine_rows"]], "activity": view["activity"],
            "seated": view["seated"], "active": view["active"], "recent": [record["id"] for record in view["recent"]]}


def thread_cases(reply, view):
    records, seats, machines = reply["messages"], view["seats"], view["machines"]
    ends = [*view["seats"], "gone"]
    keys = [("all", None), ("status", "not-sent"), ("status", "accepted"), ("status", "unknown"), ("session", pick(ends)), ("session", pick(ends)), ("pair", (pick(ends), pick(ends))),
            ("time", (reply["buckets"]["startsMs"][-1], NOW + 1)), ("time", (NOW - HOUR, NOW)), ("time", tuple(reply["buckets"]["startsMs"][1:3]))]
    if view["pairs"]:
        keys.append(("pair", pick(list(view["pairs"]))))
    cases = []
    for kind, key in keys:
        header = A.message_thread(records, seats, kind, key, NOW)
        thread = {"kind": kind, "key": key}
        blocks = [[index, *A.message_block(thread, records[index], seats), A.message_status_word(thread, records[index], seats, machines)] for index in RANDOM.sample(range(len(records)), min(4, len(records)))]
        cases.append([kind, key, header["route"], header["counts"], header["total"], blocks])
    return cases


messages = []
for index in range(COUNT):
    unit = pick(["hour", "day"])
    reply = messages_reply(pick([0, 1, 2, 5, 12, 13, 20]), pick([0, 1, 2, 3, 7]), pick([0, 1, 5, 40, 90]), unit)
    selected, limit = [f"s{RANDOM.randrange(20):02}" for _ in range(pick([0, 1, 3, 15]))], pick([12, 12, 3, 0])
    if index == 0:
        reply = {"nowMs": None, "machines": None}
    view = A.messages_view(reply, selected, limit)
    case = {"reply": reply, "selected": selected, "limit": limit, "view": view_out(view)}
    if index:
        now = pick([NOW, reply["buckets"]["startsMs"][-1], A.message_bucket_end(reply), A.message_bucket_end(reply) - 1])
        reply["nowMs"] = now
        buckets = A.message_buckets(reply)
        case["threads"] = thread_cases(reply, view)
        case["buckets"] = [[*bucket, A.message_bucket_tip(*bucket, unit, partial), A.message_bucket_readout(*bucket, unit, partial), A.message_bucket_name(bucket[0], unit, NOW)]
                           for number, bucket in enumerate(buckets) for partial in [number == len(buckets) - 1]]
        case["end"], case["partial"] = A.message_bucket_end(reply), A.message_bucket_partial(reply)
        case["statuses"] = [[A.message_status_label(record, view["seats"], view["machines"]), A.message_reason_tip(record)] for record in reply["messages"][:8]]
        later = dict(reply, messages=reply["messages"][3:] + [dict(message, id=f"new{number}", atMs=now - age) for number, (message, age) in enumerate(zip(reply["messages"], (0, 119_999, 120_000, 120_001)))])
        case["laterMessages"], case["arrivals"] = later["messages"][-4:], [record["id"] for record in A.message_arrivals(reply, later)]
    messages.append(case)
OUT["messages"] = messages
good = {"machines": [{"machineId": "m"}], "seats": [{"id": "s"}], "messages": [{"id": "r", "from": "s", "to": "s", "atMs": 5}]}
broken = [(area, key) for area, item in (("machines", "machineId"), ("seats", "id"), ("messages", "from"), ("messages", "to"), ("messages", "atMs")) for key in (item,)]
OUT["brokenMessages"] = []
for area, key in broken:
    reply = copy.deepcopy(good)
    del reply[area][0][key]
    OUT["brokenMessages"].append([reply, failure(lambda: A.messages_view(reply))["error"]])
for reply in ({**good, "machines": 5}, {**good, "seats": ["s"]}, {**good, "messages": [{**good["messages"][0], "atMs": "5"}]}):
    OUT["brokenMessages"].append([reply, failure(lambda: A.messages_view(reply))["error"]])
OUT["bucketEnds"] = [[unit, start, A.message_bucket_end({"buckets": {"unit": unit, "startsMs": [start]}})] for unit in ("hour", "day") for start in
                     [int(datetime(2026, *day).timestamp() * 1000) for day in ((3, 8), (11, 1), (12, 31), (2, 28), (10, 25, 14))]]
OUT["timeNames"] = [[start, end, now, weekday, A.message_time_name((start, end), now, True, weekday)] for start, end in ((NOW, NOW + HOUR), (NOW, NOW + 24 * HOUR), (NOW, NOW + HOUR + 1))
                    for now in (None, NOW - 1, NOW, NOW + HOUR) for weekday in (True, False)]
key_base = messages_reply(3, 2, 4)
key_changes = [{}, {"nowMs": NOW + 1000}, {"nowMs": NOW + 24 * HOUR}, {"nowMs": NOW + 12 * HOUR}, {"period": "24h"}, {"truncated": True}, {"buckets": None}, {"messages": []}, {"seats": []},
               {"machines": [{**machine, "lastReportAtMs": 5} for machine in key_base["machines"]]}, {"machines": [{**machine, "name": "new"} for machine in key_base["machines"]]}]
OUT["replyKeys"] = [key_base, [[change, A.message_reply_key(key_base) == A.message_reply_key({**key_base, **change})] for change in key_changes]]


# The round table: each text has a made-up size.
class Layout:
    def __init__(self, text, size):
        parts = text.split("\n")
        self.width, self.height = round(max(map(len, parts)) * size * .58), round(len(parts) * size * 1.36)

    def set_alignment(self, _alignment):
        pass

    def get_pixel_extents(self):
        return SimpleNamespace(x=1, y=3, width=self.width - 2, height=self.height - 6), SimpleNamespace(width=self.width, height=self.height)


asb["activity_layout"] = lambda _widget, text, size, *_: Layout(text, size)
geometry_calls = []
make_geometry = asb["table_geometry"]


def table_geometry(*args):
    geometry_calls.append(args)
    return make_geometry(*args)


asb["table_geometry"] = table_geometry
STEPS = collections.Counter()


class Table(A.RoundTable):
    def __init__(self, view, data, width, height, scale):
        self.view, self.canvas = view, SimpleNamespace(get_width=lambda: width, get_height=lambda: height)
        self.window = SimpleNamespace(text_scale=scale, machine_hue=lambda index: A.MACHINE_HUES[index % 6], thread=None, data=data, table_size_changed=None)
        self.narrow, self.small, self.reader_extra, self.fitted, self.proxies, self.thread_memo = False, False, 0, None, {}, None
        self.hover = dict.fromkeys(("seat", "chord", "focus", "chord_focus", "row"))
        self.labels, self.show_key = {}, True
        self.pins = {seat_id: self.pin_info(seat_id) for seat_id in view["seated"]}
        self.chord_keys = [key for key, pair in view["pairs"].items() if pair["a"] in self.pins and pair["b"] in self.pins and pair["a"] != pair["b"]]

    def layout_key(self, _boxes):
        height = self.geometry["KH"]
        self.key = {"shown": True, "box": (12, height - 34, 250, height - 12)} if self.show_key else None

    def place_reader(self):
        pass

    label_tips = place_reader
    reset_property = place_reader

    def places(self):
        """The input that is not in the reply, and the label of each seat as [text, place, ring]."""
        order, chords = list(self.pins), self.chord_keys
        STEPS.update(step for step, _rank in self.label_steps.values())
        STEPS["hidden"] += sum(not label["shown"] for label in self.labels.values())
        lit, seats = self.open_lit()
        focus, chord_focus = self.hover["focus"], self.hover["chord_focus"]
        return {"key": self.show_key and self.key["box"], "chosen": [order.index(seat) for seat in self.chosen_seats()], "openChords": [chords.index(key) for key in chords if key in lit],
                "openSeats": [order.index(seat) for seat in order if seat in seats], "focus": None if focus is None else order.index(focus),
                "chordFocus": None if chord_focus is None else chords.index(chord_focus), "keyShown": self.show_key and self.key["shown"],
                "labels": [[label["text"], label["place"], label["ring"]] if label["shown"] else None for label in (self.labels[seat] for seat in order)], "order": [order.index(seat) for seat in self.labels],
                "boxes": [label["box"] for label in self.labels.values() if label["shown"]][:3]}


def table_case(view, reply, width, height, scale):
    table = Table(view, reply, width, height, scale)
    table.show_key = RANDOM.random() < .6
    geometry_calls.clear()
    table.layout_table()
    geometry = table.geometry
    case = {"width": width, "height": height, "scale": scale, "shrink": geometry_calls[-1][5],
            "geometry": [geometry[key] for key in ("S", "cx", "cy", "Ro", "Ri", "Rp", "Rc", "slot")], "arcs": [[key, *arc.values()] for key, arc in geometry["mach"].items()],
            "angles": list(geometry["seat"].values()) and [geometry["seat"][key] for key in geometry["ids"]], "dashes": [A.offline_dashes(geometry, arc)[::7] for arc in geometry["mach"].values()],
            "pins": [[[[text["w"], text["h"]] for text in pin["texts"]], pin["whole"], pin["late"]] for pin in table.pins.values()],
            "obstacles": [(item["x"] - 1, item["y"], item["x"] + item["w"] + 1, item["y"] + item["h"]) for entries in table.machine_items.values() for item in entries],
            "chords": [[*(list(table.pins).index(chord[end]) for end in "ab"), chord["points"][1], chord["table"][1][-1], chord["bad"], chord["width"], chord["trim"], chord["end_width"],
                        [chord["a"] in chord["ends"], chord["b"] in chord["ends"]], [[len(points), points[0], points[-1]] for points in chord["fails"]]] for chord in table.chords]}
    passes = [table.places()]
    seats, chords = list(table.pins), table.chord_keys
    states = [(None, None, None)]
    if seats:
        states += [({"kind": "session", "key": pick(seats)}, None, None), (None, pick(seats), None), ({"kind": "status", "key": "not-sent"}, None, None)]
    if chords:
        states += [({"kind": "pair", "key": pick(chords)}, None, None), (None, None, pick(chords)), ({"kind": "time", "key": (NOW - 24 * HOUR, NOW)}, pick(seats), None)]
    for thread, focus, chord_focus in RANDOM.sample(states, min(3, len(states))):
        table.window.thread, table.hover["focus"], table.hover["chord_focus"] = thread, focus, chord_focus
        preserve = RANDOM.random() < .7
        table.place_labels(preserve)
        passes.append({"preserve": preserve, **table.places()})
    case["passes"] = passes
    return case


tables = []
for count in (0, 1, 2, 12, 13, 40):
    reply = messages_reply(count + 3, pick([1, 2, 3]) if count < 3 else 3, count * 3 or 0)
    view = A.messages_view(reply, (), count)
    # A crowded table needs each seat that the brief names.
    while len(view["seated"]) < count:
        reply["messages"].append({"id": f"more{len(reply['messages'])}", "from": pick([seat["id"] for seat in reply["seats"] if seat["id"] not in view["seated"]]), "to": pick(reply["seats"])["id"],
                                  "atMs": NOW - RANDOM.randrange(HOUR), "status": pick(A.ACTIVITY_STATUSES)})
        view = A.messages_view(reply, (), count)
    tables.append({"reply": reply, "count": count, "cases": [table_case(view, reply, *size, scale) for size in ((420, 440), (640, 520), (1200, 900)) for scale in (1, 1.25, 1.6)]})
OUT["tables"] = tables
print(dict(STEPS), file=sys.stderr)

# Usage.
MAKERS = ["Anthropic", "OpenAI", "Other", "xAI", "Zhipu", "", None, 5]
MODELS = ["claude-opus-5-5", "gpt-6.1-sol", "mimo", "pi-model"]


def tokens():
    return {part: pick([0, RANDOM.randrange(1000), RANDOM.randrange(10 ** 8)]) for part in A.USAGE_PARTS}


def usage_reply():
    machine_count, count = pick([1, 2, 3, 7]), pick([0, 1, 7, 24])
    machines = [{"machineId": f"m{index}", "name": pick(["Desk", "Laptop", "\u6771\u4eac"]), "state": pick(["local", "online", "offline", None]), "lastReportAtMs": pick([0, None, NOW - 9 * 24 * HOUR, NOW])} for index in range(machine_count)]
    records = []
    for _ in range(pick([0, 1, 8, 40])):
        cost = pick([None, {}, 1, 1, 1])
        if cost == 1:
            parts = {part: RANDOM.random() * pick([.001, 1, 200]) for part in A.USAGE_PARTS}
            cost = {**parts, "total": sum(parts.values()), "savings": RANDOM.random() * 50}
        record = {"machineId": f"m{RANDOM.randrange(machine_count + 1)}", "bucket": RANDOM.randrange(-1, count + 1), "app": pick([*A.USAGE_APPS, "", "other"]), "model": pick(MODELS), "maker": pick(MAKERS), "tokens": tokens(), "cost": cost}
        if RANDOM.random() < .1:
            del record["maker"]
        records.append(record)
    rows = [{"id": f"t{index}", "machineId": f"m{RANDOM.randrange(machine_count + 1)}", "app": pick([*A.USAGE_APPS, "x"]), "title": pick(["b", "a", "\u00e9", "Z", "\U0001f980"]), "tokens": tokens(),
             "cost": pick([None, 0, 1, RANDOM.random() * 9]), "unpriced": pick([True, False, 1])} for index in range(pick([0, 3, 14]))]
    sessions = {"rows": rows, "counts": {f"m{index}": pick([0, 1, 5, 12]) for index in range(machine_count)},
                "none": {f"m{index}": pick([None, {}, {"tokens": None}, {"tokens": tokens()}, {"tokens": {"output": 0}}]) for index in range(machine_count)}}
    return {"machines": machines, "records": records, "buckets": {"unit": "day", "startsMs": [NOW - (count - index) * 24 * HOUR for index in range(count)]}, "sessions": sessions}


def usage_out(view, reply, metric, shown):
    amount = lambda item: [item["cost"], item["tokens"], item["priced"], item["unpriced_tokens"]]  # noqa: E731
    sessions = A.usage_sessions(reply, view, metric, shown)
    machines = [machine["id"] for machine in view["machines"]]
    return {"cost": view["cost"], "tokens": view["tokens"], "total": view["total"], "savings": view["savings"], "unpriced": view["unpriced_tokens"], "unpricedModels": view["unpriced_models"],
            "machines": [[row["id"], row["hue"], row["state"], *amount(row), [app["value"] for app in row["apps"].values()], row["value"], row["share"], failure(lambda: A.usage_row_value("machine", row, view))] for row in view["machines"]],
            "apps": [[row["id"], row["label"], *amount(row), row["value"], row["share"], failure(lambda: A.usage_row_value("app", row, view))] for row in view["apps"]],
            "makers": [[row["id"], row["cost"], row["tokens"], row["priced"], row["value"], row["share"]] for row in view["makers"]],
            "models": [[row["model"], row["app"], row["machines"], row["cost"], row["tokens"], row["value"], row["share"]] for row in view["models"]],
            "parts": list(view["parts"].values()), "costParts": list(view["cost_parts"].values()), "bars": [[bar["app"], bar["machine"]] for bar in view["bars"]],
            "arcs": [[arc["id"], arc["label"], arc["value"], arc["r0"], arc["r1"], arc["a0"], arc["a1"], arc["color"]] for arc in A.usage_round_arcs(view, reply["machines"], metric)],
            "notes": [A.usage_ring_note(view, True, 2, 3), A.usage_ring_note(view, False, 3, 3), A.usage_cost_basis(view), failure(lambda: A.usage_unpriced_note(view))],
            "sessions": sessions and [[[row["id"], row["app"], row["title"], machines.index(row["machine"]["id"]), row["value"], row["cost"], row["tokens"], row["unpriced"], row["share"]] for row in sessions["rows"]],
                                      sessions["other"] and [sessions["other"][key] for key in ("label", "tip", "value", "cost", "tokens", "share", "next")]]}


usage = []
for _ in range(COUNT):
    reply = usage_reply()
    on = sorted({f"m{RANDOM.randrange(8)}" for _ in range(3)} | {"m0"}) if RANDOM.random() < .5 else [machine["machineId"] for machine in reply["machines"]]
    shown = pick([8, 8, 2, 16])
    usage.append({"reply": reply, "on": on, "shown": shown, "views": [usage_out(A.usage_view(reply, set(on), metric), reply, metric, shown) for metric in ("cost", "tokens")]})
OUT["usage"] = usage
good = {"machines": [{"machineId": "m", "name": "M"}], "buckets": {"startsMs": [5]}, "records": [
    {"machineId": "m", "bucket": 0, "app": "pi", "model": "x", "tokens": dict.fromkeys(A.USAGE_PARTS, 1), "cost": {**dict.fromkeys(A.USAGE_PARTS, 1), "total": 4, "savings": 0}}]}
OUT["brokenUsage"] = []
for path in (["machines"], ["buckets"], ["records"], ["buckets", "startsMs"], ["machines", 0, "machineId"], ["machines", 0, "name"], ["records", 0, "machineId"], ["records", 0, "bucket"], ["records", 0, "app"],
             ["records", 0, "model"], ["records", 0, "tokens"], ["records", 0, "cost"], ["records", 0, "tokens", "output"], ["records", 0, "cost", "total"], ["records", 0, "cost", "savings"], ["records", 0, "cost", "uncached"]):
    reply = copy.deepcopy(good)
    place = reply
    for step in path[:-1]:
        place = place[step]
    del place[path[-1]]
    OUT["brokenUsage"].append([reply, failure(lambda: A.usage_view(reply, {"m"}, "cost"))["error"]])
values = [0, 1, 2.5, 3, 3.0000000001, 7.5, 8, 10, 12, 99, 100, 1000, 1234.5, 999_999, 1e6, 7.6e6, 1e9, 2.4e9, 1.5e12, .5, .03, .001, .0123, 1e-5] + many(lambda: RANDOM.random() * 10.0 ** RANDOM.randrange(-4, 12))
# From 5e22 up, a float is not each of the steps: the values around the limit of a step.
values += [math.nextafter(float(size * 10 ** power), way) for power in (22, 23, 25, 40, 290) for size in (4, 6, 8, 10, 20) for way in (0, math.inf, size * 10 ** power)]
# Near the limits of a float Python raises an error for the value or for the last label.
values += [math.nextafter(float(5 * 10 ** 307 * lines), way) for lines in (1, 2, 3) for way in (0, math.inf, 5 * 10 ** 307 * lines)] + [sys.float_info.max, math.inf, 1e-300, *(count * 5e-324 for count in range(1, 9))]


def axis(value, metric):
    step, labels = A.usage_axis(value, metric)
    return [float(step), labels]


OUT["axis"] = [[value, *(failure(lambda: axis(value, metric)) for metric in ("cost", "tokens"))] for value in values]
OUT["endLabels"] = [[centers, height, top, bottom, A.usage_end_label_tops(centers, height, top, bottom)] for centers, height, top, bottom in
                    [([], 14.0, 0.0, 100.0), ([50.0, 50.0], 14.0, 0.0, 100.0), ([5.0, 95.0], 60.0, 0.0, 100.0)] + many(lambda: ([RANDOM.uniform(0, 200) for _ in range(RANDOM.randrange(1, 8))], pick([14.0, 40.0]), 6.0, 180.0))]
facts = ["Today", "3 sessions", "1.2M tokens", "$4.10"]
OUT["facts"] = [[facts[:count], width, A.facts_lines(facts[:count], width, len)] for count in range(5) for width in (0, 5, 18, 19, 30, 100)]
OUT["prices"] = [[prices, A.usage_prices_text(prices)] for prices in (None, {}, {"status": "loading"}, {"status": "loading", "fetchedAtMs": NOW}, {"status": "fresh", "fetchedAtMs": NOW}, {"status": "fresh"}, {"status": "fresh", "fetchedAtMs": 0},
                                                                       {"status": "cached", "fetchedAtMs": NOW, "source": "Models"}, {"status": "cached", "fetchedAtMs": NOW, "source": ""}, {"status": "failed", "fetchedAtMs": NOW})]
OUT["scans"] = [[scan, A.usage_scan_text(scan)] for scan in (None, {}, {"complete": True, "files": 3}, {"complete": False}, {"complete": False, "files": 0}, {"complete": False, "files": 1234, "scannedFiles": 1000},
                                                             {"complete": False, "files": 1}, *({"complete": False, "files": files, "scannedFiles": done} for files, done in ((1.5, .5), (.4, 0), (10 ** 20, 1), (1e21, 10 ** 20), (1e300, 1e-7), (1234567.25, 1234.5), (0.0, 1))), {"complete": None, "files": 2, "scannedFiles": None}, {"complete": 0, "files": 1})]
OUT["toggles"] = [[on, item, sorted(A.usage_toggle(set(on), item))] for on, item in ((["a", "b"], "a"), (["a"], "a"), (["a"], "b"), ([], "a"))]

# Backups.
file = {"name": "a.json", "date": "2026-10-27", "bytes": 5, "modifiedAtMs": 9}
made = {"name": "a.json", "path": "/x/a.json", "machines": 3, "hours": 4}
status = {"enabled": True, "time": "03:00", "keep": 5, "folder": "", "path": "/p", "defaultPath": "/d", "nextAtMs": NOW, "running": False, "files": [file], "lastError": None}
# The size of a sparse or damaged file, as Node.js writes it, is above 64 bits.
LARGE = [2 ** 63 - 1, 9223372036854776000, -9223372036854776000, 2 ** 64, 10 ** 21 - 1, 1e21, True]
changes = [{}, {"made": made}, {"made": None}, {"made": {**made, "extra": 1}}, {"made": {**made, "hours": 1.0}}, {"extra": 1}, {"enabled": 1}, {"running": None}, {"nextAtMs": None}, {"nextAtMs": 1.5}, {"nextAtMs": True},
           *({"time": time} for time in ("00:00", "19:59", "23:59", "24:00", "20:60", "3:00", "03:00\n", "\u0660\u0663:00", "", 3)), *({"keep": keep} for keep in (0, 1, 30, 31, True, 5.0, "5")),
           *({key: None} for key in ("folder", "path", "defaultPath", "files")), {"files": []}, {"files": [file, 5]}, {"files": [{**file, "bytes": "5"}]}, {"files": [{**file, "more": 1}]},
           {"lastError": {"atMs": 1, "message": "Disk full."}}, {"lastError": {"atMs": 1.0, "message": "x"}}, {"lastError": {"atMs": 1}}, {"lastError": []},
           *({"files": [{**file, "modifiedAtMs": ms}]} for ms in (-1, 9_300_000_000_000_000_000, 2 ** 64, 10 ** 20, 1e21, 9.5)), {"lastError": {"atMs": 2 ** 64, "message": "x"}},
           *({"files": [{**file, "bytes": size}]} for size in LARGE), *({"nextAtMs": at} for at in LARGE), *({"made": {**made, key: count}} for key in ("machines", "hours") for count in LARGE)]
OUT["backupStatus"] = [[value, A.backup_status_valid(value), A.backup_error_text(value) if A.backup_status_valid(value) else ""] for value in
                       [{**status, **change} for change in changes] + [{key: value for key, value in status.items() if key != missing} for missing in status] + [None, [], 5, {}]]
times = [NOW + step for step in (0, -HOUR, HOUR, -24 * HOUR, 24 * HOUR, -48 * HOUR, 11 * HOUR, 12 * HOUR, 13 * HOUR, 40 * 24 * HOUR, 1, -5000, -4999, -4500, 60_000)]
times += [int(datetime(2026, 11, 1).timestamp() * 1000) + step for step in (-1, 0, HOUR, 2 * HOUR)]
OUT["backupTimes"] = [[at, now, A.backup_when(at, now), A.backup_next_text({"enabled": True, "running": False, "nextAtMs": at}, now), A.backup_refresh_delay(at, now), A.usage_export_name(at)] for at in times for now in (NOW, NOW + 11 * HOUR)]
OUT["backupStates"] = [[enabled, running, at, A.backup_next_text({"enabled": enabled, "running": running, "nextAtMs": at}, NOW)] for enabled in (True, False) for running in (True, False) for at in (None, NOW, NOW + 1)]
OUT["sizes"] = [[size, A.backup_size(size)] for size in (0, 1, 1023, 1024, 1025, 1535, 1536, 1537, 2560, 3584, 1024 * 1024 - 1, 1024 * 1024, 1234567, 5 * 1024 ** 3, -5, *(size for size in LARGE if type(size) is int), *many(lambda: RANDOM.randrange(10 ** 7)))]


def far_usage_state(ms, state, on):
    machine = {"machineId": "m", "name": "M", "state": state, "lastReportAtMs": ms}
    machines = A.usage_view({"machines": [machine], "records": [], "buckets": {"startsMs": []}}, on, "cost")["machines"]
    return machines[0]["state"] if machines else ""


# The local times at the ends of the years 1 and 9999, and the times of damaged files.
far = [253_402_318_799_999, 253_402_318_800_000, 300_000_000_000_000, 8_640_000_000_000_000, 8_640_000_000_000_001, 2 ** 53 - 1, 1e17, 1e18, 1e23, 1e300,
       -62_135_492_638_000, -62_135_492_638_001, -62_135_579_038_000, -62_135_579_038_001, -10 ** 15, -1e300, 1, -1]
OUT["farTimes"] = [[ms, [failure(lambda: far_usage_state(ms, state, on)) for state, on in (("offline", {"m"}), ("online", {"m"}), ("offline", set()))],
                    failure(lambda: A.usage_prices_text({"status": "cached", "fetchedAtMs": ms})), failure(lambda: A.backup_when(ms, NOW))] for ms in far]


# The numbers of a member are any finite number: `sum` treats an `int` and a `float` in different ways, and a gate shows the rest of 0 or not.
def node(value):
    """The number as `JSON.stringify` writes it: a whole one below 1e21 has no point."""
    return int(Decimal(repr(value))) if abs(value) < 1e21 and value == math.floor(value) else value


def odd(kind):
    return node(pick({"cost": [lambda: round(RANDOM.random() * 100, 6), lambda: float(RANDOM.randrange(100)), lambda: round(RANDOM.random(), 6)],
                      "fraction": [lambda: RANDOM.random() * 1000, lambda: float(RANDOM.randrange(10 ** 6)), lambda: RANDOM.randrange(4000) / 4, lambda: 0.0],
                      "large": [lambda: RANDOM.random() * 10.0 ** RANDOM.randrange(14, 24), lambda: float(RANDOM.randrange(2 ** 53)), lambda: 1.0, lambda: 2.0 ** RANDOM.randrange(30, 72)]}[kind])())


def rest_reply(kind):
    """The records have the usage of the sessions in another order, and usage with no price or no session."""
    amounts = [({part: odd(kind if kind != "cost" else "fraction") for part in A.USAGE_PARTS}, odd("cost")) for _ in range(RANDOM.randrange(1, 9))]
    price = lambda cost: {**dict.fromkeys(A.USAGE_PARTS, odd("cost")), "total": cost, "savings": odd("cost")}  # noqa: E731
    record = lambda tokens, cost: {"machineId": f"m{RANDOM.randrange(2)}", "bucket": 0, "app": pick(["pi", "codex"]), "model": "x", "maker": "Other", "tokens": tokens, "cost": cost}  # noqa: E731
    records = [record(tokens, price(cost)) for tokens, cost in amounts] + [record({part: odd("fraction") for part in A.USAGE_PARTS}, None) for _ in range(RANDOM.randrange(3) if kind == "cost" else 0)]
    RANDOM.shuffle(records)
    rows = [{"id": f"t{index}", "machineId": "m0", "app": "pi", "title": "a", "tokens": tokens, "cost": cost} for index, (tokens, cost) in enumerate(amounts)]
    return {"machines": [{"machineId": f"m{index}", "name": "M", "state": "online"} for index in range(2)], "records": records, "buckets": {"unit": "day", "startsMs": [NOW]},
            "sessions": {"rows": rows, "counts": {"m0": len(rows)}, "none": {"m0": {"tokens": {"output": .5}}}}}


OUT["sums"] = [[numbers, sum(numbers)] for numbers in [[], [1], [.1, 1], [1, .1, 1], [2 ** 63, .1, .2], [2 ** 63 - 1, 1, .1, .2], [.1, .2, 2 ** 63, .3, .4], [.1, -2 ** 63, .2], [1e300, 1, -1e300],
                                                            [2 ** 62, 2 ** 62, -2.0 ** 63, .1, .2, .3], [2 ** 63, -2.0 ** 63, .1, .2, .3], [.1, 2 ** 63, -2.0 ** 63, .1, .2, .3]]
               + [[odd(pick(["cost", "fraction", "large"])) for _ in range(RANDOM.randrange(1, 12))] for _ in range(COUNT * 8)]]
OUT["ratios"] = [[a, b, a / b] for a, b in [(0, 5), (3 * 10 ** 17 + 3, 4 * 10 ** 19 + 400), (2 ** 53 + 1, 2 ** 53 + 1), (1.5, 3), (3, 1.5)]
                 + [(RANDOM.randrange(10 ** RANDOM.randrange(1, 23)), RANDOM.randrange(1, 10 ** RANDOM.randrange(1, 23))) for _ in range(COUNT * 4)]]
rests = [rest_reply(kind) for kind in ("cost", "fraction", "large") for _ in range(COUNT)]
example = rest_reply("cost")
unpriced = {**example["records"][0], "tokens": dict.fromkeys(A.USAGE_PARTS, 1), "cost": None}
example["records"] = [{**unpriced, "cost": cost and {**dict.fromkeys(A.USAGE_PARTS, 0), "total": cost, "savings": 0}} for cost in (15.140524, 17.498556, 39, None, 57.24, None)]
example["sessions"] = {"rows": [{"id": f"t{index}", "machineId": "m0", "app": "pi", "title": "a", "tokens": unpriced["tokens"], "cost": cost} for index, cost in enumerate((39, 57.24, 17.498556, 15.140524))],
                       "counts": {"m0": 4}, "none": {"m0": {"tokens": {"output": 1}}}}
OUT["usageRests"], shown_rests = [], collections.Counter()
for reply in [example, *rests]:
    sections = [A.usage_sessions(reply, A.usage_view(reply, {"m0", "m1"}, metric), metric) for metric in ("cost", "tokens")]
    shown_rests.update((section["other"] and section["other"]["value"] < 1e-6, section["other"] is None) for section in sections)
    OUT["usageRests"].append([reply, [section["other"] and [section["other"][key] for key in ("label", "value", "cost", "tokens", "share")] for section in sections]])
print(dict(shown_rests), file=sys.stderr)
OUT["usage"] += [{"reply": reply, "on": ["m0", "m1"], "shown": 8, "views": [usage_out(A.usage_view(reply, {"m0", "m1"}, metric), reply, metric, 8) for metric in ("cost", "tokens")]} for reply in rests[::COUNT]]

# So are the token counts: two of them can add up to infinity.
OUT["largeUsage"] = []
for counts in ([1e308], [1e308, 1e308], [1e308, 1e308, 5, 0], [1.7e308, 7, 1e308], [5e-324], [5e-324, 0, 1]):
    for priced in ((), (0,), range(9)):
        reply = {"machines": [{"machineId": f"m{index}", "name": "M", "state": "online"} for index in range(2)], "buckets": {"unit": "day", "startsMs": [NOW]}, "records": [], "sessions": {
            "rows": [], "counts": {"m0": len(counts) + 1, "m1": 0}, "none": {"m0": {"tokens": {"output": 1e308, "uncached": 1e308}}}}}
        for index, tokens in enumerate(counts):
            tokens, cost = {**dict.fromkeys(A.USAGE_PARTS, 0), "output": tokens}, tokens / 10 if index in priced else None
            price = None if cost is None else {**dict.fromkeys(A.USAGE_PARTS, 0), "output": cost, "total": cost, "savings": 0}
            reply["records"].append({"machineId": f"m{index % 2}", "bucket": 0, "app": pick(["pi", "codex"]), "model": f"x{index}", "maker": pick(["Other", "xAI"]), "tokens": tokens, "cost": price})
            reply["sessions"]["rows"].append({"id": f"t{index}", "machineId": "m0", "app": "pi", "title": "a", "tokens": tokens, "cost": cost})
        OUT["largeUsage"] += [{"reply": reply, "on": on, "shown": 8, "views": [usage_out(A.usage_view(reply, set(on), metric), reply, metric, 8) for metric in ("cost", "tokens")]}
                              for on in (["m0"], ["m0", "m1"])]

# In the reply of the engine, infinity is null. The baseline fails only when it adds the number up.
OUT["nullUsage"] = []
for place in ("tokens", "total", "savings", "part", "session", "sessionCost", "none", "far", "noPrice"):
    for bad in ("m0", "m1"):
        for count in (0, 1):
            cost = {**dict.fromkeys(A.USAGE_PARTS, 1), "total": 4, "savings": 2}
            records = [{"machineId": machine, "bucket": 0, "app": "pi", "model": "x", "maker": "xAI", "tokens": dict.fromkeys(A.USAGE_PARTS, 5), "cost": dict(cost)} for machine in ("m0", "m1")]
            rows = [{"id": machine, "machineId": machine, "app": "pi", "title": machine, "tokens": dict.fromkeys(A.USAGE_PARTS, 1), "cost": 1} for machine in ("m0", "m1")]
            none = {machine: {"tokens": {"output": 1}} for machine in ("m0", "m1")}
            index = int(bad[1])
            if place in ("tokens", "far", "noPrice"):
                records[index]["tokens"]["output"] = None
                records[index]["bucket"] = 1 if place == "far" else 0
                if place == "noPrice":
                    records[index]["cost"] = None
            elif place in ("total", "savings", "part"):
                records[index]["cost"]["output" if place == "part" else place] = None
            elif place == "session":
                rows[index]["tokens"]["output"] = None
            elif place == "sessionCost":
                rows[index]["cost"] = None
            else:
                none[bad]["tokens"]["cacheRead"] = None
            reply = {"machines": [{"machineId": machine, "name": "M", "state": "online"} for machine in ("m0", "m1")], "buckets": {"unit": "day", "startsMs": [NOW]}, "records": records,
                     "sessions": {"rows": rows, "counts": {"m0": count, "m1": count}, "none": none}}
            for on in (["m0"], ["m1"], ["m0", "m1"]):
                for metric in ("cost", "tokens"):
                    view = failure(lambda: A.usage_view(reply, set(on), metric))
                    section = None if "error" in view else failure(lambda: A.usage_sessions(reply, view, metric))
                    if section and "error" not in section:
                        section = [len(section["rows"]), section["other"] and section["other"]["tip"]]
                    OUT["nullUsage"].append([reply, on, metric, view if "error" in view else view["total"], section])

# The time of a message of a member is any finite number.
OUT["farMessages"] = []
for times in ([1e300], [1e21], [1e17], [10 ** 17], [1.9e16], [19 * 10 ** 15], [9e15], [-1e300], [1e300, NOW], [NOW, 1e300], [10 ** 17, 1e300]):
    reply = {"machines": [], "seats": [{"id": "s0"}, {"id": "s1"}, {"id": "s2"}], "messages": [{"id": f"r{index}", "from": "s0", "to": f"s{index + 1}", "atMs": at} for index, at in enumerate(times)]}
    view = A.messages_view(reply)
    OUT["farMessages"].append([reply, view["activity"], view["seated"], view["active"]])


def compact(value):
    # Ten times smaller than an indent, and one line for each section.
    return json.dumps(value, separators=(",", ":"))


print("{" + ",\n".join(f"{compact(key)}:{compact(value)}" for key, value in OUT.items()) + "}")
