#!/usr/bin/env python3
"""Makes board-text.json: the results of the baseline board for fixed and random input (always the same input).

Use: ASB_BASELINE=<folder of ASB 1.26.0> python3 make-board-text.py [<cases for each function>] > board-text.json
A larger count or another SEED gives a longer check: `ASB_BOARD_TEXT=<file> cargo test -p asb-board --test baseline text::`.
It needs the Python module `qrcode`. All texts are made up, and the only server is a fake one on 127.0.0.1."""
import ast
from datetime import datetime
import gzip
import json
import locale
import os
from pathlib import Path
import random
import socket
import struct
import subprocess
import sys
import threading
import time
from types import SimpleNamespace
from unittest.mock import patch
import zlib

SOURCE = Path(os.environ["ASB_BASELINE"], "scripts", "asb-native.py")
COUNT = int(sys.argv[1]) if sys.argv[1:] and sys.argv[1].isdigit() else 40
RANDOM = random.Random(int(os.environ.get("SEED", "20261222")))
pick, chance = RANDOM.choice, lambda part: RANDOM.random() < part
TREE = ast.parse(SOURCE.read_text("utf-8"))
# The code before the import of GTK.
SCOPE = {"__file__": str(SOURCE)}
exec(compile(ast.Module(body=TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))], type_ignores=[]), str(SOURCE), "exec"), SCOPE)
asb = SimpleNamespace(**SCOPE)
NOW = 1_797_900_000_000
calls, tables = {}, {}


def add(name, *arguments, shape=lambda value: value, call=None):
    """One case. Where the baseline raises, the Rust function gives the same error, or it only has to return when it knows no error."""
    try:
        result = shape((call or getattr(asb, name))(*arguments))
    except (KeyError, TypeError, ValueError, AttributeError, OSError, IndexError, OverflowError) as error:
        result = {"raised": f"{type(error).__name__}: {error}"}
    calls.setdefault(name, []).append([*json.loads(json.dumps(arguments)), json.loads(json.dumps(result))])


def outcome(function, *arguments):
    try:
        return [function(*arguments), None]
    except (ValueError, OSError, RuntimeError) as error:
        return [None, str(error)]


# The texts that depend on the locale, in a process of its own: Python takes the encoding of the variables at its start.
if sys.argv[1:] == ["--locale"]:
    locale.setlocale(locale.LC_ALL, "")
    folders = json.loads(sys.stdin.read())
    items = [{"dir": folder, "state": "installed"} for folder in folders]
    print(json.dumps([outcome(asb.request_json, "http://127.0.0.1:1", "/api/activity/messages", "GET")[1], outcome(asb.connector_command, "/made-up/asb", ["list"])[1], asb.claude_hook_text(items), asb.codex_hook_text(items)]))
    sys.exit()

# Days with a clock change in the zones below, a leap day, the ends of a year, and a time before 1970
DAYS = [(2026, 3, 8), (2026, 11, 1), (2026, 3, 29), (2026, 10, 25), (2026, 4, 5), (2026, 10, 4), (2018, 11, 4), (2018, 2, 18), (2024, 2, 29), (2026, 12, 31), (2027, 1, 1), (2026, 10, 26), (1969, 12, 31)]
# The rules of a time zone, also in a process of its own: glibc reads a rule with no dates in another way at a second `tzset`.
if sys.argv[1:] == ["--zone"]:
    for at in [1_541_356_847_817.6416, *range(-10 ** 12, 2 * 10 ** 12, 61_234_567_890)]:
        for name in ("format_clock", "format_day", "machine_invite_text"):
            add(name, at)
        add("message_time", at, at + 86_400_000, "7d")
        add("bucket_label", {"unit": "hour", "startsMs": [at, at + 3_600_000]}, 0)
    for year, month, day in [*DAYS, (2026, 3, 7), (2026, 3, 9), (2026, 9, 27), (2026, 1, 1), (2026, 7, 1), (1960, 4, 24), (2011, 12, 29), (2011, 12, 31)]:
        start = datetime(year, month, day).timestamp() * 1000
        for elapsed in (0, 7_200_000, 86_400_000):
            add("usage_bucket_progress", {"unit": "day", "startsMs": [start]}, start + elapsed)
    print(json.dumps(calls))
    sys.exit()


def own_process(kind, data, **variables):
    """The result of this script with these variables in its environment."""
    result = subprocess.run([sys.executable, __file__, kind], input=data, env={**os.environ, **variables}, capture_output=True, text=True, check=True)
    return json.loads(result.stdout)


FOLDERS = ["/home/jos\u00e9/.claude", "/home/jos\u00c3\u00a9/.claude", "/home/jos\u00e9", "/tmp/caf\ufffd/.claude", "/srv/a", "/" + "a" * 4096 + "/b"]
tables["locales"] = []
for name in ("C", "es_MX.UTF-8", "es_MX", "zh_TW", "ja_JP.eucjp"):
    for home in ("/home/jos\u00e9".encode(), b"/tmp/caf\xe9", b"/srv//", b"", b"/" + b"a" * 4096):
        result = own_process("--locale", json.dumps(FOLDERS), LC_ALL=name, LANGUAGE="", HOME=os.fsdecode(home))
        tables["locales"].append([name, home.hex(), FOLDERS, *result])


def many(make):
    return [make() for _ in range(COUNT)]


ODD = [None, 0, 1, -1, 2.5, True, False, "", "x", [], {}, [1], {"a": 1}]


def row(**keys):
    """An object with one of the values for each key. Some keys are missing or have a value of another type."""
    result = {}
    for key, values in keys.items():
        if not chance(.08):
            result[key] = pick(ODD) if chance(.06) else values() if callable(values) else pick(values)
    return result


def rows(make, most=4):
    return [pick(ODD) if chance(.03) else make() for _ in range(RANDOM.randrange(most + 1))]


# Phone access and AI accounts
NAMES = ["Pixel", "Made-up PC", "é😀", "a", "", "Claude connector", "Claude connector (work-1)", "Claude connector (Work)", "Claude connector (" + "x" * 32 + ")", "Claude connector (" + "x" * 33 + ")",
         "Claude connector ()", "Claude connector\n", "XClaude connector", "claude connector"]
KINDS = ["lan", "zerotier", "tailscale", "other", ""]
ADDRESSES = ["192.168.50.4", "10.147.17.4", "100.101.102.103", "", "fd00::1"]
AGES = [0, 1, 59_999, 60_000, 60_001, 3_599_999, 3_600_000, 86_399_999, 86_400_000, 86_400_001, 10 * 86_400_000, -5, -100_000]
times = lambda: NOW - pick([*AGES, RANDOM.randrange(10 ** 10)])
address = lambda: row(address=ADDRESSES, kind=KINDS, interface=["enp0s1"])
for text in ("", "abc", "abcd", "abcde", "abcd" * 16, "é😀語é😀"):
    add("group_fingerprint", text)
for _ in range(COUNT):
    add("connector_address", row(publicUrl=["https://pc.example.net", "", None], publicUrlSource=["detected", "saved", None, ""]))
    add("paired_phones", rows(lambda: row(name=NAMES, id=["1", "2"]), 6))
    add("phone_files_text", pick([row(count=[0, 1, 2, 3, 1000], bytes=[0, 512, 1023, 1024, 2 ** 20 - 1, 2 ** 20, RANDOM.randrange(10 ** 10)]), pick(ODD)]))
    add("phone_status_text", row(running=[True, False], port=[4630, 4631], listening=lambda: [address() for _ in range(RANDOM.randrange(3))], error=["", "Choose a private address."], enabled=[True, False]), shape=str.__str__)
    states = [*asb.CLAUDE_HOOK_STATES, "made-up"]
    items = rows(lambda: row(dir=["/home/made-up", "/home/made-up/.claude", "/home/made-up2", "/srv/b", "", "/home"], state=states), 7)
    for name in ("claude_hook_text", "codex_hook_text"):
        add(name, pick([items, items, items, pick(ODD)]), pick(["/home/made-up", "/home/made-up", "/"]))
    add("phone_address_rows", [address() for _ in range(RANDOM.randrange(5))], RANDOM.sample(ADDRESSES, RANDOM.randrange(4)))
    add("phone_address_note", [address() for _ in range(RANDOM.randrange(3))])
    form = lambda: [chance(.5), pick([4630, 4631]), RANDOM.sample(ADDRESSES[:3], RANDOM.randrange(4)), *(chance(.5) for _ in range(4))]
    loaded = form()
    edited = [*loaded[:2], RANDOM.sample(loaded[2], len(loaded[2])), *loaded[3:]]
    if chance(.5):
        at = RANDOM.randrange(7)
        edited[at] = form()[at]
    status = {key: value for key, value in zip(("enabled", "port", "bindAddresses", "sendText", "answer", "approve", "message"), form()) if chance(.8)}
    add("phone_form_values", pick([loaded, loaded, None]), pick([edited, edited, None]), status)
    account = row(label=["work", "é"], appName=["ChatGPT", "Claude"], title=["Work", ""], deviceMissing=[False, False, True], lastRequestAtMs=lambda: pick([0, None, times()]), requestCount=[0, 1, 3, 10 ** 6],
                  lastClient=[None, "claude-ai", ""], clientMismatch=[True, False])
    with patch.object(SCOPE["time"], "time", return_value=NOW / 1000):
        add("connector_subtitle", account, NOW, call=lambda account, _now: asb.connector_subtitle(account))
for size in [0, 1, 1023, 1024, 1535, 1536, 1537, 2560, 3584, 1024 ** 2 - 513, 1024 ** 2 - 512, 1024 ** 2 - 1, 1024 ** 2, 1024 ** 2 * 1.05, int(1024 ** 2 * 1.25), int(1024 ** 2 * 1.75), 10 ** 12, *many(lambda: RANDOM.randrange(2 ** RANDOM.randrange(1, 45)))]:
    add("phone_files_size", int(size))

# The versions of the QR code change with the length and the kind of characters.
ALPHABET = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+./:-"
LINK = "asb://pair?v=1&g=" + "ab12" * 4 + "&a=192.168.50.4:4630,10.147.17.4:4630&f=" + "0123456789abcdef" * 4 + "&c=" + "Zz9_" * 8 + "&n=Made-up%20PC"
mixed = lambda count: "".join(pick("abcdefXYZ0123456789-_=&%./:") for _ in range(count))
QR_TEXTS = ["", "a", "7", "A", "1234567", "HELLO WORLD", "0" * 19, "0" * 20, "0" * 21, "A" * 19, "A" * 20, "A" * 21, "é😀語", "12345\n", "AB\n", "0123456789" * 3 + "\n", "a\n0" * 9, "x" * 20, "x" * 21, "asb://pair?v=1", LINK, LINK.replace("pair", "join"),
            "é" * 40, "abc" + "7" * 19 + "abc", "abc" + "7" * 20 + "abc", "abc" + "A7" * 10 + "abc" + "9" * 25 + "XYZ", "9" * 25 + "A" * 25 + "a" * 25, "a" + "B" * 30 + "7" * 30 + "C" * 5, "😀" * 30,
            *(mixed(count) for count in (14, 26, 27, 42, 62, 84, 106, 107, 122, 152, 180, 213, 214, 251, 287, 331, 400, 666, 1000)), "7" * 500, ALPHABET * 9, mixed(2331), mixed(2332)]
QR_TEXTS += [mixed(RANDOM.randrange(1, 300)) for _ in range(max(0, COUNT - 40))]


def qr_result(text):
    try:
        matrix = asb.qr_matrix(text)
    except Exception as error:
        # Both errors are for a text that is too long.
        if type(error).__name__ != "DataOverflowError" and "Invalid version" not in str(error):
            raise
        return None
    bits = "".join("1" if dark else "0" for line in matrix for dark in line)
    return [len(matrix), f"{int(bits, 2):x}"]


tables["qr"] = [[text, qr_result(text)] for text in QR_TEXTS]

# Machines
VERSIONS = ["1.26.0", "1.26.0", "1.25.9", "1.9.0", "1.10.0", "01.026.0", "2.0.0-rc.1", "2.0.0", "2.0.0+b1", "2.0.0-rc.1+b-1", "1.26", "v1.26.0", "", "1.26.0\n", "1.26.0-", "1.26.0+", "٢.0.0", "1.2६.0", "1.²6.0", "1." + "9" * 30 + ".0",
            "1.26.0-é", "1.26.0-a..b", "-1.0.0", "1.26.0 "]
BUILDS = ["", "a" * 40, "a" * 40, "dd6bd05" + "0" * 33, "é😀" * 5, None]
member = lambda: row(isSelf=[False, False, False, True], online=[True, True, False], lastOkAtMs=lambda: pick([0, times()]), machineId=["0123456789abcdef", "abc", "é😀" * 6], addresses=lambda: [address() for _ in range(RANDOM.randrange(3))],
                     asbVersion=VERSIONS, asbBuild=BUILDS, asbBuildAtMs=[0, 1000, 2000, 2000.5], canUpdate=[True, True, False], name=NAMES,
                     update=lambda: pick([None, {}, {"state": "idle"}, {"state": "running", "error": ""}, {"state": "failed", "error": "Made-up failure."}, {"state": "failed"}]))
for _ in range(COUNT * 3):
    one, own, group = member(), member(), [member() for _ in range(RANDOM.randrange(4))]
    add("machine_status_text", one, NOW)
    # The first items of a list are no text for the user.
    add("machine_member_subtitle", {key: value for key, value in one.items() if key != "machineId" or not isinstance(value, list)}, NOW)
    add("machine_addresses_text", one)
    add("machine_asb_relation", one, own)
    add("machine_updating", one)
    add("machine_asb_line", one, own)
    add("machine_outdated", one, own, group, pick([None, None, {}, {"apps": []}, {"apps": [{"state": pick(["update", "current"])}, {}]}]))
    add("machine_can_update", one, own, group)
for version in VERSIONS:
    for other in VERSIONS:
        add("machine_asb_relation", {"asbVersion": version}, {"asbVersion": other})
for _ in range(COUNT):
    add("machine_phones_text", [{"name": pick(NAMES)} for _ in range(RANDOM.randrange(4))])
    add("machines_view", row(networkEnabled=[True, False], groupId=["", "abc", None], members=lambda: [row(isSelf=[True, False], name=NAMES) for _ in range(RANDOM.randrange(4))]))
for names in ([], ["A"], ["A", "B"], ["A", "B", "é"], ["", ""]):
    if names:
        add("machine_names_text", names)
    for removed in ("", "Made-up PC"):
        add("machine_confirm_body", names, removed)
KEYS = {"v": "1", "g": "0" * 16, "a": "192.168.50.4:4630", "p": "key", "f": "0123456789abcdef" * 4, "c": "code", "n": "made-up"}
JOIN = "asb://join?" + "&".join(f"{key}={value}" for key, value in KEYS.items())
CHANGES = [("", ""), ("n=made-up", "n=Made.up_1"), ("n=made-up", "n=" + "a" * 32), ("n=made-up", "n=" + "a" * 33), ("n=made-up", "n=-a"), ("n=made-up", "n=%6dade"), ("n=made-up", "n=a%0a"), ("n=made-up", "n="), ("n=made-up", "n"), ("n=made-up", "n=a=b"),
           ("&n=made-up", ""), ("v=1", "v=2"), ("v=1", "v=%31"), ("v=1", "v=1&v=1"), ("v=1", "%76=1"), ("v=1", "v=1&x=1"), ("v=1", "v=1&"), ("0123", "0123%"), ("f=0", "f=%30"), ("f=0", "f=A"), ("f=01", "f=1"), ("f=0", "f=٠"), ("a=192", "a=%zz%C3%A9%ff%"),
           ("asb://", "ASB://"), ("asb://", " \n\u2003asb://"), ("made-up", "made-up \n"), ("join?", "pair?"), ("n=made-up", "n=%C3%A9"), ("made", "m%"), ("made", "m%4"), ("made", "m%4é"), ("c=code", "c=a+b%2Bc")]
for old, new in CHANGES:
    add("join_link_summary", JOIN.replace(old, new, 1))
for text in ("", "asb://join?", "asb://join?v", "https://example.test"):
    add("join_link_summary", text)

# Activity
INFINITE, NAN = float("inf"), float("nan")
for value in [0, 1, 999, 1000, -1000, 2 ** 53, 2 ** 63, 2 ** 64, .5, 1.5, 1234.5, 1234567.0, 999_999_999_999_999.9, 1e15, 1e16, 1.5e16, 1e300, 5e-324, 1e-5, .0001, INFINITE, NAN, *many(lambda: RANDOM.randrange(-10 ** 12, 10 ** 12)), *many(lambda: RANDOM.random() * 10 ** RANDOM.randrange(-6, 20))]:
    add("format_count", value)
for value in [None, 0, .005, .015, .074, 2.675, 2148.62, 999.995, 999_999.995, 1e15, -.001, -1234.5, 1.7e308, INFINITE, -INFINITE, NAN, *many(lambda: RANDOM.random() * 10 ** RANDOM.randrange(9))]:
    add("format_cost", value)
for value in [0, .5, 1.5, 999, 999.4, 999.5, 999.99, 1000, 1049, 1050, 1050.5, 412_350, 949_999, 999_949, 999_950, 999_999, 10 ** 6, 1_050_000, 999_949_999, 999_950_000, 10 ** 9, 1_945_000_000, 1_004_999_999, 1_005_000_000, 10 ** 12, 10 ** 15, -5, -.3, -2.5, -10 ** 20, 1.7e308, -1.7e308, INFINITE, -INFINITE, NAN,
              *many(lambda: RANDOM.randrange(10 ** RANDOM.randrange(1, 14)))]:
    add("format_tokens", value)
for value in [0, .384, 1, .0005, .00049, .1235, 1 / 3, -.0001, 1.7e306, 1.7e307, INFINITE, -INFINITE, NAN, *many(RANDOM.random)]:
    add("format_share", value)
for state in ("local", "online", "offline", "x", "", None, 5):
    add("machine_state_text", {"state": state})
color = lambda: pick(["#000000", "#ffffff", "#030303", "#242424", "#f6f5f4", "#0f0f0f", *("#" + RANDOM.randbytes(3).hex() for _ in range(6))])
for _ in range(COUNT * 2):
    add("activity_palette", {key: color() for key in ("background", "text", "accent", "muted", "divider")})
    add("selected_option_color", color(), color(), pick([1.7, 1.3, 3, 25]))

axis_labels = lambda buckets, centers, width, step, character, ends, gap: asb.usage_axis_labels(buckets, centers, width, step, lambda text: character * len(text), ends, gap)
axis_shape = lambda labels: [[index, text, float(left)] for index, text, left in labels]
ZONES = ["UTC", "America/New_York", "CET-1CEST,M3.5.0,M10.5.0/3", "<-03>3", "Asia/Kolkata", "Australia/Lord_Howe", "America/Sao_Paulo"]
tables["zones"] = {}
for zone in ZONES:
    os.environ["TZ"] = zone
    time.tzset()
    normal, calls = calls, {}

    def moment():
        year, month, day = pick(DAYS)
        at = datetime(year, month, day, RANDOM.randrange(24), RANDOM.randrange(60), RANDOM.randrange(60)).timestamp() * 1000
        return pick([int(at), int(at) + RANDOM.randrange(1000), at + RANDOM.random() * 1000, int(datetime(year, month, day).timestamp() * 1000), int(datetime(year, month, day).timestamp() * 1000) - 1])

    def starts(unit, count):
        """The starts of the buckets, as the engine makes them: the last one has the time in it."""
        # The C library knows no clock change before 1970 for a zone that is only a rule.
        at = datetime.fromtimestamp(max(moment() / 1000, 100_000_000))
        if unit == "hour":
            last = int(at.replace(minute=0, second=0, microsecond=0).timestamp() * 1000)
            return [last - index * 3_600_000 for index in reversed(range(count))]
        if unit == "month":
            months = [(at.year * 12 + at.month - 1 - index) for index in reversed(range(count))]
            return [int(datetime(month // 12, month % 12 + 1, 1).timestamp() * 1000) for month in months]
        noon = at.replace(hour=12, minute=0, second=0, microsecond=0)
        days = 7 if unit == "week" else 1
        back = noon.weekday() if unit == "week" else 0
        return [int(datetime.fromordinal(noon.toordinal() - back - index * days).timestamp() * 1000) for index in reversed(range(count))]

    for _ in range(COUNT):
        at, now = moment(), moment()
        near = at + RANDOM.randrange(9 * 86_400_000)
        for name in ("format_clock", "format_day", "machine_invite_text"):
            add(name, at)
        for end in (now, near):
            add("day_line", at, end)
            add("message_time", at, end, pick(["24h", "7d", "30d"]))
        add("machine_last_report", pick([{"state": "offline", "lastReportAtMs": at}, {"state": "online", "lastReportAtMs": at}, {"state": "offline", "lastReportAtMs": None}, {"state": "offline"}]))
    # The first and the last ms that `datetime.fromtimestamp` takes, and times that no clock has
    def takes(ms):
        try:
            return bool(datetime.fromtimestamp(ms / 1000))
        except ValueError:
            return False

    ends = []
    # `good` ends as the last ms that it takes.
    for good, bad in ((0, -10 ** 14), (0, 10 ** 15)):
        while abs(good - bad) > 1:
            middle = (good + bad) // 2
            good, bad = (middle, bad) if takes(middle) else (good, middle)
        ends += [good, bad, good - 1, good + 1, good - .4, good + .4, good - .0004, good + .0004]
    far = [*ends, 8_640_000_000_000_000, 8_640_000_000_000_001, 2 ** 53, 10 ** 18, -10 ** 18, 9_300_000_000_000_000_000, 2 ** 63 - 1, -2 ** 63, 67_768_036_191_694_799_000 - 86_400_000, 67_768_036_191_694_799_000 + 86_400_000, -67_768_040_609_723_038_000 - 86_400_000, 10 ** 21, 1e22, -1e22, 1e300, -1e300, 1.7e308, INFINITE, -INFINITE, NAN]
    far += [sign * RANDOM.randrange(10 ** RANDOM.randrange(15, 19)) for sign in (1, -1) for _ in range(20)]
    # Each month of a year whose rest of 400 years is before the rules of today
    far += [8_419_465_284_702_620 + month * 30 * 86_400_000 for month in range(12)]
    for at in far:
        for name in ("format_clock", "format_day"):
            add(name, at)
        add("machine_invite_text", at)
    # The first and the last good time, the bad ones beside them, and two others
    for at in [ends[0], ends[1], ends[8], ends[9], 1e300, NAN] if zone in ZONES[:3] else []:
        for first, last in ((at, NOW), (NOW, at), (at, at)):
            add("day_line", first, last)
            for period in ("24h", "7d"):
                add("message_time", first, last, period)
        add("machine_last_report", {"state": "offline", "lastReportAtMs": at})
        for unit in ("hour", "day", "week", "month"):
            for buckets in ({"unit": unit, "startsMs": [at], "firstMs": NOW}, {"unit": unit, "startsMs": [at, NOW], "firstMs": at}, {"unit": unit, "startsMs": [NOW, at], "firstMs": at}):
                add("usage_partial_first", buckets)
                add("usage_first_label", buckets)
                for now in (NOW, at):
                    add("usage_bucket_progress", buckets, now)
                add("bucket_label", buckets, 0)
                for only_first in (False, True):
                    centers = [300, 600][:len(buckets["startsMs"])]
                    add("usage_axis_labels", buckets, centers, 600, 1, 7, only_first, 16, call=axis_labels, shape=axis_shape)
    # The last day and the last month of the calendar have no next one.
    for year, month, day in ((9999, 12, 31), (9999, 12, 30), (9999, 12, 1), (9999, 11, 30), (1, 1, 3)):
        start = int((datetime(year, month, day) - datetime(1970, 1, 1)).total_seconds())
        start = (start - time.localtime(start).tm_gmtoff) * 1000
        for unit in ("hour", "day", "week", "month"):
            add("usage_bucket_progress", {"unit": unit, "startsMs": [start]}, start + 7_200_000)
    for _ in range(COUNT * 2):
        unit = pick(["hour", "day", "week", "month"])
        count = pick([0, 1, 2, 3, RANDOM.randrange(4, 14), 24, 30])
        buckets = {"unit": unit, "startsMs": starts(unit, count)}
        if chance(.6):
            buckets["firstMs"] = pick([None, buckets["startsMs"][0] + RANDOM.randrange(12 * 86_400_000) if count else NOW, buckets["startsMs"][0] if count else None])
        add("usage_partial_first", buckets)
        if buckets.get("firstMs") is not None:
            add("usage_first_label", buckets)
        unit_ms = {"hour": 3_600_000, "day": 86_400_000, "week": 7 * 86_400_000, "month": 31 * 86_400_000}[unit]
        add("usage_bucket_progress", buckets, pick([None, *((buckets["startsMs"][-1] if count else NOW) + part for part in (0, -1, 59_999, 60_000, unit_ms - 1, unit_ms, RANDOM.randrange(unit_ms), RANDOM.random() * unit_ms))]))
        for index in {0, 1, count - 2, count - 1} & set(range(count)):
            add("bucket_label", buckets, index)
        if count:
            width = pick([120, 300, 420.5, 600, 900])
            centers = [48 + index * (width - 48) / (count - 1) for index in range(count)] if count > 1 else [(48 + width) / 2]
            character = pick([7, 6.5, 12])
            add("usage_axis_labels", buckets, centers, width, RANDOM.randrange(1, 9), character, chance(.5), pick([16, 20.8]),
                call=axis_labels, shape=axis_shape)
    tables["zones"][zone], calls = calls, normal
# Rules that the C library and Node.js read in another way, a rule with dates for the south, and zones with a clock change at midnight or a missing day
RULES = ["CET-1CEST", "NZST-12NZDT", "MSK-3MSD", "BRT3BRST", "EST5EDT4", "EST5EDT5", "UTC0UTC", ":CET-1CEST", "EST5EDT,", "EST5EDT,M3.2.0", "EST5EDT ", "Made/Up", "NZST-12NZDT,M9.5.0,M4.1.0/3", "GMT0BST,J88/1,J300/2", "America/Havana", "Pacific/Apia"]
for zone in RULES:
    tables["zones"][zone] = own_process("--zone", "", TZ=zone)
os.environ["TZ"] = "UTC"
time.tzset()

# Chat
PARTS = ["a", "B", " ", "  ", "\n", "\t", "\x07", "\x7f", "\x85", "\u2003", "é", "😀", "\x1f", "\r"]
words = lambda most, parts=PARTS: "".join(pick(parts) for _ in range(RANDOM.randrange(most + 1)))
for _ in range(COUNT * 2):
    add("clean_other", words(8))
    items = [row(question=["Q"], multiSelect=[True, False], allowOther=[True, False]) for _ in range(RANDOM.randrange(1, 4))]
    chosen = [RANDOM.sample(["A", "B", "é"], pick([0, 1, 1, 1, 2])) for _ in items]
    add("question_answers", {"questions": items}, chosen, [pick(["", "", "", words(4)]) for _ in items])
for code in ("0", "400", "404", "409", "429", "500", "503", "", "x"):
    for detail in ("", *asb.HOOK_CLOSED_TEXTS, asb.REPLACED_REQUEST, "Route is not available.", "Made-up: text"):
        for next_step in (False, True):
            add("answer_outcome", f"{code}:{detail}", next_step)
add("answer_outcome", None, False)
add("answer_outcome", "409", False)
for approval in ({}, {"kind": "plan"}, {"kind": "tool"}, {"kind": "tool", "allowLabel": ""}, {"allowLabel": "Always allow"}, {"kind": "plan", "allowLabel": "x"}, {"kind": None, "allowLabel": None}):
    add("approval_labels", approval)
for limit in (4000, 12_000, 500, 1, 15):
    for count in {0, limit * 9 // 10 - 1, limit * 9 // 10, limit - 1, limit, limit + 1, limit * 3}:
        if count >= 0:
            add("draft_notes", count, limit)


def turn():
    made = row(role=["assistant", "user", "peer", "tool"], text=["a", "b"], fromPhone=[False, False, True])
    # For Python 0 is False.
    return {key: value for key, value in made.items() if key != "fromPhone" or type(value) is not int}


for _ in range(COUNT * 3):
    chat = [item for item in (turn() for _ in range(RANDOM.randrange(12))) if "role" in item]
    at = RANDOM.randrange(len(chat) + 1)
    later = chat[at:] + [item for item in (turn() for _ in range(RANDOM.randrange(3))) if "role" in item]
    add("chat_moved", chat, later)
    add("chat_new_reply", chat, later)
    add("chat_entries", chat)
    add("chat_run_label", [row(role=["tool"], state=["done", "failed", "stopped"], more=[0, 1, 3, None]) for _ in range(RANDOM.randrange(1, 5))], shape=lambda text: (int(text.split()[0]), text)[1])
    add("chat_mine", turn(), shape=bool)
    add("chat_body", row(role=["peer"], fromPhone=[True, False], text=["[Sent from the owner's phone (Pixel) through ASB.]\nHello\nthere", "[Sent from the owner's phone", "First\nSecond", "", "[sent from the owner's phone]\nx"]), shape=str.__str__)


for more in (2 ** 53 - 1, -2 ** 53, 1000):
    for count in (0, 1, 12):
        add("chat_run_label", [{"role": "tool"}] * count + [{"role": "tool", "state": "failed", "more": more}] * 3)
for more in ([1.5], [.5, .5], [2, 1.5], [2 ** 63, 2 ** 63], [2 ** 100] * 2, [NAN], [True, 2]):
    add("chat_run_label", [{"role": "tool", "more": item} for item in more])


def fitted(size, count, tools, cursor, more):
    """The case as its sizes, and the result as the length of the older turns that stay at the end."""
    prefix = [turn for index in range(size) for turn in [{"role": "assistant", "text": str(index)}] + [{"role": "tool", "text": str(index)}] * tools]
    latest = [turn for _ in range(count) for turn in [{"role": "user"}] + [{"role": "tool"}] * tools]
    kept, cursor, more = asb.fit_chat_history(prefix, latest, cursor, more)
    assert kept == prefix[len(prefix) - len(kept):]
    return [len(kept), cursor, more]


for size, count in ((0, 299), (0, 300), (0, 301), (5, 294), (5, 295), (5, 296), (5, 299), (5, 300), (5, 301), (40, 280), (299, 1), (300, 1)):
    for tools in (False, True):
        for cursor, more in ((None, False), ("c", False), ("", True)):
            add("fit_chat_history", size, count, tools, cursor, more, call=fitted)
display = lambda token: SimpleNamespace(__gtype__=SimpleNamespace(name="GdkWaylandDisplay"), get_app_launch_context=lambda: SimpleNamespace(get_startup_notify_id=lambda *_: token))
for token in (None, "", "asb_1a2B-3c4D:5e6F", 'a"\\b', "has space", "x" * 256, "x" * 257, "x\n", "\n", "x" * 256 + "\n", "x\n\n", "bad\x07", "é", "!", "~", "\x7f"):
    for via in (None, "", "cli", "é"):
        add("activation_body", token, via, call=lambda token, via: asb.activation_body(display(token), via), shape=lambda body: body and body.decode())

# Markdown. A span has byte places in Rust.
PIECES = ["*", "**", "***", "_", "__", "~~", "~", "`", "``", "[", "](", ")", "![", "<", ">", "\\", "a", "b", "é", "😀", " ", "x y", "https://example.test", ":", "mailto:", "(", "]", "!", "1", ".", "\n", "\t", "\u2003", "\\*", "\\\\", "a:b", "#", "|"]


def inline(text):
    plain, spans = asb.md_inline(text)
    place = lambda index: len(plain[:index].encode())
    return [plain, [[place(start), place(end), sorted(kinds), href] for start, end, kinds, href in spans]]


INLINE = ["", "**bold** *it* _it_ ~~gone~~ ***both*** __strong__", "snake_case_name a__b__c `` x", "` a ` `**no**` \\*lit\\*", "*" * 300, "<" * 300 + ">", "`  `", "` `", "` a`", "`a ` b`", "** a**", "****", "**a", "*a**", "**a*", "_a_b", "_a_", "é_a_", "_a_é", "a_b_", "²_a_",
          "[a](b \u2003c)", "[a]( )", "[a]()", "[](x)", "[a](b", "[a]b)", "![a](b)", "![a](b", "![](x)", "![*a*](b)c", "[![a](b)](c)", "[*a* **b**](c)", "<a:b>", "<é:b>", "<1a:b>", "<a+.-1:b>", "<a:>", "<:a>", "<a b:c>", "<a:b c>", "<a:<b>", "<a:b\tc>", "<²:a>", "<a²:a>",
          "*a _b ~~c **d ***e __f *g* f__ e*** d** c~~ b_ a*", "\\", "\\\\", "\\a", "\\😀", "a\\\n", *("*" + "".join(f"{marker}a{marker[::-1]}" for marker in ("**", "_", "~~")) + "*",),
          # The nesting of styles stops after 6 levels.
          *("".join(["[a", "**b", "_c", "~~d", "[e", "**f", "_g", "~~h"][:depth]) + "`x`" + "".join(["](1)", "**", "_", "~~", "](2)", "**", "_", "~~"][:depth][::-1]) for depth in range(1, 9)),
          *("[" * depth + "x" + "](y)" * depth for depth in range(1, 9)),
          *(f"<a:{'é' * (length - 2)}> <b:c>" for length in (2046, 2047, 2048, 2049)), "<" + "a" * 2100 + "<b:c>", "<" * 3 + "a" * 2046 + "<c:d>"]
for text in [*INLINE, *(words(14, PIECES) for _ in range(COUNT * 12))]:
    add("md_inline", text, call=inline)
LINES = ["", " ", "\t", "\r", "a", "a\r", "é 😀", "# a", "## a ##", "###### a", "####### a", "#a", "#", "# #", "## a#", "# a #\t#", "#\ta", "  # a", "\u2003# a", "---", "- - -", "***", "* * *", "___", "--", "-_-", "_ _\t_", "----a", "> a", ">a", ">> a", "  > a", ">", ">  a",
         "> # a", "> - a", "> ```", "- a", "-", "-a", "* a", "+ a", "  - a", "   - a", "      - a", "         - a", "\t\t- a", "\u2003\u2003- a", "- [ ] a", "- [x] a", "- [X]a", "- [X]", "- [-] a", "- [ ]\ta", "-\ta", "1. a", "1) a", "1.a", "1.", "123456789. a", "1234567890. a", "1", "٢. a", "². a", "1٢) a",
         "```", "``` py ", "````", "~~~", "~~~~ x", "``", "```a```", "  ```", "``` ", "~~~a", "| a | b |", "a | b", "|:--|--:|", "|---|", "---|---", ":-:|-", ":|:", "|", "||", "| a", "a \\| b", "a \\\\| b", "|:-:|", "| - |", "|a|b|c|", "| a \\\\ | b\\", "|---|---|---|", "| --- | :-- |", "|- -|"]


def blocks(items):
    return [[item[0], blocks(item[1])] if item[0] == "quote" else item for item in items]


BLOCKS = ["", "\n", "| a | b |\n|---|\nrow", *(">" * depth + " deep\n> x" for depth in range(1, 13)), ">" * 20 + " deep", *("| a | b |\n|---|---|\n" + line + "\nx|y" for line in LINES), *("a|b\n" + line for line in LINES), *("a\n" + line + "\nb" for line in LINES)]
for text in [*BLOCKS, *("\n".join(pick(LINES) for _ in range(RANDOM.randrange(1, 9))) for _ in range(COUNT * 12))]:
    add("md_blocks", text, shape=blocks)
for href in (None, "", "https://a", "HTTP://a", "http:/a", " https://a", "javascript:x", "http\u017f://a", "httpss://a", "https://", "mailto:a@example.test"):
    add("md_link_target", href)
for count in (0, 1, 9, 10, 11, 23, 24, 25, 40):
    for end in ("", "\n", "x"):
        code = "é\n" * count + end
        add("code_line_count", code)
        for expanded in (False, True):
            add("folded_code_text", code, expanded)
            add("code_fold_button_text", count, expanded)


def ranges(accept):
    """The first and the last code point of each run that accept takes. The surrogates are in no run."""
    result = []
    for code in range(sys.maxunicode + 1):
        if not 0xd800 <= code < 0xe000 and accept(chr(code)):
            if result and result[-1][1] == code - 1:
                result[-1][1] = code
            else:
                result.append([code, code])
    return result


tables["characters"] = {"word": ranges(asb.md_word), "decimal": ranges(str.isdecimal), "schemeStart": ranges(lambda char: asb.md_autolink(char + ":x")), "scheme": ranges(lambda char: asb.md_autolink("a" + char + ":x"))}

# The line of the launcher and the follow helper
URLS = ["http://127.0.0.1:4629", "http://127.0.0.1:4629/", "http://127.0.0.1:4629//", "HTTP://127.0.0.1:1", "https://127.0.0.1:1", "http://localhost:1", "http://127.0.0.1", "http://127.0.0.1:", "http://127.0.0.1:0", "http://127.0.0.1:00080", "http://127.0.0.1:65535", "http://127.0.0.1:65536",
        "http://127.0.0.1:x", "http://127.0.0.1:-1", "http://127.0.0.1:٢", "http://127.0.0.1:1/a", "http://127.0.0.1:1?a", "http://127.0.0.1:1?", "http://127.0.0.1:1#", "http://127.0.0.1:1#a", "http://127.0.0.1:1/?#", "http://u@127.0.0.1:1", "http://@127.0.0.1:1", "http://:@127.0.0.1:1", "http://:p@127.0.0.1:1",
        "http://a@b@127.0.0.1:1", "", "127.0.0.1:1", "http:127.0.0.1:1", "http:/127.0.0.1:1", "//127.0.0.1:1", "http://127.0.0.1:1:2", "http://127.0.0.1:" + "9" * 30, " http://127.0.0.1:1", "http://127.0.0.1:1 ", "ht\ntp://127.0.0.1:1", "http://127.0.0.2:1", "http://127.0.0.1.:1", "file:///a"]


line = lambda **keys: json.dumps({"url": URLS[0], "token": "ab" * 8, **keys})
LINES = [*(line(url=url) for url in URLS), line(pid=4242, node="/opt/asb"), *(line(pid=pid) for pid in (0, -3, 1.5, 1.0, "4242", True, None, [])), *(line(node=node) for node in ("", 7, None, ["/opt/asb"])), line(token=7), line(token=None), line(token=""), line(url=None), "", "x", "[]", "null", "{}",
         line() + "\n", " " + line(), line() + "x"]
tables["launcher_address"] = [[text, *outcome(asb.launcher_address, text)] for text in LINES]
line = lambda **keys: json.dumps({"state": "moved", "url": URLS[0], "token": "ab" * 8, "pid": 7, **keys}).encode()
OUTPUTS = [b'{"state":"alive"}\n', b'{"state":"quit"}', b'{"state":"other"}', b'{"state":["alive"]}', b"", b"x", b"[]", b"null", b"\xff", line(), line() + b"\n", *(line(url=url) for url in URLS), *(line(pid=pid) for pid in (0, -1, 1.0, True, "7", None)), line(token=1), line(token=""),
           b'{"state":"quit"}' + b" " * 4080, b'{"state":"quit"}' + b" " * 4081, '{"state":"quit"}'.encode("utf-16")]
tables["follow_reply"] = [[output.hex(), *outcome(asb.follow_reply, output)] for output in OUTPUTS]
feature = lambda **keys: {"id": "panel", "name": "Panel", "state": "off", "detail": "", "page": None, "switch": True, **keys}
for reply in ({}, {"features": None}, {"features": {}}, {"features": []}, {"features": [feature(), feature()]}, {"features": [feature(), feature(id="b")]}, {"features": [1]}, {"features": [NAN]}, {"features": [10 ** 30]}, {"features": NAN}, {"features": [{key: value for key, value in feature().items() if key != "page"}]},
              *({"features": [feature(**{key: value})]} for key in ("id", "name", "state", "detail", "page", "switch") for value in [*ODD, "on", "partial", "off", "unavailable", "phone", "ai-accounts", "profiles", "machines", "On"])):
    add("features_valid", reply)

# Requests: the reply is the bytes that the fake server sends before it closes the connection. `None` is a closed connection with no reply.
def reply(status, body=b"", *headers, length=None):
    head = [f"HTTP/1.1 {status} Made-up", f"Content-Length: {len(body) if length is None else length}", *headers]
    return "\r\n".join(head).encode() + b"\r\n\r\n" + body


ALL_DONE = b'{"changed":true,"sent":true,"answered":true,"opened":true,"marked":true,"text":"\\u00e9 1.0","n":1.0}'
zipped = gzip.compress(ALL_DONE, mtime=0)
named = zipped[:3] + b"\x1e" + zipped[4:10] + struct.pack("<H", 3) + b"abc" + b"name\0" + b"comment\0" + b"\0\0" + zipped[10:]
GZIP = {"good": zipped, "two": gzip.compress(ALL_DONE[:20], mtime=0) + gzip.compress(ALL_DONE[20:], mtime=0), "zeros": zipped + b"\0" * 9, "after": zipped + b"zz", "after1": zipped + b"\x1f", "cut12": zipped[:-12], "cut3": zipped[:-3], "cut5": zipped[:-5], "crc": zipped[:-8] + b"\0" * 4 + zipped[-4:],
        "length": zipped[:-4] + b"\1\0\0\0", "none": ALL_DONE, "empty": b"", "method": zipped[:2] + b"\7" + zipped[3:], "head": zipped[:7], "names": named, "names cut": named[:14], "name cut": named[:18], "data": zipped[:10] + b"\xff" * 20, "quote": b"'\\", "quotes": b"'\"", "dictionary": b"\x1f\x8b\x08\0\0\0\0\0\0\0" + zlib.compress(ALL_DONE)}
long_error = lambda size: b'{"error":"' + b"x" * (size - 12) + b'"}'
GOOD = [reply(200, ALL_DONE), reply(200, b"{}")]
STATUSES = [reply(status, body) for status, body in ((304, b""), (400, b'{"error":"Made-up text."}'), (404, b'{"error":"Route is not available."}'), (404, b'{"error":"Not found."}'), (409, b'{"error":"This name is taken.","suggestion":"laptop-2"}'), (429, b'{"error":""}'),
                                                     (500, b'{"error":"Failed","detail":"Made-up reason."}'), (500, b"not json"), (503, b'{"error":"Not now."}'))] + [None]
MORE = [reply(200, b"[]"), reply(200, b"x"), reply(200, b""), reply(200, b'"\xff"'), reply(200, ALL_DONE.decode().encode("utf-16")), reply(200, b"\xef\xbb\xbf" + ALL_DONE), reply(200, ALL_DONE, length=500), reply(200, ALL_DONE, 'ETag: "b"'), reply(200, ALL_DONE, "ETag: \xe9".encode("latin-1").decode("latin-1")),
        reply(201, ALL_DONE), reply(204), reply(200, ALL_DONE, "Content-Encoding: br"), reply(200, ALL_DONE, "Content-Encoding: GZIP"),
        *(reply(200, data, "Content-Encoding: gzip") for data in GZIP.values()),
        b"HTTP/1.1 200 OK\r\n\r\n" + ALL_DONE, b"HTTP/1.0 200 OK\r\n\r\n" + ALL_DONE, b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n" + ALL_DONE[:8] + b"\r\n" + f"{len(ALL_DONE) - 8:x}".encode() + b"\r\n" + ALL_DONE[8:] + b"\r\n0\r\n\r\n",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\n" + ALL_DONE[:8] + b"\r\n", b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n", b"HTTP/1.1 404 No\r\nTransfer-Encoding: chunked\r\n\r\n1f\r\n" + b'{"error":"Made-up chunked."}   ' + b"\r\n0\r\n\r\n",
        b"made-up\r\n\r\n", b"HTTP/1.1 abc\r\n\r\n", b"HTTP/1.1 200", b"\r\n", reply(400, long_error(8192)), reply(400, long_error(8193)), reply(400, b'{"error":"Made-up text."}', length=99), reply(400, b'{"error":7}'), reply(400, b'["error"]'), reply(400, b'{"error":null,"detail":""}'),
        reply(409, b'{"error":"Taken.","suggestion":"-bad name"}'), reply(409, b'{"error":"Taken.","suggestion":7}'), reply(409, b'{"suggestion":"laptop-2"}'), reply(409, b'{"error":"","suggestion":"laptop-2"}'), reply(500, b'{"error":"Failed","detail":7}'), reply(500, b'{"detail":""}'),
        reply(200, b"NaN", 'ETag: "b"'), reply(200, b"-Infinity"), reply(200, b"123456789012345678901234567890"), reply(400, b"NaN"), reply(404, b"123456789012345678901234567890"),
        reply(200, ALL_DONE, "X-Made-Up: a\r\n b\r\n\t c"), reply(200, ALL_DONE, "X-Made-Up:\r\n b", 'ETag: "b"'), reply(400, b'{"error":"Made-up text."}', "X-Made-Up: a\r\n b"), reply(200, zipped, "X-Made-Up: a\r\n b", "Content-Encoding: gzip"),
        reply(500, b'{"error":"\\u00e9 \\ud83d\\ude00\\n"}'), reply(302), reply(307), reply(307, b"", "Location: /api/sources"), reply(302, b"", "Location: /api/sources"), reply(301, b"", "Location: gopher://127.0.0.1/a"), reply(500, '{"error":"é"}'.encode("latin-1"))]
ROUTES = ["/api/dashboard", "/api/dashboard?force=1", "/api/sources", "/api/sources/one/remove", "/api/sourcesx", "/api/bridge?refresh=1", "/api/bridge/install", "/api/bridgex", "/api/phone", "/api/phone/files/delete", "/api/phonex", "/api/group", "/api/group/join", "/api/groupx", "/api/service", "/api/service/x",
          "/api/palette", "/api/palette/x", "/api/agent/status?a=/open", "/api/agent", "/api/agentx/status", "/api/engine/stop", "/api/engine", "/api/activity/messages", "/api/activity/messages?period=7d", "/api/activity/usage", "/api/activity", "/api/usage/backup", "/api/usage/export", "/api/usagex",
          "/api/threads/a/open", "/api/threads/a/open?b=1", "/api/threads/a%3Ab/answer", "/api/threads/a/answer?b=1", "/api/threads/a/chat?limit=30", "/api/threads/a/message", "/api/threads/a/mark-unread", "/api/threads/a/pin", "/api/settings/unread", "/open", "/api/sources/open", "/api/sources/message"]
FULL_ROUTES = [("/api/dashboard", "GET"), ("/api/activity/usage", "GET"), ("/api/group", "POST"), ("/api/threads/a/open", "POST"), ("/api/threads/a/message", "POST"), ("/api/threads/a/chat", "GET"), ("/api/threads/a/answer", "POST"), ("/api/threads/a/pin", "POST")]
TOKEN = "ab" * 16
received = []


def serve(listener, data):
    connection, _address = listener.accept()
    with connection:
        connection.settimeout(20)
        got = b""
        while b"\r\n\r\n" not in got:
            got += connection.recv(65536)
        head, _, body = got.partition(b"\r\n\r\n")
        headers = dict(line.split(": ", 1) for line in head.decode("latin-1").split("\r\n")[1:])
        while len(body) < int(headers.get("Content-Length", 0)):
            body += connection.recv(65536)
        received.append([head.split(b"\r\n")[0].decode(), dict(sorted((name.lower(), value) for name, value in headers.items())), body.hex()])
        if data is not None:
            connection.sendall(data)


REPLIES, HEADERS = [None], []


def request(route, method, data, body=None, tag=None, token=TOKEN, headers=None):
    if data not in REPLIES:
        REPLIES.append(data)
    count = len(received)
    with socket.create_server(("127.0.0.1", 0)) as listener:
        base = "http://127.0.0.1:" + str(listener.getsockname()[1])
        # A redirect is a second request, which gets a good reply. Status 307 is no redirect for a POST.
        parts = [data, GOOD[0]] if data and b"Location: /" in data and (method == "GET" or b" 302 " in data) else [data]
        thread = threading.Thread(target=lambda: [serve(listener, part) for part in parts], daemon=True)
        thread.start()
        etag = [tag]
        with patch.dict(asb.request_json.__globals__, {"SOURCE_TOKEN": token}):
            try:
                result = [asb.request_json(base, route, method, body, etag, headers), None]
            except RuntimeError as error:
                result = [None, str(error)]
        thread.join(5)
    sent = json.loads(json.dumps(received[count:]).replace(base.removeprefix("http://"), "HOST"))
    for item in sent:
        if item[1] not in HEADERS:
            HEADERS.append(item[1])
        item[1] = HEADERS.index(item[1])
    return [route, method, body, tag, token, headers or {}, REPLIES.index(data), sent, *result, etag[0]]


requests = [request(route, method, data) for route in ROUTES for method in ("GET", "POST") for data in GOOD + STATUSES]
requests += [request(route, method, data, {"a": "é"}, '"a"') for route, method in FULL_ROUTES for data in STATUSES + MORE]
requests += [request(route, method, data, None, '"a"') for route in ("/api/dashboard", "/api/dashboard?force=1", "/api/activity/messages", "/api/activity/usage", "/api/activity/other", "/api/sources") for method in ("GET", "POST") for data in (GOOD[0], reply(304), reply(200, ALL_DONE, 'ETag: "b"'))]
requests += [request("/api/sources", "POST", GOOD[0], body, tag, token, headers) for body, tag, token, headers in (
    ({}, None, "", None), ({"b": 1, "a": [1.0, "é😀", None]}, "", TOKEN, None), ([], None, TOKEN, None), ([1], None, TOKEN, {"If-Match": '"x"'}), ({"a": 1}, None, TOKEN, {"Accept": "text/plain", "X-Made-Up": "é"}))]
requests += [request("/api/threads/a/chat?text=%C3%A9&b=c+d", "GET", GOOD[0]), request("/api/dashboard", "GET", GOOD[0], None, "\xe9"), request("/api/dashboard", "GET", GOOD[0], None, None, "")]
tables["replies"] = [data and data.hex() for data in REPLIES]
tables["headers"] = HEADERS
tables["requests"] = requests
tables["calls"] = calls
PLAIN = """PHONE_OVERLAY_NOTE PHONE_FILES_SUBTITLE MACHINE_INTRO MACHINE_ALONE MACHINE_OFF MACHINE_GROUP_LOST USAGE_OTHER_MAKER SEND_NOT_READY QUESTION_CLOSED NEXT_STEP_HELP NEXT_STEP_UNAVAILABLE REPLACED_REQUEST
ANSWER_NOT_TAKEN ANSWERED_ON_PC ACTIVITY_NO_ENGINE ACTIVITY_ENGINE_COMMAND OTHER_LIMIT NEXT_STEP_OTHER_LIMIT NOTE_LIMIT ACTIVITY_APPS USAGE_APPS ACTIVITY_MONTHS ACTIVITY_WEEKDAYS ACTIVITY_STATUSES MACHINE_HUES HOOK_CLOSED_TEXTS
ANSWER_LOCKED CLAUDE_HOOK_STATES"""
PAIRS = """PHONE_KINDS ACTIVITY_APP_LABELS ACTIVITY_APP_ICONS ACTIVITY_APP_COLORS ACTIVITY_STATUS_LABELS ACTIVITY_STATUS_COLORS ACTIVITY_STATUS_ICONS MESSAGE_PERIODS USAGE_PERIODS CHAT_APPS FEATURE_STATES"""
tables["constants"] = {**{name: getattr(asb, name) for name in PLAIN.split()}, **{name: list(dict(getattr(asb, name)).items()) for name in PAIRS.split()}}


def lines(value, depth):
    """JSON with one row on each line."""
    if isinstance(value, dict) and depth:
        return "{" + ",\n".join(json.dumps(name) + ":" + lines(item, depth - 1) for name, item in value.items()) + "}"
    if isinstance(value, list):
        return "[\n" + ",\n".join(json.dumps(item, separators=(",", ":")) for item in value) + "\n]"
    return json.dumps(value, separators=(",", ":"))


print(lines(tables, 3))
