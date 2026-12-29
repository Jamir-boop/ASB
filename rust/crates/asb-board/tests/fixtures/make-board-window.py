#!/usr/bin/env python3
"""Makes board-window.json: the CSS of the baseline board window for fixed palettes (always the same input), and `controls`: what its keys, wheel, order
hold, and filters do (fixed seeds).

Use: ASB_BASELINE=<folder of ASB 1.26.0> python3 make-board-window.py > board-window.json
It has no GTK: the class of the window runs with the values that GTK gives it. `texts` has the first 16 digits of the SHA-256 of the main text and of the
badge text of each case (`body_hash` of asb-core), and `full` has some texts. The view of the board (Compact or Comfortable) has no part in the text; both card heights are in it."""
import ast
import copy
import hashlib
import json
import os
import random
from pathlib import Path
from types import SimpleNamespace

SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
TREE = ast.parse(SOURCE.read_text())
# The code before the import of GTK, and the class of the window.
NODES = TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))]
WINDOW = copy.deepcopy(next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "SwitchboardWindow"))
WINDOW.bases = []
SCOPE = {"__file__": str(SOURCE)}
exec(compile(ast.Module(body=[*NODES, WINDOW], type_ignores=[]), str(SOURCE), "exec"), SCOPE)

KEYS = SCOPE["THEME_KEYS"]
CUSTOM = [dict(zip(KEYS, colors)) for colors in (
    ("#171c22", "#edf2f7", "#79aee8", "#aab6c2", "#34404c"),
    ("#10141c", "#e8eaee", "#7cc4ff", "#9aa4b2", "#232a36"),
    ("#000000", "#ffffff", "#ffd866", "#8c8c8c", "#030303"),
    ("#2E3440", "#ECEFF4", "#88C0D0", "#C8D0DC", "#4C566A"),
    ("#1a0f14", "#ffeef4", "#ff9ec4", "#c79aac", "#5c3a48"),
    ("#3a3a3a", "#ffffff", "#ffffff", "#ffffff", "#ffffff"))]
# (colors, popover surface, popover text): Adwaita light and dark, high contrast, a theme like Colloid, and a text with less than 4.5:1
NATIVE = [(dict(zip(KEYS, colors)), surface, text) for colors, surface, text in (
    (("#fafafb", "#333338", "#0461be", "#5f5f63", "#d9d9da"), "#ffffff", "#333338"),
    (("#222226", "#ffffff", "#78aeed", "#c8c8c8", "#4b4b4e"), "#36363a", "#ffffff"),
    (("#000000", "#ffffff", "#ffffff", "#ffffff", "#ffffff"), "#000000", "#ffffff"),
    (("#2c2c2c", "#dfdfdf", "#5b9bf8", "#b4b4b4", "#484848"), "#3c3c3c", "#dfdfdf"),
    (("#808080", "#9a9a9a", "#a0a0a0", "#909090", "#858585"), "#888888", "#9c9c9c"))]
BADGES = ("#D97757", "#10a37f", "#abcdef", "#d97757")


def digest(text):
    return hashlib.sha256(text.encode()).hexdigest()[:16]


def style(colors, native, zoom, scale, caption, heights, pocket):
    window = object.__new__(SCOPE["SwitchboardWindow"])
    main, badge = [], []
    window.css = SimpleNamespace(load_from_string=main.append)
    window.badge_css = SimpleNamespace(load_from_string=badge.append)
    window.badge_colors, window.row_cache = {}, {}
    window.text_scale, window.board_zoom, window.hover_colors = scale, zoom, None
    window.card_heights, window.pocket_bottom = heights, pocket
    window.caption_px = lambda: caption
    window.add_css_class = window.remove_css_class = lambda _name: None
    window.active_filter_chips = lambda: ()
    if native:
        window.native_colors = lambda: native[0]
        window.popover_colors = lambda: native[1:]
    window.set_palette(colors)
    names = [window.badge_class(color) for color in BADGES]
    assert len(main) == 1
    return main[0], badge[-1], names, window.profile_surfaces, window.chat_code_background


texts, full = [], []
for index, palette in enumerate([*CUSTOM, *NATIVE]):
    custom = index < len(CUSTOM)
    for zoom in (80, 100, 125, 200):
        for scale in (1.0, 1.25, 1.5):
            # A theme size in px, one in points (px at 96 dpi), and a window with no probe
            for caption in (10.66, 9 * 96 * scale / 72, None):
                heights, pocket = ((26, 40), 2) if caption else ((36, 57), 5)
                main, badge, names, surfaces, code = style(palette if custom else None, None if custom else palette, zoom, scale, caption, heights, pocket)
                case = {"colors": palette if custom else palette[0], "popover": None if custom else palette[1:], "zoom": zoom, "scale": scale,
                        "caption": caption, "heights": heights, "pocket": pocket}
                texts.append({**case, "main": digest(main), "badge": digest(badge),
                              "names": names, "surfaces": surfaces, "code": code})
                if scale == 1.0 and caption == 10.66 and (index, zoom) in ((0, 100), (0, 125), (2, 80), (6, 100), (7, 125), (10, 100)):
                    full.append({"case": len(texts) - 1, "main": main, "badge": badge})


# The controls

SHIFT, LOCK, CONTROL, ALT, SUPER, HYPER, META = MODIFIERS = 1, 2, 4, 8, 1 << 26, 1 << 27, 1 << 28
WINDOW_CLASS = SCOPE["SwitchboardWindow"]
WINDOW_CLASS.closed = False
WHEEL, SURFACE = "wheel", "surface"
SCOPE.update(
    GLib=SimpleNamespace(timeout_add=lambda *_args: 1, source_remove=lambda _source: None),
    Gdk=SimpleNamespace(KEY_Control_L=0xffe3, KEY_Control_R=0xffe4, ModifierType=SimpleNamespace(SHIFT_MASK=SHIFT, CONTROL_MASK=CONTROL, HYPER_MASK=HYPER),
                        ScrollUnit=SimpleNamespace(WHEEL=WHEEL)), SHORTCUT_MASK=CONTROL | ALT | SUPER | META)
NOTHING = lambda *_args, **_kwargs: None


def key_letter(key, modifiers):
    """1 to 9 opens a card, + - 0 zooms, H starts the hold of the numbers, h is a Control key that does not, c is another key with Control, . is no work"""
    window, done = object.__new__(WINDOW_CLASS), []
    window.numbers_blocked = window.zoom_keys_blocked = lambda: False
    window.open_number = lambda number: done.append(str(number))
    window.hide_numbers = lambda: done.append("c")
    window.set_board_zoom = lambda zoom: done.append({100: "0", 110: "+", 90: "-"}[zoom])
    taken = window.number_key_pressed(key, modifiers)
    if key in (0xffe3, 0xffe4):
        assert taken is False and not done
        return "H" if window.number_hold else "h"
    assert taken is (None if done in ([], ["c"]) else True)
    return done[-1] if done else "."


KEY_CODES = [*range(0x20, 0x7f), *range(0xff08, 0xff1c), *range(0xff50, 0xff59), *range(0xffaa, 0xffbf), *range(0xffe1, 0xffef), 0xffff]
SETS = [sum(modifier for index, modifier in enumerate(MODIFIERS) if number >> index & 1) for number in range(1 << len(MODIFIERS))]
keys = [[key, "".join(key_letter(key, modifiers) for modifiers in SETS)] for key in KEY_CODES]


def wheel_case(chosen):
    """The numbers before a wheel event, and what the event does"""
    window, done = object.__new__(WINDOW_CLASS), []
    lower, page = 0.0, chosen.choice((620.0, 300.5, 900.0))
    upper = page + chosen.choice((0.0, -50.0, 40.0, chosen.uniform(0, 4000), 1512.0))
    end = max(lower, upper - page)
    current = chosen.choice((lower, end, chosen.uniform(lower, end), max(lower, end - .3)))
    has_spring, unit = chosen.random() < .8, chosen.choice((WHEEL, WHEEL, WHEEL, SURFACE))
    delta = chosen.choice((1, -1, .5, -.5, 3, -40, chosen.uniform(-5, 5)))
    step = chosen.choice((10.0, 32.0, 62.0))
    running = None
    if chosen.random() < .5:
        running = chosen.choice((lower, end, chosen.uniform(lower, end))), chosen.choice((1, -1, .5))
    velocity = chosen.choice((0.0, chosen.uniform(-20_000, 20_000), chosen.uniform(-200, 200)))
    window.scroll_target, window.scroll_direction = running or (None, 0)
    window.hide_numbers = window.dismiss_no_open_toast = NOTHING
    window.zoom_wheel = lambda *_args: False
    window.cancel_scroll = lambda: done.append(["stop"])
    window.get_settings = lambda: SimpleNamespace(get_property=lambda _name: has_spring)
    adjustment = SimpleNamespace(get_step_increment=lambda: step, get_lower=lambda: lower, get_upper=lambda: upper, get_page_size=lambda: page,
                                 get_value=lambda: current, set_value=lambda value: done.append(["jump", value]))
    window.scroll = SimpleNamespace(get_hadjustment=lambda: adjustment)
    window.scroll_animation = SimpleNamespace(
        get_velocity=lambda: velocity, pause=NOTHING, reset=NOTHING, play=NOTHING, set_value_from=NOTHING, set_value_to=NOTHING,
        set_initial_velocity=lambda value: done.append(["speed", value]), set_epsilon=lambda value: done.append(["end", value]))
    assert window.scroll_horizontal(SimpleNamespace(get_unit=lambda: unit), 0, delta)
    if window.scroll_target is not None and window.scroll_target != (running or (None,))[0]:
        done.append(["glide", window.scroll_target])
    return {"range": [lower, max(lower, upper - page), current], "distance": max(32, step) if unit == WHEEL else 1, "delta": delta, "running": running,
            "spring": has_spring and unit == WHEEL, "velocity": velocity if running else 0, "done": done}


def hold_case(chosen):
    """Some lists, one after the other: the order that the columns show"""
    window = object.__new__(WINDOW_CLASS)
    window.order_pointer_inside, window.order_pointer_at, window.column_parts = True, 1, ()
    steps, threads = [], [{"id": f"s{index}", "pending": False} for index in range(8)]
    more = SCOPE["MORE_ID"]
    inputs, pins = 0, []
    for number in range(6):
        change = chosen.random()
        if change < .5:
            chosen.shuffle(threads)
        elif change < .7:
            threads = [{**row, "title": f"change {number}"} for row in threads if chosen.random() < .7]
        elif change < .8:
            threads = threads + [dict(chosen.choice(threads), title="twice")] if threads else [{"id": f"new{number}"}]
        if chosen.random() < .15:
            inputs += 1
        if chosen.random() < .4:
            pins = chosen.sample([row["id"] for row in threads], min(len(threads), chosen.randint(0, 3)))
        rows = [row for row in threads if chosen.random() < .9] + ([{"id": more, "count": number}] if chosen.random() < .4 else [])
        height = chosen.choice((2, 3))
        parts = [rows[start:start + height] for start in range(0, len(rows), height)] or [[]]
        window.dashboard, order_now = {"threads": threads}, chosen.random() < .1
        shown = window.hold_board_parts(rows, parts, inputs, pins, order_now)
        steps.append({"threads": list(threads), "rows": rows, "parts": [len(part) for part in parts], "inputs": inputs, "pins": pins, "now": order_now,
                      "pending": window.order_pending, "shown": shown})
        window.column_parts = shown
    return steps


COLORS = ("#8296b4", "", "red", "#d97757")


def filter_case(chosen):
    """The clicks in the Filters popover and on the chips, with the filters and the checks after each one"""
    window = object.__new__(WINDOW_CLASS)
    machines = [("", "")] + chosen.sample([("m1", "Laptop"), ("m2", "Studio"), ("m3", "")], chosen.randint(0, 3))

    def new_list():
        threads, providers = [], []
        for provider in chosen.sample(("codex", "claude-desktop-code", "opencode", "strange"), chosen.randint(1, 4)):
            providers += [{"id": provider + suffix, "provider": provider, "label": provider.title() + suffix, "color": chosen.choice(COLORS)}
                          for suffix in ("", "-two") if not suffix or chosen.random() < .5]
        for machine, name in machines[1:]:
            for index in range(chosen.randint(0, 4)):
                provider = chosen.choice(("codex", "claude-desktop-code", "opencode"))
                threads.append({"id": f"{machine}{index}", "remote": True, "machineId": machine, "machineName": name, "provider": provider,
                                "sourceId": chosen.choice((provider, "work", "home:2")), "sourceLabel": chosen.choice(("", "Work", "A name with more than 18 letters")),
                                "sourceColor": chosen.choice(COLORS)})
        return {"providers": providers, "threads": threads}
    dashboard = new_list()
    window.filter_model = SCOPE["filter_profiles"](dashboard)
    window.states, window.profiles, window.folded_machines = set(), set(), {"gone"} if chosen.random() < .3 else set()
    drawer = SimpleNamespace(is_on=False)
    window.drawer_only = SimpleNamespace(get_active=lambda: drawer.is_on, set_active=lambda is_on: setattr(drawer, "is_on", is_on))
    window.resetting_view = False
    changes = []
    window.filter_changed = lambda: changes.append(1)
    window.get_focus, window.sync_filters_popover_checks, window.show_filter_machine, window.filter_chip_widgets = NOTHING, NOTHING, NOTHING, {}
    window.layout_path, window.column_width, window.view, window.card_limit, window.show_all_cards = None, 240, "compact", 100, False
    SCOPE["write_layout"] = NOTHING
    first = dashboard
    actions = ["pending", *(f"state:{state}" for state in SCOPE["STATES"])]
    for machine in window.filter_model:
        for app in machine["apps"]:
            actions += [f"app:{machine['machine']}:{app['provider']}", *(f"profile:{profile['key']}" for profile in app["profiles"])]
    steps = []
    for number in range(10):
        if number == 6:
            dashboard = new_list()
            model = SCOPE["filter_profiles"](dashboard)
            window.filter_model = model
            window.profiles &= {profile["key"] for machine in model for app in machine["apps"] for profile in app["profiles"]}
        del changes[:]
        kind, action, is_on = chosen.choice(("row", "row", "row", "chip", "only", "fold", "archive")), chosen.choice(actions), chosen.random() < .6
        if kind == "row":
            window.filter_row_toggled(SimpleNamespace(get_active=lambda: is_on), action)
        elif kind == "archive":
            window.filter_switch_toggled(SimpleNamespace(get_active=lambda: is_on), None, "archive")
        elif kind == "chip":
            action = chosen.choice((action, "archive"))
            window.clear_filter_chip(None, action)
        elif kind == "only":
            action = chosen.choice([key for key in actions if key.startswith("profile:")])
            window.filter_only_clicked(None, action.split(":", 1)[1])
        else:
            action = chosen.choice(machines)[0]
            window.filter_machine_clicked(SimpleNamespace(asb_machine=action))
        checks = {}
        window.set_row_check = lambda row, checked, mixed=False: checks.__setitem__(row, [checked, mixed])
        window.filter_popover_rows = {name: name for name in actions}
        window.filter_machine_heads, window.update_filters_pill = [], NOTHING
        WINDOW_CLASS.sync_filters_popover_checks(window)
        steps.append({"list": 0 if number < 6 else 1, "kind": kind, "action": action, "on": is_on, "changed": bool(changes), "pending": window.pending,
                      "archived": window.archived, "states": sorted(window.states), "profiles": sorted(window.profiles), "folded": sorted(window.folded_machines),
                      "checks": "".join("m" if mixed else str(int(checked)) for checked, mixed in checks.values()),
                      "chips": [[key, window.ellipsize_chip(title)] for key, title, _detail, _color in window.active_filter_chips()]})
    return {"lists": [first, dashboard], "actions": actions, "steps": steps}


growth_window = object.__new__(WINDOW_CLASS)
growth_window.text_scale, growths = 1.25, []
for title, small in ((0, 0), (3, 2), (4, 3), (7, 6), (13, 11), (-1, 0)):
    growth_window.line_growth = {13: title, 11: small}.__getitem__
    growths.append([title, small, growth_window.measure_card_heights()])
growth_window.text_scale = 1
growths.append([0, 0, growth_window.measure_card_heights()])
random_wheel, random_hold, random_filters = random.Random(1), random.Random(2), random.Random(3)
controls = {"modifiers": SETS, "keys": keys, "wheel": [wheel_case(random_wheel) for _ in range(2000)], "hold": [hold_case(random_hold) for _ in range(120)],
            "filters": [filter_case(random_filters) for _ in range(120)], "growth": growths,
            "chips": [[title, WINDOW_CLASS.ellipsize_chip(title)] for title in ("", "a" * 18, "a" * 19, "é" * 18, "🙂" * 19, "a b" * 9, "x" * 16 + " yz")]}
print(json.dumps({"badges": BADGES, "texts": texts, "full": full, "controls": controls}, ensure_ascii=False, separators=(",", ":")))
