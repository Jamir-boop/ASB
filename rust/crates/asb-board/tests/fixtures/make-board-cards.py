#!/usr/bin/env python3
"""Makes board-cards.json: the results of the baseline board for fixed and random made-up input (always the same input).

Use: TZ=America/New_York ASB_BASELINE=<folder of ASB 1.26.0> python3 make-board-cards.py [<cases for each function>] > board-cards.json
A larger count or another SEED gives a longer check: `ASB_BOARD_CARDS=<file> cargo test -p asb-board --test baseline cards::`.
The locales of LOCALES must be installed. Made with Python 3.13. A result `{"raises": <type>}` is an error that the baseline does not catch."""
import ast
import copy
import io
import json
import locale
import math
import os
import ntpath
from pathlib import Path, PureWindowsPath
import random
import re
import struct
import sys
import tempfile
from types import SimpleNamespace

if os.environ.get("TZ") != "America/New_York":
    sys.exit("Run with TZ=America/New_York.")
SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
TREE = ast.parse(SOURCE.read_text())
# The code before the import of GTK, and the class with the CSS of the board.
NODES = TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))]
WINDOW = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardWindow"))
WINDOW.bases = []
SCOPE = {"__file__": str(SOURCE)}
exec(compile(ast.Module(body=[*NODES, WINDOW], type_ignores=[]), str(SOURCE), "exec"), SCOPE)


def loads(text):
    """D-38: a file that is nested too deep is not valid, with the text of the RecursionError that the baseline does not catch."""
    try:
        return json.loads(text)
    except RecursionError as error:
        raise ValueError(str(error)) from None


SCOPE["json"] = SimpleNamespace(**{**vars(json), "loads": loads})
asb = SimpleNamespace(**SCOPE)

COUNT = int(sys.argv[1]) if len(sys.argv) > 1 else 40
RANDOM = random.Random(int(os.environ.get("SEED", "20261222")))
pick, chance = RANDOM.choice, lambda percent: RANDOM.randrange(100) < percent
NOW = 1_790_000_000_000
MINUTE, HOUR, DAY = 60_000, 3_600_000, 86_400_000
LOCALES = ("C", "en_US.UTF-8", "de_DE.UTF-8", "es_ES.UTF-8", "ja_JP.UTF-8")
FAULT_LOCALES = ("C", "es_MX.UTF-8", "zh_TW.UTF-8", "ja_JP.UTF-8", "de_DE.UTF-8")


def many(make, count=COUNT):
    return [make() for _ in range(count)]


def bits(value):
    # No negative zero: it is equal to zero, and an integer has none.
    return struct.pack(">d", value + 0.0).hex()


def deep_bits(value):
    """The floats and the integers of tuples and lists as bits"""
    if isinstance(value, (tuple, list)):
        return [deep_bits(item) for item in value]
    return bits(value) if type(value) in (int, float) else value


def result(call, *arguments, **options):
    """The result, or the text of an error that the board shows"""
    try:
        return {"ok": call(*arguments, **options)}
    except (ValueError, OSError) as error:
        return {"error": str(error)}
    except Exception as error:
        return {"raises": type(error).__name__}


def uncaught(call, *arguments):
    """The result, or the last line of an error that the baseline does not catch"""
    try:
        return {"ok": call(*arguments)}
    except Exception as error:
        return {"raises": f"{type(error).__name__}: {error}"}


def checksum(text):
    """FNV-1a, for results that are too long for the file"""
    total = 0xcbf29ce484222325
    for byte in text.encode():
        total = (total ^ byte) * 0x100000001b3 % 2 ** 64
    return f"{total:016x}"


tables = {}

# Colors
color = lambda: "#" + "".join(pick(["00", "01", "0a", "0b", "10", "24", "55", "80", "C4", "e0", "fe", "ff", f"{RANDOM.randrange(256):02x}"]) for _ in range(3))
dark = lambda: "#" + "".join(f"{RANDOM.randrange(60):02x}" for _ in range(3))
light = lambda: "#" + "".join(f"{RANDOM.randrange(150, 256):02x}" for _ in range(3))
FRACTIONS = [0, .03, .06, .07, .1, .12, .15, .17, .36, .5, .67, .85, 1]
tables["mixes"] = [[a, b, bits(fraction), asb.mix_color(a, b, fraction), bits(asb.contrast(a, b)), bits(asb.luminance(a)), bits(asb.lightness(a))]
                   for a, b, fraction in [("#000000", "#010101", .5), ("#010101", "#020202", .5), ("#000000", "#ffffff", 0), ("#0a0a0a", "#0b0b0b", 1),
                                          *many(lambda: (color(), color(), pick([*FRACTIONS, RANDOM.random()])), 4 * COUNT)]]
tables["edges"] = [[a, b, c, d, bits(fraction), asb.edge_color(a, b, fraction, (c, d)), asb.contrast_floor(a, b, c, 4.5), asb.contrast_floor(a, b, c, 1.6),
                    asb.display_source_color(a, (c, d))]
                   for a, b, c, d, fraction in [("#101010", "#e0e0e0", "#101010", "#101010", .36), ("#000000", "#ffffff", "#101010", "#1a2534", .15),
                                                ("#808080", "#808080", "#777777", "#888888", .5), *many(lambda: (color(), color(), color(), color(), pick(FRACTIONS)), 2 * COUNT)]]


def theme(background, text, accent, muted, divider="#404040"):
    return dict(zip(asb.THEME_KEYS, (background, text, accent, muted, divider)))


THEMES = [theme("#101010", "#e0e0e0", "#5599ff", "#a0a0a0"), theme("#171c22", "#f0f2f5", "#f3c66b", "#b8c0cc", "#586372"), theme("#242424", "#ffffff", "#3584e4", "#9a9996", "#383838"),
          theme("#000000", "#ffffff", "#ffb900", "#999999"), theme("#ffffff", "#000000", "#0000ff", "#777777"), theme("#777777", "#808080", "#888888", "#7a7a7a"),
          *many(lambda: theme(dark(), light(), light(), light(), color())), *many(lambda: theme(color(), color(), color(), color(), color()))]
tables["themes"] = [[colors, surface, asb.highlight_color(colors), deep_bits(asb.quiet_tones(colors, asb.highlight_color(colors), False)),
                     deep_bits(asb.quiet_tones(colors, asb.highlight_color(colors), True)), deep_bits(asb.limited_color(colors)),
                     *({key: deep_bits(value) for key, value in asb.row_panel_colors(colors, colors["muted"], given).items()} for given in (None, surface)),
                     asb.number_badge_colors(colors), asb.palette_payload(colors), asb.palette_payload(None, colors), asb.palette_payload(None, colors, "#26a269", "")]
                    for colors in THEMES for surface in [pick(["#36363a", dark(), color()])]]
GUARDS = [("#55aa55", "#e04040", "#101010"), ("#5599ff", "#5599ff", "#101010"), ("#e5484d", "#e04040", "#101010"), ("#000000", "#000000", "#000000"), ("#ffffff", "#ffffff", "#ffffff"),
          ("#808080", "#818181", "#101010"), *((row["color"], row["accent"], row["background"]) for row in
                                               json.loads((SOURCE.parents[1] / "android/app/src/test/resources/accent-guard.json").read_text()))]
for _ in range(2 * COUNT):
    accent = light()
    near = "#" + "".join(f"{max(0, min(255, int(accent[at:at + 2], 16) + RANDOM.randrange(-40, 41))):02x}" for at in (1, 3, 5))
    GUARDS += [(near, accent, dark()), (color(), color(), color())]
tables["guards"] = [[*row, asb.accent_guard(*row)] for row in GUARDS]
GOOD_THEME = THEMES[1]
tables["validateTheme"] = [[value, result(asb.validate_theme, value)] for value in (
    GOOD_THEME, {key: value.upper() for key, value in GOOD_THEME.items()}, None, [], "x", 1, {}, {**GOOD_THEME, "extra": "#000000"}, {key: value for key, value in GOOD_THEME.items() if key != "muted"},
    dict(reversed(GOOD_THEME.items())), *({**GOOD_THEME, key: value} for key in asb.THEME_KEYS for value in ("#333333", "#12345", "#1234567", "#12345g", "123456", "#ffffff\n", "", None, 1, [])),
    {**GOOD_THEME, "background": "#ffffff", "text": "#333333"}, {**GOOD_THEME, "background": "#ffffff", "text": "x"}, {**GOOD_THEME, "background": "#626262"}, {**GOOD_THEME, "background": "#616161"},
    *THEMES[2:])]
tables["sourceColors"] = [[value, result(asb.validate_source_color, value)] for value in ("#AABBCC", "#aabbcc", "red", "", "#fff", "#8296b4; x", "#12345g", "#123456\n", "é23456", None, False, 42, {}, [])]

# Zoom
tables["zoomed"] = [[bits(px), zoom, asb.zoomed(px, zoom), asb.corner_reserve(zoom)] for zoom in asb.ZOOM_LEVELS for px in (2, 3, 4, 5, 6, 7, 8, 10, 12.5, 13, 14, 22, 24, 68, 240, 300)]
tables["zoomSteps"] = [[zoom, steps, asb.zoom_step(zoom, steps)] for zoom in (*asb.ZOOM_LEVELS, 0, 123) for steps in (-9, -2, -1, 0, 1, 2, 9)]
wheel_rows = []
for _ in range(COUNT):
    total, surface = 0.0, chance(50)
    for _ in range(8):
        dy = pick([0, .3, .5, -.5, 1, -1, 2.5, 10, 13.3, -20, 30, 40, -40, 39.999])
        steps, after = asb.zoom_wheel_step(total, dy, surface)
        wheel_rows.append([bits(total), bits(dy), surface, steps, bits(after)])
        total = after
tables["zoomWheel"] = wheel_rows


def board_css(colors, scale, zoom):
    """The CSS of the board window before the zoom"""
    loaded = []
    window = object.__new__(asb.SwitchboardWindow)
    window.css, window.badge_css = SimpleNamespace(load_from_string=loaded.append), SimpleNamespace(load_from_string=lambda _text: None)
    window.badge_colors, window.row_cache, window.focus_widgets = {}, {}, {}
    window.text_scale, window.board_zoom, window.hover_colors = scale, zoom, None
    window.card_heights, window.pocket_bottom, window.caption_px = (28, 42), 2, lambda: 11.0
    window.add_css_class = window.remove_css_class = lambda _name: None
    window.active_filter_chips = lambda: ()
    window.native_colors = lambda: theme("#242424", "#ffffff", "#3584e4", "#9a9996", "#383838")
    window.popover_colors, window.get_application = lambda: ("#383838", "#ffffff"), lambda: None
    with_zoom = SCOPE["zoom_css"]
    window.set_palette.__globals__["zoom_css"] = lambda css, _zoom: css
    window.set_palette(colors)
    window.set_palette.__globals__["zoom_css"] = with_zoom
    return loaded[0]


SELECTORS = [".asb-column-flow", ".asb-column-flow.asb-custom", ".asb-column-flow:not(.a, .b)", ".asb-column-flow.asb-preferences", ".asb-column-flowx", ".asb-tooltip", ".asb-tooltip-note", "window > .asb-tooltip",
             ".asb-toolbar", ".asb-toolbar-button", ".asb-toolbar-x", ".asb-filter-row", ".asb-filter-rows", ".asb-drawer-handle", ".asb-chip-dot", ".asb-session", "button:hover", "a:not(.b, .c)", "é", ">", "\x1c", ","]
SIZES = ["font-size: 13px", "font-size:\x1c13px", "min-height: 22.5px", "min-width:0px", "line-height: 1.25", "line-height: 007px", "xfont-size: 13px", "éfont-size: 13px", "-font-size: 13px", "font-size: 13pt", "font-size: 13pxx", "padding: 2px",
         "font-size: 1pxfont-size: 2px", "font-size: .5px", "font-size: 5.px", "/* font-size: 3px; */"]
css_text = lambda: "".join(pick(["", "\n", "/* { */", "@media x "]) + pick(["", " "]).join(pick(SELECTORS) for _ in range(RANDOM.randrange(5))) + "{" + "; ".join(pick(SIZES) for _ in range(RANDOM.randrange(4))) + "}" for _ in range(RANDOM.randrange(4)))
SMALL_CSS = [".asb-column-flow .a:not(.b, .c), .d { font-size: 13px }", "", "x", "{}", "a { font-size: 13px", "a /* b */ { min-width: 2px }\n\n", *many(css_text, 3 * COUNT)]
tables["zoomCss"] = [[css, zoom, asb.zoom_css(css, zoom)] for css in SMALL_CSS for zoom in (pick(asb.ZOOM_LEVELS),)]
tables["boardCss"] = [[css, [[zoom, checksum(asb.zoom_css(css, zoom))] for zoom in asb.ZOOM_LEVELS]] for css in (board_css(None, 1.0, 125), board_css(GOOD_THEME, 1.25, 100))]
tables["badOptions"] = [[value, *(result(validate, value) for validate in (asb.validate_zoom, asb.validate_column_width, asb.validate_card_limit, asb.validate_copy_kind, asb.validate_pet, asb.validate_mute_for, asb.validate_drawer_for))]
                        for value in (0, 1, 50, 80, 95, 100, 100.0, 110, 159, 160, 160.5, 200, 240.0, 500, 600, 601, 2 ** 70, -80, True, False, None, "", "100", "absolute", "name", "relative", "Absolute", "off", "crab", "cat", "dog", "30m", "1h", "always", "2h", [], {})]

# Message light
distance = lambda: pick([0, .5, 11.99, 14, 28, 720, 900, 1350, 3000, RANDOM.uniform(0, 1500)])
place = lambda: (pick([0, 2, 100, 400, RANDOM.uniform(-50, 2000)]), pick([0, 100, 400, RANDOM.uniform(-50, 1400)]))
tables["curves"] = [[*map(deep_bits, (start, end, t)), deep_bits(control), deep_bits(asb.bezier_point(start, control, end, t)), bits(math.dist(start, end)), bits(asb.message_duration(math.dist(start, end)))]
                    for start, end in [((100, 100), (400, 100)), ((100, 400), (100, 100)), ((100, 100), (100, 400)), ((0, 0), (0, 0)), ((0, 0), (50, 50)), *many(lambda: (place(), place()), 2 * COUNT)]
                    for control in [asb.message_control(start, end)] for t in [pick([0, 1, .5, RANDOM.random()])]]
TIMES = [0, .01, .025, .05, .175, .2, .25, .4999999, .5, .75, 1, *many(RANDOM.random)]
tables["tails"] = [[bits(t), bits(asb.ease_in_out_cubic(t)), deep_bits(asb.message_tail(t))] for t in TIMES]
tables["marks"] = [[*map(bits, (x, left, right)), bits(asb.message_edge(x, left, right)), bits(asb.edge_alpha(x))] for x, left, right in
                   [(-10, 0, 100), (120, 0, 100), (50, 0, 100), (0, 0, 100), (100, 0, 100), *((ms, 0, 500) for ms in (-1, 0, 60, 119, 120, 121, 300, 419, 420, 421, 570, 719, 720, 721)), *many(lambda: (RANDOM.uniform(-100, 900), RANDOM.uniform(0, 100), RANDOM.uniform(300, 800)))]]
names = ["a", "b", "c", "é"]
message = lambda: pick([lambda: {"from": pick(names), "to": pick(names), "atMs": NOW - pick([0, 1, 1.5, 29_999, 30_000, 30_001, -5_000])}] * 8 + [
    lambda: pick([None, 1, "x", [], {}, {"from": "a"}, {"from": "a", "to": 1, "atMs": NOW}, {"from": "a", "to": "b", "atMs": True}, {"from": "a", "to": "b", "atMs": "1"}, {"from": "a", "to": "b", "atMs": None}])])()
message_rows = []
for _ in range(2 * COUNT):
    messages = pick([None, {}, "x", 5]) if chance(5) else many(message, RANDOM.randrange(12))
    seen = None if chance(10) else sorted({(item["from"], item["to"], item["atMs"]) for item in (messages if isinstance(messages, list) else []) if isinstance(item, dict) and type(item.get("to")) is str and type(item.get("atMs")) in (int, float) and chance(25)})
    visible, room = RANDOM.sample(names, RANDOM.randrange(5)), RANDOM.randrange(7)
    play, keys = asb.new_messages(messages, None if seen is None else set(seen), set(visible), NOW, room)
    message_rows.append([messages, seen, visible, room, play, sorted(keys)])
tables["messages"] = message_rows

# Pets
PETS = json.loads(asb.PET_FILE.read_text())
sprites = asb.parse_pets(PETS)
tables["petSprites"] = [["envelope", checksum(json.dumps(sprites["envelope"]["runs"]))]] + [
    [name, checksum(json.dumps([pet["width"], pet["height"], pet["anchor"], pet["mirror"], pet["walkFps"], pet["reach"], [[frame, pet["frames"][frame]["runs"], pet["frames"][frame]["envelope"]] for frame in asb.PET_FRAMES]]))]
    for name, pet in sprites["pets"].items()]
GONE = "\u0000gone"
CHANGES = [[["version"], value] for value in (GONE, 2, True, 1.0, "1", None)] + [[["envelope"], value] for value in (GONE, None, [], "x", 1)] + [
    [["envelope", key], value] for key in ("width", "height", "palette", "grid") for value in (GONE, 9, 8.0, True, None, "x", [], {})] + [[["envelope", "grid", 0], value] for value in ("AAAAAAAA", "ZZZZZZZZ", "é......A", "........", "A", 1)] + [
    [["pets"], value] for value in (GONE, None, [], ["crab"], "crab", 1, 1.5, True, {})]
for name in asb.PETS[1:]:
    CHANGES += [[["pets", name], value] for value in (GONE, None, [], "x", 5)] + [
        [["pets", name, key], value] for key in ("width", "height", "anchor", "mirror", "envelopeFront", "walkFps", "palette", "frames")
        for value in (GONE, None, 0, 1, 18, 18.0, True, False, "x", [], [1, 2], [1.5, 2], [1, 2, 3], {}, {"C": "red"})]
    for frame in ("stand", "toss", "release"):
        CHANGES += [[["pets", name, "frames", frame], value] for value in (GONE, None, [], "grid", 3)] + [
            [["pets", name, "frames", frame, key], value] for key in ("grid", "over", "envelope")
            for value in (GONE, None, 0, "x", [], [1, 2], [-3, -4], [[0, 0]], [[99, 0]], [[0, -1]], [[1]], [[True, 0]], ["Z" * 18] * 18, {})]


def changed(value, path, new):
    value = copy.deepcopy(value)
    parent = value
    for key in path[:-1]:
        parent = parent[key]
    if new == GONE:
        del parent[path[-1]]
    else:
        parent[path[-1]] = new
    return value


def without_floats(value):
    return json.dumps(json.loads(json.dumps(value), parse_float=lambda text: int(value) if (value := float(text)).is_integer() else value))


def pets_result(data):
    made = result(asb.parse_pets, data)
    if made.get("raises") in ("KeyError", "TypeError", "AttributeError"):
        # The errors that load_pets catches
        try:
            asb.parse_pets(data)
        except (KeyError, TypeError, AttributeError) as error:
            return {"error": str(error)}
    if "ok" in made:
        # A width of 18.0 is 18, and one of 1.5 stays.
        return {"ok": checksum(without_floats([[name, pet["reach"], pet["frames"]["toss"]["runs"], pet["frames"]["toss"]["envelope"]] for name, pet in made["ok"]["pets"].items()]))}
    return made


def number_bits(value):
    """The bits of a number, with an infinity for an integer that no float can hold"""
    try:
        return "nan" if value != value else bits(value)
    except OverflowError:
        return bits(math.inf if value > 0 else -math.inf)


def sized(name, sizes, frame):
    """The pets file with other sizes of a pet, and the same frame ten times"""
    return changed(PETS, ["pets", name], {**PETS["pets"][name], **sizes, "frames": dict.fromkeys(asb.PET_FRAMES, frame)})


def sized_result(name, sizes, frame):
    made = uncaught(asb.parse_pets, sized(name, sizes, frame))
    if made.get("raises", "").startswith(("KeyError: ", "TypeError: ", "ValueError: ")):
        return {"error": made["raises"].partition(": ")[2]}
    if "ok" in made:
        pet = made["ok"]["pets"][name]
        stand = pet["frames"]["stand"]
        return {"ok": [*(number_bits(pet[key]) for key in ("width", "height", "reach")), [[[color, *map(number_bits, run)] for color, *run in side] for side in stand["runs"]],
                       stand["envelope"] and [list(map(number_bits, place)) for place in stand["envelope"]]]}
    return made


# Each value that the check of an empty grid lets pass as a width
WIDTHS = (None, "x", "", [], [1], {}, {"a": 1}, True, False, 0, 18, 1.5, .1, -.0, -5, 2 ** 63, 10 ** 30, -10 ** 30, 2 ** 100 + 1, 8 * 10 ** 37, 10 ** 39, 10 ** 400, -10 ** 400, 1e39, 1e308, -1e308, math.inf, -math.inf, math.nan)
sized_rows = [[name, {"width": width, "height": 0, **sizes}, {"grid": [], "over": over, "envelope": envelope}] for name in ("crab", "cat") for width in WIDTHS
              for sizes, over, envelope in [({}, [], None), ({}, [], [5, 2]), ({"envelopeFront": True}, [], [-5, 2]), ({"height": False}, [[0, 0]], None), ({"height": .0}, [[-1, 0]], None), ({}, [[0, 0], [-1, 0]], [5, 2]),
                                            ({}, [[-1, 0], [0, 0]], None), ({}, [], [10 ** 400, 2]), ({"anchor": [10 ** 400, 0]}, [], None), ({"anchor": [-10 ** 308, 0]}, [], [-10 ** 308, 0])]]
sized_rows += [[name, {"width": width, "height": height, "envelopeFront": front, **sizes}, {"grid": ["C" * len(row) for row in grid], "over": over, "envelope": [5, 2]}] for name in ("crab", "cat") for front in (False, True)
               for width, height, grid in ((True, 2, "xx"), (1.0, 2.0, "xx"), (1, True, "x"), (True, True, "x"), (False, 1, [""]), (None, 1, [""]), (True, False, "x"), (2.0, 1, ["xx"]), (1.5, 1, "x"), (math.nan, 1, "x"))
               for sizes, over in (({}, []), ({}, [[0, 0]]), ({}, [[0, 1]]), ({}, [[1, 0]]), ({"anchor": [10 ** 400, 0]}, []))]
# Integers of any size: Python counts with all their digits.
WIDE = random.Random(int(os.environ.get("SEED", "20261222")))
wide = lambda: WIDE.choice([-1, 1]) * (WIDE.getrandbits(WIDE.choice([54, 55, 60, 64, 90, 120, 127, 128, 200, 1023])) | WIDE.choice([0, 1]))
wide_rows = [[name, {"width": width, "height": 0, "anchor": [anchor, wide()]}, {"grid": [], "over": [], "envelope": envelope}] for name in ("crab", "cat")
             for width, anchor, envelope in [(2 ** 53 + 1, 0, [2 ** 53 + 1, 2 ** 53 + 1]), (0, 2 ** 53 + 1, [-2 ** 53 - 9, -2 ** 53 - 1]),
                                             *((huge, huge - near, [huge - 8 + near, near]) for huge in (2 ** 127 - 1, 2 ** 127, 2 ** 128, 10 ** 39, 10 ** 399, -10 ** 399, 10 ** 4299) for near in (0, 1, 9)),
                                             *((wide(), wide(), [wide(), wide()]) for _ in range(COUNT // 8))]]
sized_rows += wide_rows
sized_rows += [[name, {"width": width, "height": 0, **sizes}, {"grid": [], "over": over, "envelope": envelope}] for name in ("crab", "cat") for huge in (2 ** 1024 - 2 ** 970 - 1, 2 ** 1024 - 2 ** 970, -10 ** 399, 10 ** 4299)
               for width, sizes, over, envelope in [(1.5, {"anchor": [huge, 0]}, [], None), (1.5, {}, [], [huge, 0]), (1.5, {}, [], [0, huge]), (0, {"height": huge}, [], None), (huge, {}, [[huge, 0]], None), (huge, {}, [[0, huge]], None)]]
tables["petSizes"] = [[*row, sized_result(*row)] for row in sized_rows]
tables["petErrors"] = [[path, value, pets_result(changed(PETS, path, value))] for path, value in CHANGES]
flight_rows = []
end = lambda x: (x, pick([20, 80, 150, RANDOM.uniform(10, 900)]), pick([70, 140, 140.9, 141, 208, RANDOM.uniform(20, 1000)]))
FLIGHTS = [("crab", 1, (100, 80, 140), (420, 80, 140)), ("crab", 1, (100, 80, 140), (420, 150, 208)), ("cat", 2, (100, 80, 140), (100, 80, 300)), ("pigeon", 1, (500, 20, 25), (100, 80, 1200)),
           *many(lambda: (pick(asb.PETS[1:]), pick([1, 2]), end(pick([100, RANDOM.uniform(0, 1900)])), end(pick([100, 126, 420, RANDOM.uniform(0, 1900)]))), COUNT)]
for name, scale, sender, receiver in FLIGHTS:
    pet = sprites["pets"][name]
    plan = asb.pet_plan(pet, scale, sender, receiver)
    samples = []
    inside = [RANDOM.uniform(start, stop) for _name, start, stop in plan["phases"]]
    for t in [0, 60, 190, plan["ta"], plan["ta"] - 120, plan["end"], plan["end"] - 1, *(phase[1] for phase in plan["phases"]), *inside]:
        # The receiver moves a little during the flight.
        now = (receiver[0] + pick([0, 0, 3.5]), receiver[1], receiver[2])
        pose = asb.pet_pose(pet, scale, plan, t, sender, now)
        shown = None
        if pose:
            runs, left, top, flip = asb.pet_box(pet, scale, pose["frame"], pose["x"], pose["y"], pose["face"])
            shown = [pose["frame"], bits(pose["x"]), bits(pose["y"]), bits(pose["face"]), None if pose["clip"] is None else bits(pose["clip"]), left, top, flip]
        samples.append([bits(t), deep_bits(now), shown, uncaught(asb.pet_envelope, pet, scale, plan, t, now), [[x, y, bits(alpha)] for x, y, alpha in asb.pet_particles(pet, scale, plan, t, sender, now)],
                        [[index, bits(alpha)] for index, alpha in asb.pet_tints(plan, t).items()]])
    flight_rows.append([name, scale, deep_bits(sender), deep_bits(receiver), bits(plan["direction"]), plan["same_row"], [[phase, bits(start), bits(stop)] for phase, start, stop in plan["phases"]], bits(plan["ta"]), bits(plan["end"]), samples])
tables["petFlights"] = flight_rows
# Numbers that a float, or a place of GTK, cannot hold
TOO_LARGE = 2 ** 1024 - 2 ** 970


def gtk_place(value):
    """What PyGObject does with a number for Graphene"""
    number, limit = float(value), 3.4028234663852886e38
    if not -limit <= number <= limit:
        raise OverflowError(f"{number} not in range -{limit} to {limit}")
    return max(-2 ** 63, min(2 ** 63 - 1, value))


def drawn_box(pet, scale, pose):
    """The numbers that snapshot_pet gives to GTK"""
    runs, left, top, flip = asb.pet_box(pet, scale, pose["frame"], pose["x"], pose["y"], pose["face"])
    for _color, x, y, _width in runs:
        gtk_place(x * scale), gtk_place(y * scale)
    return [gtk_place(left), gtk_place(top), flip]


def shown_particles(*arguments):
    return checksum(json.dumps([[*(max(-2 ** 63, min(2 ** 63 - 1, value)) for value in place), bits(alpha)] for *place, alpha in asb.pet_particles(*arguments)]))


def drawn_envelope(*arguments):
    place = asb.pet_envelope(*arguments)
    return place and [gtk_place(value) for value in place]


limit_rows, limit_pets = [], []
for path, value in [*((["walkFps"], value) for value in (10 ** 300, 10 ** 306, TOO_LARGE - 1, TOO_LARGE, 10 ** 400)),
                    *((["anchor"], [value, 0]) for value in (2 ** 70, 10 ** 38, 10 ** 39, -10 ** 39, 10 ** 308, -10 ** 308, TOO_LARGE - 1, 2 ** 1024, 10 ** 400, -10 ** 400)), (["anchor"], [9, 10 ** 400]),
                    *((["frames", frame, "envelope"], value) for frame in ("toss", "walk2") for value in ([10 ** 38, 0], [2 * 10 ** 38, 0], [10 ** 39, 0], [-10 ** 400, 0], [0, 10 ** 39], [0, -10 ** 400]))]:
    for name in ("crab", "cat"):
        limit_pets.append((["pets", name, *path], value))
for name in ("crab", "cat"):
    for width in WIDTHS:
        # Any other value is an error in "petSizes".
        if type(width) in (bool, float, int):
            limit_pets.append((["pets", name], sized(name, {"width": width, "height": 0}, {"grid": [], "over": [], "envelope": [5, 2]})["pets"][name]))
limit_pets += [(["pets", name], sized(name, *sizes)["pets"][name]) for name, *sizes in wide_rows]
for path, value in limit_pets:
    pet = asb.parse_pets(changed(PETS, path, value))["pets"][path[1]]
    for scale, sender, receiver in ((1, (100.0, 80.0, 140.0), (420.0, 80.0, 140.0)), (2, (420.0, 80.0, 140.0), (100.0, 150.0, 208.0))):
        made = uncaught(asb.pet_plan, pet, scale, sender, receiver)
        samples = []
        for t in ([part for _name, start, stop in made["ok"]["phases"] for part in (float(start), (start + stop) / 2)] if "ok" in made else []):
            pose = uncaught(asb.pet_pose, pet, scale, made["ok"], t, sender, receiver)
            samples.append([bits(t), pose if "raises" in pose else [pose["ok"]["frame"], bits(pose["ok"]["x"]), bits(pose["ok"]["y"])], uncaught(drawn_box, pet, scale, pose["ok"]) if "ok" in pose else None,
                            uncaught(drawn_envelope, pet, scale, made["ok"], t, receiver), uncaught(shown_particles, pet, scale, made["ok"], t, sender, receiver)])
        limit_rows.append([path, value, scale, deep_bits(sender), deep_bits(receiver), made.get("raises"), samples])
tables["petLimits"] = limit_rows
toss_rows = []
for name in asb.PETS[1:]:
    pet = asb.parse_pets(changed(PETS, ["pets", name, "frames", "toss", "envelope"], None))["pets"][name]
    plan = asb.pet_plan(pet, 1, *FLIGHTS[0][2:])
    toss_rows.append([name, *map(deep_bits, FLIGHTS[0][2:]), [[bits(t), uncaught(asb.pet_envelope, pet, 1, plan, t, FLIGHTS[0][3])] for t in (0, plan["ta"] - .5, plan["ta"], plan["ta"] + 100, plan["ta"] + 239.5, plan["ta"] + 240)]])
tables["petEmptyTosses"] = toss_rows
tables["petNumbers"] = [[bits(value), asb.pet_round(value), bits(asb.pet_walk_ms(value)), [pose[0], bits(pose[1])] if (pose := asb.pet_tile_pose(value)) else None]
                        for value in (0, 2.5, 79.9, 80, 100, 160, 169.9, 170, 200, 239, 240, 319.9, 320, 330, 600, 600.5, 1200, *many(lambda: RANDOM.uniform(0, 400)))]

# Columns, places, and motion
ids = lambda rows: [row["id"] for row in rows]
tables["columns"] = [[count, width, height, column, row_height, columns, capacity, [len(part) for part in parts]] for count, width, height, column, row_height in
                     [(0, 360, 660, 240, 22), (5, 0, 0, 240, 22), (5, 492, 48, 240, 22), (5, 491, 47, 240, 22), (5, 504, 49, 240, 22), *many(lambda: (RANDOM.randrange(40), RANDOM.randrange(2500), RANDOM.randrange(1300), pick([160, 240, 300, 600]), pick([22, 28, 68])))]
                     for columns, capacity, parts in [asb.pack_columns([{"id": str(index)} for index in range(count)], width, height, column, row_height)]]
move_rows = []
for _ in range(4 * COUNT):
    cards = [str(index) for index in range(12)]
    current, target = RANDOM.sample(cards, RANDOM.randrange(9)), RANDOM.sample(cards, RANDOM.randrange(9))
    move_rows.append([current, target, *asb.column_moves(current, target)])
tables["columnMoves"] = move_rows
spot = lambda: tuple(pick([0, 0, 5, 10.5, -3]) for _ in range(3))
tables["motions"] = [[deep_bits_old, deep_bits_new, [[key, deep_bits(value)] for key, value in sorted(asb.motion_offsets(old, new).items())]] for old, new in many(lambda: tuple({key: spot() for key in "abc" if chance(70)} for _ in range(2)))
                     for deep_bits_old, deep_bits_new in [tuple([[key, deep_bits(value)] for key, value in side.items()] for side in (old, new))]]
tables["glides"] = [[bits(value), bits(asb.glide_epsilon(value))] for value in (0, 50, 63, 63.3, 64, 68, 100, 480, 490, 500, 2000, *range(1, 2000, 97), *many(lambda: RANDOM.uniform(1, 2000)))]
tables["popovers"] = [[*map(bits, row), asb.popover_shift(*row)] for row in [(0, 50, 300, 400), (350, 40, 300, 400), (10, 20, 500, 400), (0, 1, 384, 400), (0, 1, 385, 400), (3, 0, 7, 400), (3, 0, 9, 400),
                                                                             *many(lambda: (RANDOM.randrange(1200), RANDOM.randrange(300), RANDOM.randrange(500), RANDOM.randrange(200, 1500)), 2 * COUNT)]]
tables["panels"] = [[*map(bits, row), *asb.panel_place(*row)] for row in [(5, 10, 200, 300, 800, 600), (100, 100, 900, 500, 800, 600), (400, 100, 200, 300, 800, 600), (700, 550, 200, 300, 800, 600), (1, 300, 201, 295, 213, 600), (1, 300, 201, 295, 212, 600),
                                                                          *many(lambda: (RANDOM.uniform(0, 1500), RANDOM.uniform(0, 900), RANDOM.randrange(150, 500), RANDOM.randrange(100, 900), RANDOM.randrange(200, 1500), RANDOM.randrange(200, 900)), 2 * COUNT)]]
tables["numberKeys"] = [[key, asb.number_key(key)] for key in (0, 0x2f, 0x30, 0x31, 0x39, 0x3a, 0xffaf, 0xffb0, 0xffb1, 0xffb9, 0xffba, 0x1000031)]
box = lambda: (pick([0, -.5, -.6, 10, 95.5]), pick([0, -.5, -.51, 10, 90.5]), pick([0, 5, 5, 10]), pick([0, 10, 10, 11]))
key_rows = []
for _ in range(COUNT):
    rows = [{"id": str(index), "canOpen": chance(80), "canResume": chance(20)} for index in range(15)]
    bounds, viewport = {row["id"]: box() for row in rows if chance(90)}, pick([(100, 100), (0, 100), (100, 0), (100.0, 100.5)])
    key_rows.append([rows, [[key, deep_bits(value)] for key, value in bounds.items()], deep_bits(viewport), asb.number_key_rows(rows, bounds, viewport)])
tables["numberRows"] = key_rows
wheels = []
for _ in range(2 * COUNT):
    state, now, surface, events = dict(asb.COPY_WHEEL_STATE), 1.0, chance(50), []
    for _ in range(10):
        now += pick([.01, .05, .12, .13, .2, .21, .5])
        delta = pick([0, 5, 20, 29.9, 30, 40, -20, -30] if surface else [0, .1, .25, .6, .6, .99, 1, 2.5, -.6, -1])
        step, state = asb.copy_wheel_step(state, delta, now, surface)
        events.append([bits(delta), bits(now), step, bits(state["ts"]), bits(state["acc"]), state["armed"]])
    wheels.append([surface, events])
tables["wheels"] = wheels

# Titles and texts
PARTS = ["a", "B ", "Zz", " ", "  ", "\n", "\t", "\x1c", "\x85", "\xa0", "\ufeff", "\u200b", "\u200d", "\ufe0f", "é", "e\u0301", "\u0301", "語", "😀", "👨\u200d👩", "👩🏽", "🇲🇽", "\u0915\u093f", "\u20e3", "ß", "/", "-", "_", ".", "~", "\ud83d", "\\"]
words = lambda most: "".join(pick(PARTS) for _ in range(RANDOM.randrange(most + 1)))
TEXTS = ["", " ", "a", "/", "-", ".", " x", "x ", "a b", "/x/y", "a" * 84, "a" * 85, "a" * 86, "😀" * 85, "😀" * 86, "a" * 83 + " " + "b" * 9, "/home/u", "/home/u/", "/home/u/a-b/c_d.e", "/home/user", "//home/u", "a\x1cb\xa0c\ufeffd", "Untitled session",
         *many(lambda: words(14), 2 * COUNT), *many(lambda: words(80))]
measure = lambda text: sum(2 if ord(char) > 0x2000 else 1 for char in text)
tables["texts"] = [[text, asb.card_title(text), asb.tooltip_path_text(text), asb.tooltip_note_text(text), asb.short_home_path(text, "/home/u"),
                    [[width, asb.ellipsis_cut(text, width, measure)] for width in sorted({0, 1, measure(text) - 1, measure(text), RANDOM.randrange(12), RANDOM.randrange(12)}) if text or width >= 0]] for text in TEXTS]
marks = []
for code in range(sys.maxunicode + 1):
    # A character that a cut does not leave alone
    if not 0xd800 <= code < 0xe000 and asb.ellipsis_cut("a" + chr(code) + "bc", 2, len) == "…":
        if marks and marks[-1][1] == code - 1:
            marks[-1][1] = code
        else:
            marks.append([code, code])
tables["marksInCuts"] = marks
HOMES = ["/home/u", "/home/u/", "/", "//", "///", "///x", "//s/u/", "/:x", "é:x", "/home//u/./", "", "relative", "C:\\Users\\u", "C:\\Users\\u\\", "C:\\", "\\\\server\\u"]
PATHS = ["/x/a", "//s/u", "//s/u/a", "//s/u\\a", "/:x/a", "é:x/a", "é:x\\a", "/home/u", "/home/u/x", "/home/u2", "/home/u\\x", "/", "/x", "relative/x", "relative", "x", "C:\\Users\\u", "C:\\Users\\u\\x", "C:\\Users\\u2", "C:\\x", "\\\\server\\u\\x", "D:\\Users\\u"]
tables["homePaths"] = [[home, path, asb.short_home_path(path, home)] for home in HOMES for path in PATHS]
seconds = [-5, 0, 1, 59, 60, 61, 119, 120, 3540, 3541, 3599, 3600, 3601, 3660, 7199, 7200, 86_339, 86_340, 86_341, 86_399, 86_400, 86_401, 89_999, 90_000, 172_800, 176_399, 604_800, *many(lambda: RANDOM.randrange(900_000))]
tables["durations"] = [[value, asb.duration_text(value), asb.duration_text(value, True), asb.spoken_duration(value), asb.spoken_duration(value, True), asb.limit_text(value), asb.spoken_limit(value)] for value in seconds]
left = [-1, 0, .5, 1, 59_999, 60_000, 60_001, 59 * MINUTE, 59 * MINUTE + 1, HOUR, HOUR + 1, 61 * MINUTE, 90 * MINUTE, 23 * HOUR + 50 * MINUTE, 1439 * MINUTE, 1439 * MINUTE + 1, DAY - 1, DAY, DAY + 1, 40 * HOUR, 1e18, 1e27, 1e300, *many(lambda: RANDOM.randrange(2 * DAY))]
tables["lefts"] = [[bits(value), asb.mute_left_text(NOW + value, NOW), asb.mute_left_text(NOW + value, NOW, show_minutes=True), asb.short_age(NOW - value, NOW), asb.short_age(NOW + value, NOW)] for value in left]
ADDRESSES = ["http://127.0.0.1:4629", "http://127.0.0.1:4629/", "http://127.0.0.1:4629//", "http://127.0.0.1:4629?", "http://127.0.0.1:4629#", "http://127.0.0.1:4629/?#", "http://127.0.0.1:4629/x", "http://127.0.0.1:4629/?a", "http://127.0.0.1:4629/#a",
             "HTTP://127.0.0.1:1", " http://127.0.0.1:1", "\x00\x1f http://127.0.0.1:1 ", "http://127.0.0.1:1\n", "ht\ttp://127.0.0.1:1", "http://127.0.0.1", "http://127.0.0.1:", "http://127.0.0.1:0", "http://127.0.0.1:00080", "http://127.0.0.1:65535",
             "http://127.0.0.1:65536", "http://127.0.0.1:99999", "http://127.0.0.1:" + "9" * 40, *("http://127.0.0.1:" + port for port in ("0" * 4299 + "1", "0" * 4300 + "1", "1" * 4300, "1" * 4301)), "http://localhost:" + "1" * 4301, "http://127.0.0.1:x", "http://127.0.0.1:+80", "http://127.0.0.1:-1", "http://127.0.0.1:8 0", "http://127.0.0.1:8'0", "http://127.0.0.1:٣", "http://127.0.0.1:1:2",
             "http://@127.0.0.1:1", "http://:@127.0.0.1:1", "http://a@127.0.0.1:1", "http://:a@127.0.0.1:1", "http://::@127.0.0.1:1", "http://a@b@127.0.0.1:1", "http://localhost:1", "http://localhost:x", "http://[::1]:1", "http://[::1", "http://::1]", "http://a[::1]:1", "http://[::1]a",
             "http://[::1%eth0]:1", "http://[::1%]:1", "http://[::1%a%b]:1", "http://[127.0.0.1]:1", "http://[x'y]:1", "http://[v1.a]:1", "http://[v1]:1", "http://[vg.a]:1", "http://[v1.]:1", "http://[]:1", "http://[a@b]", "http://a]@[b:1", "https://127.0.0.1:1", "ftp://127.0.0.1:1", "127.0.0.1:1",
             "//127.0.0.1:1", "http:127.0.0.1:1", "http:/127.0.0.1:1", "http:///127.0.0.1:1", "", ":", "1http://127.0.0.1:1", "é://127.0.0.1:1", "http://１２7.0.0.1:1", "http://a／b:1", "http://127.0.0.1：1", "http://é:x", "http://℀@127.0.0.1:1", "http://127.0.0.1\\:1", "x+-.y://127.0.0.1:1"]
tables["addresses"] = [[value, result(asb.local_base_url, value)] for value in ADDRESSES]
os.environ["HOME"] = "/home/u"
folder_rows = []
for home in ("/home/u", "/home/u/", "", "/", "//", "///", "//net/u"):
    os.environ["HOME"] = home
    folder_rows += [[{} if value is None else {"XDG_CONFIG_HOME": value}, home, str(asb.config_dir({} if value is None else {"XDG_CONFIG_HOME": value}, "posix"))]
                    for value in (None, "", "/xdg", "/xdg/", "relative", "./relative/", "a/../b", "/a/./b//c/..", "//a", "///a", ".", "/", "//", "é b")]
tables["configFolders"] = folder_rows
# Folder names that are not UTF-8, as the characters U+0000 to U+00FF of their bytes, and the text of an error with the path
latin = lambda path: os.fsencode(path).decode("latin-1")
byte_rows = []
for home in (b"/home/h\xe9", b"/home/\xff/", b"//h\xe9", b"\xff", b"/home/\xc3\xa9"):
    os.environb[b"HOME"] = home
    for value in (None, b"", b"/tmp/x\xff", b"\xff", b"./\xe2\x82/a/../b", b"//\xf0\x9f\x98/", b"/a'\xed\xa0\x80", b"/a'\"\xef\xbf\xbd\xff\n"):
        folder = asb.config_dir({} if value is None else {"XDG_CONFIG_HOME": os.fsdecode(value)}, "posix")
        byte_rows.append([None if value is None else value.decode("latin-1"), home.decode("latin-1"), latin(folder), str(PermissionError(13, "Permission denied", str(folder)))])
tables["configFolderBytes"] = byte_rows
os.environ["HOME"] = "/home/u"
WINDOWS_HOME = "C:\\Users\\u"


class WindowsPath(PureWindowsPath):
    @classmethod
    def home(cls):
        return cls(WINDOWS_HOME)


# The rules of Windows, without its files
LINUX = {name: SCOPE[name] for name in ("Path", "os")}
WINDOWS = {"Path": WindowsPath, "os": SimpleNamespace(path=ntpath)}
WINDOWS_PATHS = ["", "C:\\A", "c:\\A\\..\\B", "C:/A//./B/", "C:\\", "C:", "C:A", "é:\\A", "é:/x", "😀:/x", "😀:\\A\\..", "éé:\\A", "::\\A", "\\A", "/A", ".", "..", "A\\B", ".\\C:\\x", "\\.\\:\\x", "\\:\\x", "\\\\", "\\\\\\A", "//", "\\\\server", "\\\\server\\",
                 "\\\\server\\share", "//server/share/a/../b", "\\\\server\\share\\\\a", "\\\\server\\c:", "\\\\?\\C:\\A", "\\\\.\\C:", "\\\\.\\pipe\\x", "\\\\?\\UNC\\server\\share", "\\\\?\\unc\\server\\share\\a", "\\\\?\\UNC\\server", "\\\\?\\é"]
SCOPE.update(WINDOWS)
folder_rows = [[{"APPDATA": path}, WINDOWS_HOME, str(asb.config_dir({"APPDATA": path}, "nt"))] for path in WINDOWS_PATHS]
for WINDOWS_HOME in WINDOWS_PATHS:
    folder_rows.append([{}, WINDOWS_HOME, str(asb.config_dir({}, "nt"))])
tables["windowsConfigFolders"] = folder_rows
SCOPE.update(LINUX)

# The timing line of the first cards
stat_line = lambda ticks: "1 (a) b) S " + "0 " * 18 + f"{ticks} 0 0"
start_rows = []
for stat, ticks_per_second, boot in [(stat_line(12345), 100, 20_000 * 10 ** 9), (stat_line(9_223_372_036), 100, 92_233_721 * 10 ** 9), (stat_line(9_223_372_037), 100, 92_233_721 * 10 ** 9), (stat_line(9_300_000_000), 100, 93_000_000_500_000_000),
                                     (stat_line(9_300_000_000), 1000, 9_300_000_500_999_999), (stat_line(12346), 3, 5 * 10 ** 12), (stat_line(2 ** 64 - 1), 100, 2 ** 63 - 1), (stat_line(1), 0, 10 ** 12), (stat_line("x"), 100, 10 ** 12), ("1 (a) S 0", 100, 10 ** 12), ("", 100, 10 ** 12)]:
    line, board_ns = io.StringIO(), 777_999_999
    KEPT = {name: SCOPE[name] for name in ("Path", "os", "sys", "time")}
    SCOPE.update(Path=lambda _path: SimpleNamespace(read_text=lambda: stat), os=SimpleNamespace(sysconf=lambda _name: ticks_per_second), sys=SimpleNamespace(platform="linux", stderr=line),
                 time=SimpleNamespace(CLOCK_BOOTTIME=7, clock_gettime_ns=lambda _clock: boot, monotonic_ns=lambda: asb.BOARD_START_NS + board_ns))
    asb.print_first_cards_time()
    SCOPE.update(KEPT)
    start_rows.append([stat, ticks_per_second, boot, board_ns, line.getvalue()])
tables["firstCards"] = start_rows

# Files
LAYOUTS = [{"version": 1, "columnWidth": 180}, {"version": 1.0, "columnWidth": 300}, {"version": True, "columnWidth": 300}, {"version": "1", "columnWidth": 300}, {"version": 2, "columnWidth": 300}, {"version": None, "columnWidth": 300}, {"columnWidth": 300}, {"version": 1}, [], None, 1, "x", {}]
OPTIONS = {"columnWidth": (160, 600, 159, 601, 300.0, True, None, "240", 2 ** 70), "view": ("compact", "comfortable", "x", None, 1), "showAppPills": (0, "x", None), "cardLimit": (50, 100, 200, 500, 0, 99, 100.0, False, None, "All"),
           "copyKind": ("absolute", "name", "relative", "session-id", "x", None, []), "pet": ("off", "crab", "dog", None), "muteFor": ("30m", "always", "2h", None), "drawerFor": ("always", "1h", "30m", None), "zoom": (80, 100, 200, 95, 100.0, None),
           "backgroundCounts": (True, False, 1, None, "true"), "sounds": (True, False, 0, None), "foldedMachines": ([], ["b", "", "a", "b"], ["x" * 64], ["x" * 65], ["é" * 64], ["é" * 65], ["😀" * 64], [str(n) for n in range(64)], [str(n) for n in range(65)], [1], "x", None, {"a": 1}), "other": (1,)}
LAYOUTS += [{"version": 1, "columnWidth": 240, key: value} for key, values in OPTIONS.items() for value in values]
LAYOUTS += many(lambda: {"version": 1, "columnWidth": pick(OPTIONS["columnWidth"][:2]), **{key: pick(values[:2] if chance(75) else values) for key, values in OPTIONS.items() if key not in ("columnWidth", "other") and chance(50)}}, 2 * COUNT)
TEXT_FILES = [b"", b"{", b"[", b"nul", b"\xef\xbb\xbf{}", b'{"version": 2, "version": 1, "columnWidth": 300}', b'{"version": 1, "columnWidth": 300,}', b'{"version": 1, "columnWidth": NaN}', b"\r\n {\r\n", b"[1] x", b"\xff\xfe", b"[" * 200_000,
              *(start * count + b"1" + end * count for start, end in ((b"[", b"]"), (b'{"a":', b"}")) for count in (999, 1000, 9_998, 9_999))]
# The IDs of machines with a lone surrogate, which ASB writes again, and values that are nested deeper than the port keeps
FOLDED = [["a\ud83d"], ["\ud83d", "\ude00"], ["\ude00", "\ud83d", "\ud83d"], ["\ue000", "\ud83d", "\ufdd0", "\ufdd0d83d", "\U0001f600", "\ud7ff", "a", ""], ["\ud83d" * 64], ["\ud83d" * 65], ["\ufdd0" * 64], ["x" * 63 + "\ud83d"], ["x" * 64 + "\ud83d"]]
DEEP_LAYOUTS = [b'{"version": 1, "columnWidth": 240, "%s": %s1%s}' % (key, b"[" * count, b"]" * count) for key in (b"foldedMachines", b"showAppPills", b"other") for count in (998, 999, 1000, 9_997, 9_998)]
BOARD = {"columnWidth": 240, "view": "compact", "cardLimit": 100, "copyKind": "absolute", "pet": "off", "muteFor": "30m", "drawerFor": "always", "zoom": 100, "backgroundCounts": False, "sounds": True, "foldedMachines": []}
NAMES = {"columnWidth": "width", "view": "view", "cardLimit": "card_limit", "copyKind": "copy_kind", "pet": "pet", "muteFor": "mute_for", "drawerFor": "drawer_for", "zoom": "zoom", "backgroundCounts": "background_counts", "sounds": "sounds", "foldedMachines": "folded_machines"}


def file_result(call, path, content):
    path.write_bytes(content)
    return result(call, path)


def text_of(content):
    """A long text is a list of its parts, each with its count."""
    text = content.decode("latin-1")
    return text if len(text) < 2000 else [[part[1], len(part[0]) // len(part[1])] for part in re.finditer(r'(\[|\]|\{"a":|\{|\}|[^][{}]+)\1*', text)]


locale.setlocale(locale.LC_ALL, "C.UTF-8")
with tempfile.TemporaryDirectory(prefix="asb-board-cards-") as folder:
    path = Path(folder) / "file.json"
    dumps = lambda value: json.dumps(value).encode()
    tables["layoutFiles"] = [[text_of(content), file_result(asb.read_layout, path, content)] for content in (*TEXT_FILES, *DEEP_LAYOUTS, *map(dumps, LAYOUTS))]
    trip_rows = []
    for folded in FOLDED:
        path.write_bytes(content := dumps({"version": 1, "columnWidth": 240, "foldedMachines": folded}))
        read = asb.read_layout(path)
        asb.write_layout(path, width=300)
        trip_rows.append([text_of(content), len(read["foldedMachines"]), text_of(path.read_bytes())])
    tables["layoutTrips"] = trip_rows
    tables["petFiles"] = [[text_of(content), file_result(asb.load_pets.__wrapped__, path, content)] for content in TEXT_FILES]
    themes = [{"mode": "custom", "colors": GOOD_THEME}, {"mode": "custom", "colors": GOOD_THEME, "x": 1}, {"mode": "gnome"}, {"mode": "custom"}, {"mode": "custom", "colors": {**GOOD_THEME, "text": "#333333"}}, {"mode": 1}, [], None]
    tables["themeFiles"] = [[text_of(content), file_result(asb.read_theme, path, content)] for content in (*TEXT_FILES, *map(dumps, themes))]
    size = lambda: {"width": pick([359, 360, 1000, 16384, 16385, 1000.0, True, "1000"][1:4] * 4 + [359, 16385, 1000.0, True, "1000", 2 ** 40]), "height": pick([360, 700, 16384]), "maximized": pick([True, False, False, 0, None])}
    sizes = [{"version": pick([1, 1, 1, 1, 1.0, True, 2, "1"]), **{kind: size() for kind in RANDOM.sample(["messages", "usage", "board"], RANDOM.randrange(4))}} for _ in range(COUNT)]
    size_rows = []
    for content in (*TEXT_FILES, *map(dumps, [*sizes, {"version": 1, "messages": [], "usage": {"width": 948, "height": 760, "maximized": False}}])):
        read = file_result(lambda path: [[kind, *value] for kind, value in asb.read_window_sizes(path).items()], path, content)
        save = (pick(["messages", "usage", "board"]), pick([359, 360, 1000]), pick([700, 16385]), chance(50))
        path.write_bytes(content)
        asb.write_window_size(path, *save)
        size_rows.append([text_of(content), read, save, text_of(path.read_bytes())])
    tables["sizeFiles"] = size_rows
    save_rows = []
    for _ in range(4 * COUNT):
        options = {key: pick([value for value in OPTIONS[key] if type(value) is type(BOARD[key]) and value not in ("x", 2 ** 70)] + [BOARD[key]]) if chance(40) else BOARD[key] for key in BOARD}
        if options["foldedMachines"] and any(type(item) is not str for item in options["foldedMachines"]):
            options["foldedMachines"] = []
        # A reset of the width gives no width.
        reset = chance(25)
        path.unlink(missing_ok=True)
        made = result(asb.write_layout, path, **{NAMES[key]: value for key, value in options.items() if not (reset and key == "columnWidth")})
        save_rows.append([options, reset, made.get("error"), path.read_text() if path.exists() else None])
    tables["layoutSaves"] = save_rows
    asb.write_theme(path, {key: value.upper() for key, value in GOOD_THEME.items()})
    tables["themeSaves"] = [[GOOD_THEME, path.read_text()]]
    # The texts of the system, with the folder as <folder>.
    root, faults = Path(folder), []

    def fault(name, call):
        text = result(call).get("error", "").replace(folder, "<folder>")
        faults.append([name, re.sub(r"\.asb-\w{8}", ".asb-<name>", text)])

    (root / "a-folder").mkdir()
    (root / "a-folder" / "x").write_text("")
    (root / "a-file").write_text("{}")
    (root / "loop").symlink_to("loop")
    fault("read a folder", lambda: asb.read_layout(root / "a-folder"))
    fault("read in a file", lambda: asb.read_layout(root / "a-file" / "x"))
    fault("read a loop", lambda: asb.read_layout(root / "loop"))
    fault("read a long name", lambda: asb.read_layout(root / ("x" * 300)))
    fault("delete a folder", lambda: asb.write_theme(root / "a-folder"))
    fault("write in a file", lambda: asb.write_config(root / "a-file" / "new" / "x", {}))
    fault("write in a new folder in a file", lambda: asb.write_config(root / "a-file" / "x", {}))
    # A relative path (a relative XDG_CONFIG_HOME)
    before = os.getcwd()
    os.chdir(folder)
    for path in ("a-folder", "a-folder/../a-folder", f"{folder}/a-folder", f"/{folder}/a-folder"):
        fault(f"write over {path.replace(folder, '<folder>')}", lambda: asb.write_config(path, {}))
    if os.getuid():
        (root / "read-only").mkdir()
        (root / "read-only").chmod(0o500)
        fault("write in read-only", lambda: asb.write_config("read-only/x", {}))
        fault("write in <folder>/read-only", lambda: asb.write_config(root / "read-only" / "x", {}))
        (root / "read-only").chmod(0o700)
    os.chdir(before)
    if os.getuid():
        (root / "locked").mkdir()
        (root / "locked" / "x").write_text("{}")
        (root / "locked" / "x").chmod(0)
        fault("read a locked file", lambda: asb.read_theme(root / "locked" / "x"))
        (root / "locked").chmod(0o500)
        fault("delete in a locked folder", lambda: asb.write_theme(root / "locked" / "x"))
        fault("make a folder in a locked folder", lambda: asb.write_config(root / "locked" / "it's" / "x", {}))
        (root / "locked").chmod(0)
        fault("read in a locked folder", lambda: asb.read_theme(root / "locked" / "x"))
        (root / "locked").chmod(0o700)
    tables["faults"] = faults
    # The words of the C library in the language of the user (D-53)
    locale_faults = []
    os.environ.pop("LANGUAGE", None)
    for language in FAULT_LOCALES:
        locale.setlocale(locale.LC_ALL, language)
        for number, name in enumerate((b"plain", "caf\u00e9 \u6c92".encode(), b"caf\xe9")):
            place = root / f"language-{number}" / os.fsdecode(name)
            (place / "a-folder" / "x").mkdir(parents=True, exist_ok=True)
            (place / "a-file").write_text("{}")
            for action, call, path in (("read", asb.read_layout, "a-folder"), ("delete", asb.write_theme, "a-folder"), ("write", lambda path: asb.write_config(path, {}), "a-folder"), ("write", lambda path: asb.write_config(path, {}), "a-file/x"), ("read", asb.read_layout, "x" * 300)):
                text = result(call, place / path).get("error", "").replace(folder, "<folder>")
                locale_faults.append([language, number, list(name), action, path, re.sub(r"\.asb-\w{8}", ".asb-<name>", text)])
    locale.setlocale(locale.LC_ALL, "C")
    tables["localeFaults"] = locale_faults

# ASB Bridge
STATES = [*asb.BRIDGE_STATES, "other", None, 1]
bridge_app = lambda: {key: value for key, value in {"provider": pick(["codex", "claude-desktop-code", "opencode", "antigravity", "pi", "mcode", None]), "sourceId": pick(["a", "b", "c"]), "label": pick(["Codex", "Claude", "é"]), "state": pick(STATES[:9] if chance(90) else STATES),
                                                    "version": pick(["0.9.3", "0.9.4", "0.9.4", "", None, 1]), "live": pick([0, 1, 2, 2.0, True, None, "2", -1]), "canInstall": pick([True, False, 1, None])}.items() if chance(90) or key in ("sourceId", "label", "state")}
APPS = [*({"provider": provider, "state": state, "version": "0.9.4", "live": 2, "canInstall": True} for provider in ("codex", "antigravity", "pi", "claude-desktop-code", "opencode") for state in STATES if state is None or isinstance(state, str)), *many(bridge_app, 2 * COUNT)]
tables["bridgeApps"] = [[app, asb.bridge_state_line(app), asb.bridge_detail(app), asb.bridge_action(app), list(asb.BRIDGE_STATES.get(app.get("state"), asb.BRIDGE_STATES["unknown"]))] for app in APPS]
machine = lambda: {key: value for key, value in {"name": "Desk", "isSelf": chance(30), "state": pick(["offline", "old", "error", "checking", "ready", "other"][2:] if chance(80) else ["offline", "old"]), "apps": [{**bridge_app(), "version": pick(["0.9.3", "0.9.4", "", None])} for _ in range(RANDOM.randrange(4))],
                                              "live": pick([0, 1, 2, True, None]), "checking": pick([True, False, 1]), "error": pick(["No answer.", "", None, 1]), "expectedVersion": pick(["0.9.4", ""])}.items() if chance(85) or key in ("name", "isSelf", "state")}
ODD_VERSIONS = [None, "", "1", 0, 0.0, 1, 1.0, -0.0, 2.5, 2 ** 53, 2 ** 53 + 1, float(2 ** 53), 10 ** 30, True, False, float("nan"), [], [1, "a"], {}, {"a": None}]
missing = {"state": "ready", "apps": [{"sourceId": "a", "label": "A", "state": "missing"}] * 2}
tables["bridgeMachines"] = [[value, result(asb.machine_bridge_line, value)] for value in [{"state": "old", "live": 2}, {"state": "old", "live": 0}, {"state": "old"}, missing, {},
                                                                                             *({"state": "ready", "expectedVersion": expected, "apps": [{"label": "A", "state": "ready", "version": version} for version in ODD_VERSIONS]} for expected in ODD_VERSIONS), *many(machine, 4 * COUNT)]]
REPLY = {"api": 1, "machines": [{"name": "A", "isSelf": False, "state": "ready", "apps": []}, {"name": "B", "isSelf": True, "state": "ready", "extra": 1, "apps": [{"sourceId": "a", "label": "x", "state": "ready"}, {"sourceId": "b", "label": "y", "state": "ready"}, {"sourceId": "a", "label": "z", "state": "ready"}]},
                                {"name": "C", "isSelf": True, "state": "ready", "apps": [{"sourceId": "c", "label": "w", "state": "ready"}]}]}
BAD = (None, 1, 1.0, True, "x", [], {}, [1], [None])
replies = [REPLY, *BAD, *(changed(REPLY, path, value) for path in (["api"], ["machines"], ["machines", 0], *(["machines", 1, key] for key in ("name", "isSelf", "state", "apps")), ["machines", 1, "apps", 0], *(["machines", 1, "apps", 0, key] for key in ("sourceId", "label", "state"))) for value in (GONE, *BAD))]
tables["bridgeReplies"] = [[value, valid, [[key, app["label"]] for key, app in sorted(asb.bridge_self_apps(value).items())] if valid else None] for value in replies for valid in [asb.bridge_valid(value)]]
tables["profileTitles"] = [[value, asb.profile_subtitle(value)] for value in ({"provider": provider, "enabled": enabled, **status} for provider in ("codex", "pi", "other") for enabled in (True, False)
                                                                               for status in ({}, {"status": "ready"}, {"status": "ready", "sessionCount": 0}, {"status": "ok", "sessionCount": 1}, {"status": "ok", "sessionCount": 2}, {"status": "ERROR now"}, {"status": "ßx"}))]

# Profile form
FORM = {"provider": "claude-desktop-code", "name": "Claude", "data_dir": "/profile", "launcher": "", "enabled": True}
FIELDS = {"provider": ("codex", "opencode", "antigravity", "pi", "mcode", "other", ""), "name": ("", " ", "\x1c", " Work ", "x" * 80, "x" * 81, "é" * 80, "x" * 79 + "  ", "😀" * 81, "a\nb", "a\x7f", "a\x85b", "\xa0a", "Name\n"), "identity": ("", "a", "-a", "a-", "A", "a_b", "a" * 80, "a" * 81, "a\n", "é", "opencode", "pi", "mcode", "antigravity"),
          "data_dir": ("", " ", "relative", "/a/../b", " ~/x ", "~", "~/", "~//x", "~root/x", "~root", "~nobody-has-this-name/x", "/a\nb", "/a\n", "\t/a", "/é", "C:\\x", "~\\x"), "launcher": ("x", " ", "~/bin/x", "/bin/x\x00", "/bin/x "), "projects_dir": ("", "/t", "t", "~/t", "/t\x1f", " "),
          "enabled": (False,), "color": (None, "#B28F80", "#fff", "", "red"), "show_marker": (None, True, False), "remote_claude": (None, "auto", "bridge", "native", "Auto", "")}
forms = [{**FORM, key: value} for key, values in FIELDS.items() for value in values] + [{**FORM, "provider": provider, "identity": identity} for provider in ("opencode", "pi", "codex") for identity in ("opencode", "pi", "")]
forms += many(lambda: {**FORM, **{key: pick(values) for key, values in FIELDS.items() if chance(25)}}, 5 * COUNT)
tables["forms"] = [[form, result(asb.source_form_body, **form)] for form in forms]
os.environ.update(USERPROFILE="C:\\Users\\u", USERNAME="u")
SCOPE.update(WINDOWS)
paths = [*WINDOWS_PATHS, *FIELDS["data_dir"], "~\\a/b", "~root\\a", "\\~"]
tables["windowsForms"] = [[form, result(asb.source_form_body, **form)] for form in ({**FORM, **{key: path}} for path in paths for key in ("data_dir", "launcher", "projects_dir"))]
SCOPE.update(LINUX)
tables["revisions"] = [[value, asb.source_revision(value)] for value in ("a" * 64, "0f" * 32, "a" * 63, "a" * 65, "A" * 64, "g" * 64, "a" * 64 + "\n", "é" * 32, None, 1, [])]
tables["editValues"] = [[source, list(asb.source_edit_values(source))] for source in ({}, {"id": "a"}, {"id": "a", "sessionCount": 3, "enabled": False, "remoteClaude": "native", "color": None}, {**{key: 1 for key in ("id", "provider", "label", "dataDir", "launcher", "projectsDir", "enabled", "color", "showMarker", "builtin", "remoteClaude")}})]
tables["intervals"] = [[{} if value == GONE else {"refreshIntervalMs": value}, asb.refresh_interval({} if value == GONE else {"refreshIntervalMs": value})] for value in (2000, 5000, 3000, "2000", 2000.0, 5000.0, True, None, GONE)]

# Rows
# The marks read the real clock: each reset is before the last run of this script or far after it.
FAR = 6_000_000_000_000
flag = lambda: pick([True, True, False, None, 1, 0, "", "x"]) if chance(10) else chance(60)
time_of = lambda *extra: pick([0, NOW, NOW - 1, NOW - MINUTE, NOW - 5 * MINUTE, NOW - 90 * MINUTE, NOW - 3 * DAY, NOW - RANDOM.randrange(3 * DAY), *extra])
end_time = lambda: pick([0, NOW, NOW + 1, NOW + MINUTE, NOW + 90 * MINUTE, NOW + 9 * HOUR, NOW + 10 * HOUR, NOW + DAY - 1, NOW + 1439 * MINUTE + 30_000, NOW + DAY, NOW + 6 * DAY + 23 * HOUR, NOW + 7 * DAY, NOW + 12 * DAY, NOW - 5, -1, NOW + RANDOM.randrange(9 * DAY)])
WORDS = ["", "ASB", "Größe", "STRASSE 5", "Fix  the\nboard ", "Untitled session", "Untitled remote session", "a" * 86, "日本 語", "😀 x", "None", "x\ud83d"]
REFERENCE = "asb:1/0123456789abcdef/codex/" + "f" * 32 + "/codex:123e4567"
FIELDS = {
    "provider": lambda: pick(["codex", "claude-desktop-code", "opencode", "antigravity", "pi", "mcode", "other", "", None]), "providerLabel": lambda: pick(["", "Codex", "Claude Desktop Code", None]), "title": lambda: pick(WORDS),
    "cwd": lambda: pick(["", None, "/home/u", "/home/u/src/ASB", "/home/user", "/example/Notes"]), "projectName": lambda: pick(["", None, "ASB"]), "surface": lambda: pick(["cli", "cli", "app", None]), "reason": lambda: pick(["", "No signal.", "The Claude Code process ended during a task."]),
    "sourceId": lambda: pick(["", "codex", "codex-2", "claude", None]), "sourceLabel": lambda: pick(["", "Codex", "Work", None]), "sourceCount": lambda: pick([0, 1, 2, 2, 3, 2.0, True, None]), "sourceShowMarker": lambda: pick([True, True, False, None, 1]), "sourceColor": lambda: pick(["#8296B4", "#b28f80", "red", "", None, 1]),
    "remote": lambda: pick([True, False, False, False, 1]), "machineId": lambda: pick(["m1", "m2", "", None]), "machineName": lambda: pick(["Desk", "desk", "", None, 7]), "lastOutcome": lambda: pick(["", "failed", "stopped", "limit", "limit", None]),
    "pendingSource": lambda: pick(["", "manual-unread", "native-unread", "observed-completion", "observed-failure", "user-question", None]), "updatedAtMs": lambda: time_of(NOW + 5000, NOW - .5), "mutedAtMs": lambda: pick([None, time_of()]), "workingSinceMs": lambda: time_of(None, True, "1", -1, NOW + 1, NOW - .5, NOW - 59_500),
    "mutedUntilMs": lambda: pick([end_time(), end_time(), None, "1", True, float(NOW + 5)]), "drawerUntilMs": lambda: pick([end_time(), end_time(), None, "1", True, NOW + .5]), "limitResetsAtMs": lambda: pick([None, "1", True, end_time(), end_time(), end_time(), FAR, FAR, 8.64e15, 8.64e15 + 2, 1e20, NOW + 9 * HOUR + .5]), "pinIndex": lambda: RANDOM.randrange(4),
    "backgroundCommands": lambda: pick([0, 1, 3, "2", True, 1.5, -1]), "backgroundAgents": lambda: pick([0, 1, 2, None]), "reference": lambda: pick([REFERENCE, REFERENCE, "a b", "", None, 7, "a" * 384, "a" * 385, "é", "\x7f"]), "compactReference": lambda: pick(["asb:x/y", "a\nb", "", None]),
    "referenceUnavailable": lambda: pick(["unknown-source", "no-machine-identity", "invalid-app-id", "unsupported-type", "old-peer", "ambiguous-source", "new", None, ["x"]]),
    **{key: flag for key in ("actionRequired", "actionAttention", "questionAttention", "questionPending", "alert", "unread", "pending", "discardResult", "manualUnread", "nativeAttention", "completionAttention", "failedAttention", "retainedUnread", "processEnded", "canOpen", "canResume", "canFocus", "inTerminal", "inRune", "opensInRune", "opensInKitty", "openChoice")},
}
RARE = ("muted", "drawer", "pinned", "archived")


def session(identity="a"):
    share = pick([10, 30, 60])
    row = {"id": identity, "state": pick(["working", "waiting", "idle", "idle", "unknown", "foo"])}
    row.update({key: make() for key, make in FIELDS.items() if chance(share)})
    row.update({key: True for key in RARE if chance(25)})
    if chance(3):
        del row["state"]
    return row


OUTCOMES = {"question": "question", "alert": "alert", "dot": "dot", "discard": "discard", "stop": "stop", "": None}


def model_of(row, *options):
    model = asb.tooltip_model(row, NOW, "/home/u", *options)
    return {**model, "indicator": OUTCOMES[model["indicator"]], "app_color": model["app_color"] or None, "description": asb.tooltip_description(model)}


def row_results(row):
    calls = {
        "mark": lambda: OUTCOMES[asb.attention_indicator(row)], "drawerMark": lambda: OUTCOMES[asb.attention_indicator(row, True)], "showsAction": lambda: asb.shows_action(row), "drawerOffer": lambda: asb.drawer_offer(row), "waitNote": lambda: asb.question_wait_note(row),
        "quiet": lambda: bool(asb.quiet_card(row)), "word": lambda: asb.state_word(row), "actions": lambda: asb.row_menu_actions(row, NOW), "controls": lambda: [[slot, *control] for slot, control in asb.row_panel_controls(row, NOW).items()],
        "muted": lambda: asb.mute_active(row, NOW), "muteFlag": lambda: asb.mute_flag_text(row, NOW), "muteTip": lambda: asb.mute_button_tip(row, "1h", NOW), "muteEnd": lambda: asb.mute_until_ms(row), "drawerEnd": lambda: asb.drawer_until_ms(row), "drawerCaption": lambda: asb.drawer_caption_text(row, NOW),
        "working": lambda: asb.working_duration(row, NOW), "limit": lambda: asb.limit_left(row, NOW), "wait": lambda: bits(asb.clock_wait([row], NOW)), "meta": lambda: asb.row_meta(row, NOW), "viewOnly": lambda: bool(asb.is_view_only(row)), "where": lambda: list(map(str, asb.row_where(row))) if asb.row_where(row)[0] else None,
        "background": lambda: [asb.background_counts(row), asb.background_sentence(row)], "noOpen": lambda: asb.no_open_title(row), "tone": lambda: asb.view_only_tone(row) or None, "opens": lambda: asb.can_open_row(row), "dot": lambda: asb.source_marker_color(row) or None,
        "absolute": lambda: list(asb.card_copy(row)[:2]), "name": lambda: list(asb.card_copy(row, "name")[:2]), "profile": lambda: asb.row_profile_key(row), "signature": lambda: checksum(json.dumps(asb.attention_signature(row))),
        "tooltip": lambda: model_of(row), "drawerTooltip": lambda: model_of(row, "Cannot open.", True, False)}
    made = {}
    for name, call in calls.items():
        value = result(call)
        made[name] = value["ok"] if "ok" in value else value
    return made


ENDS = (8_640_000_000_000_001, 8_700_000_000_000_000, 2 ** 53 - 1)
ROWS = [*({"id": "a", "state": "idle", "updatedAtMs": time} for time in (-1e18, -1e27, -1e300)), *({"id": "a", "state": "idle", flag: True, f"{flag}UntilMs": time} for flag in ("muted", "drawer") for time in ENDS),
        {"id": "a", "state": "idle", "drawer": True, "lastOutcome": "limit", "limitResetsAtMs": FAR}, {"id": "a", "canFocus": True, "state": "idle"}, {"id": "a", "canResume": True, "opensInKitty": True, "canOpen": True},
        *({"id": "a", "state": state, **{key: True for key in keys}} for state in ("working", "waiting", "idle", "unknown") for keys in ((), ("drawer",), ("muted",), ("actionRequired",), ("actionRequired", "drawer"), ("actionRequired", "muted", "actionAttention"), ("discardResult",), ("drawer", "questionAttention")))]
row_tables = []
for name in LOCALES:
    locale.setlocale(locale.LC_ALL, name)
    row_tables += [[name, row, row_results(row)] for row in ([*ROWS, *many(session, 6 * COUNT)] if name == LOCALES[1] else many(session, COUNT))]
tables["rows"] = row_tables
clocks = []
for name in LOCALES:
    locale.setlocale(locale.LC_ALL, name)
    for ms in (NOW, NOW + 10 * HOUR, 0, -1, 1_772_953_199_999, 1_772_953_200_000, 1_793_512_799_999, 1_793_512_800_000, 1_798_779_599_999, 1_798_779_600_000, *ENDS, *many(lambda: NOW + RANDOM.randrange(-400 * DAY, 400 * DAY) + .75, 10)):
        clocks.append([name, bits(ms), asb.local_clock_text(ms), asb.local_end_text(ms, NOW), [asb.mute_end_text(choice, ms) for choice in asb.MUTE_CHOICES]])
tables["clocks"] = clocks
locale.setlocale(locale.LC_ALL, "C.UTF-8")
tables["waits"] = [[rows, bits(asb.clock_wait(rows, NOW))] for rows in many(lambda: many(session, RANDOM.randrange(5)))]
tables["choices"] = [["mute", choice, asb.MUTE_WORDS[choice], asb.MUTE_TIPS[choice], asb.MUTE_DONE[choice], asb.mute_body(choice), asb.mute_step(choice, 1), asb.mute_step(choice, -1), asb.mute_step(choice, 9)] for choice in asb.MUTE_CHOICES] + [
    ["drawer", choice, asb.DRAWER_WORDS[choice], asb.DRAWER_TIPS[choice], None, asb.mute_body(choice, asb.DRAWER_DURATIONS), *(asb.mute_step(choice, step, asb.DRAWER_CHOICES) for step in (1, -1, 9))] for choice in asb.DRAWER_CHOICES]
tables["copyKinds"] = [[kind, asb.COPY_KIND_WORDS[kind], asb.COPY_DONE_TEXT[kind], asb.COPY_KIND_ICONS[kind], asb.COPY_OBJECTS[kind], asb.COPY_CAPTIONS[kind]] for kind in asb.COPY_KINDS]
tables["remoteClaude"] = [list(choice) for choice in asb.REMOTE_CLAUDE]

# Boards
QUERIES = ["", " ", "cx:", " CX : ", "cl:größe", "claude:x", "codex :  ASB", "oc:", "opencode:", "PI:", "mcode\xa0:\x1c", "agy: x", "antigravity:", "cx", "c:", "ss", "SS", "none", "asb\n", "STRASSE", "straße", "\u2003Notes ", "strasse 5", "cx:cl:", "日本", "clx:", "codexx:", ":", "cx:\nASB", "x\ud83d"]
TURKISH = [*(before + letters + after + ":" + rest for letters in ("pı", "Pı", "pİ", "Pİ") for before, after in (("", ""), (" ", "\t\xa0")) for rest in ("", " X ", "\nİx")), "pi\u0307:", "pı", "pı x:", "mcodı:", "pıı:"]


def query_result(query):
    try:
        return asb.provider_query(query)
    except KeyError:
        # D-33: a text with a Turkish i is a text with no prefix.
        return query.strip().casefold(), "all"


tables["queries"] = [[query, query_result(query)] for query in [*QUERIES, *TURKISH, *many(lambda: pick(["cx", "CL", "pi", "Mcode", "oc", "zz", ""]) + pick(["", " ", "\t"]) + pick([":", ""]) + words(5))]]


def sortable(row):
    """A row whose times Python can compare"""
    for key, fallback in (("updatedAtMs", 0), ("pinIndex", 0)):
        if type(row.get(key, 0)) not in (int, float):
            row[key] = fallback
    return row


board_rows = []
for _ in range(3 * COUNT):
    dashboard = {"threads": [sortable(session(f"{pick('abcdefgh')}{pick(['', '1', 'é', '😀'])}")) for _ in range(RANDOM.randrange(25))],
                 "providers": [{key: value for key, value in {"id": pick(["codex", "codex-2", "claude", "opencode"]), "provider": pick(["codex", "claude-desktop-code", "opencode", "antigravity", "grok", "", None]), "label": pick(["Codex", "Work", "", None]), "color": pick(["#8296b4", "", None])}.items() if chance(93)} for _ in range(RANDOM.randrange(5))]}
    if chance(3):
        dashboard = {}
    model = asb.filter_profiles(dashboard)
    keys = [profile["key"] for machine_model in model for app in machine_model["apps"] for profile in app["profiles"]]
    chosen = dict(query=pick(QUERIES) if chance(40) else "", app=pick(["codex", "opencode"]) if chance(15) else "all", state=sorted(RANDOM.sample(asb.STATES, RANDOM.randrange(5))) if chance(60) else [], archived=chance(50), pending_only=chance(30), drawer_only=chance(10), profiles=sorted(RANDOM.sample(keys, min(len(keys), 2))) if chance(25) else [])
    if chance(15):
        chosen.update(state=["working"], pending_only=True)
    rows = result(asb.filtered_rows, dashboard, **{**chosen, "state": set(chosen["state"]), "profiles": set(chosen["profiles"])})
    limit, show_all = pick([0, 1, 2, 5, 100]), chance(20)
    limited = asb.limit_rows(rows["ok"], limit, show_all) if "ok" in rows else None
    more = limited[-1] if limited and limited[-1]["id"] == asb.MORE_ID else None
    chips = asb.filter_chips(chosen["pending_only"], set(chosen["state"]), set(chosen["profiles"]), model, chosen["archived"], show_all, limit)
    board_rows.append([dashboard, chosen, ids(rows["ok"]) if "ok" in rows else rows, limit, show_all, limited and ids(limited), more, model, chips])
tables["boards"] = board_rows

print("{" + ",\n".join(json.dumps(name) + ":[\n" + ",\n".join(json.dumps(row, separators=(",", ":")) for row in table) + "\n]" for name, table in tables.items()) + "}")
raised = sum(json.dumps(table).count('{"raises": ') for table in tables.values())
print(f"{sum(map(len, tables.values()))} rows in {len(tables)} tables, {raised} results with an error that the baseline does not catch", file=sys.stderr)
