#!/usr/bin/env python3
"""Makes board-py.json: the results of Python for fixed and random input (always the same input).

Use: TZ=America/New_York python3 make-board-py.py [<cases for each function>] > board-py.json
A larger count or another SEED gives a longer check: `ASB_BOARD_PY=<file> cargo test -p asb-board --test baseline py::`.
The locales of the table `strftime` must be installed. Made with Python 3.13; an older version has other texts for a last comma in JSON."""
import json
import locale
import math
import os
from pathlib import Path
import random
import re
import struct
import subprocess
import sys
import tempfile
import time

if not os.environ.get("TZ"):
    sys.exit("Run with TZ=<time zone>.")
COUNT = int(sys.argv[1]) if len(sys.argv) > 1 else 80
RANDOM = random.Random(int(os.environ.get("SEED", "20261222")))
pick = RANDOM.choice


def many(make):
    return [make() for _ in range(COUNT)]


def words(parts, most, separator=""):
    return separator.join(pick(parts) for _ in range(RANDOM.randrange(most + 1)))


def bits(value):
    return struct.pack(">d", value).hex()


def number():
    return pick([
        lambda: RANDOM.random(), lambda: RANDOM.uniform(-1, 1) * 10 ** RANDOM.randrange(-30, 30), lambda: RANDOM.randrange(-2000, 2000) / 2,
        lambda: RANDOM.randrange(10 ** 7) / 1000, lambda: RANDOM.randrange(4000) / 16, lambda: float(RANDOM.randrange(10 ** 18)),
        lambda: 2.0 ** RANDOM.randrange(-1074, 1024), lambda: struct.unpack(">d", RANDOM.randbytes(8))[0],
    ])()


# The font sizes and px values of the board: a size times a text scale, and a height times a zoom.
SCALED = [size * scale for size in (3, 10, 10.5, 11, 12, 13, 22) for scale in (.8, 1.0, 1.1, 1.15, 1.25, 1.3333333333333333, 1.5, 2.0)]
FLOATS = [0.0, -0.0, .5, 1.5, 2.5, -.5, -1.5, -2.5, .49999999999999994, 2.675, 1.005, .125, .375, .05, .15, .25, .35, 9.95, 999.95, 1023.5, 1e-5, 9.9999949e-5,
          9.9999951e-5, 1e-4, 123456.0, 999999.0, 999999.4, 999999.5, 1e6, 1234565.0, 1e15, 9999999999999998.0, 1e16, 1.5e16, 1e17, 1e21, 1e22, 1e23, 1e100, 1.25e-7, 5e-324, 2.0 ** -1017, 2.0 ** -77, 2.0 ** -25, 2 ** 53 + 0.0,
          9007199254740993.0, 1.7976931348623157e308, 1766400000123.0, 1766400000123.4567, 0.1 + 0.2, 100.0, 1 / 3, *SCALED, *(24 * zoom / 100 for zoom in range(80, 201, 5)),
          *(value for value in many(number) if math.isfinite(value))]
ALL_FLOATS = [*FLOATS, math.nan, math.inf, -math.inf]
numbers = [[bits(value), f"{value:g}", repr(value), f"{value:.0f}", f"{value:.1f}", f"{value:.2f}", f"{value:,.2f}"] for value in ALL_FLOATS]
rounds = [[bits(value), str(round(value)) if abs(value) < 2 ** 63 else None, bits(round(value, 3)) if abs(value) < 1e300 else None] for value in FLOATS]

DIVISIONS = [(1.0, .1), (-1.0, .1), (7.0, 2.0), (-7.0, 2.0), (7.0, -2.0), (-7.0, -2.0), (0.0, 3.0), (-.5, 60000.0), (6.0, 3.0), (-6.0, 3.0), (.3, .1), (8.0, 8.0), (7.999999999999999, 8.0),
             (-6.0, -3.0), (6.0, -3.0), (0.0, -3.0), (-0.0, 3.0), (-0.0, -3.0), (-360.0, 360.0), (-1e-20, 360.0), (1e-20, -360.0),
             *((number(), number()) for _ in range(COUNT)), *((RANDOM.uniform(-5000, 5000), pick([8.0, 12.0, 22.0, 252.0, .1, 60000.0])) for _ in range(COUNT))]
divisions = [[bits(a), bits(b), bits(a // b), bits(a % b)] for a, b in DIVISIONS if math.isfinite(a) and math.isfinite(b) and b and abs(a / b) < 1e300]
INTEGERS = [(7, 2), (-7, 2), (0, 5), (-1, 60000), (-60000, 60000), (-60001, 60000), *((RANDOM.randrange(-10 ** 6, 10 ** 6), RANDOM.randrange(1, 5000)) for _ in range(COUNT))]
integers = [[a, b, a // b, a % b] for a, b in INTEGERS]
groups = [[str(n), f"{n:,}"] for n in [0, 1, 12, 999, 1000, 1001, 99_999, 100_000, 999_999, 1_000_000, -1, -999, -1000, -100_000, 2 ** 63 - 1, -2 ** 63,
                                  *(RANDOM.randrange(-10 ** pick([3, 6, 9, 18]), 10 ** pick([3, 6, 9, 18])) for _ in range(COUNT))]]

PARTS = ["a", "B", "Zz", " ", "  ", "\n", "\t", "\r", "\x0b", "\x1c", "\x1f", "\x00", "\x7f", "\x85", "\xa0", "\u1680", "\u2003", "\u2028", "\u3000", "\ufeff", "\u200b", "\u200d", "\xad",
         "\u0295", "\U0001171e", "ß", "ẞ", "İ", "ı", "Σ", "ς", "σ", "ŉ", "ΰ", "ᾳ", "Ꭰ", "ꭰ", "ᏸ", "é", "e\u0301", "\u0301", "語", "😀", "👨\u200d👩", "'", '"', "\\", "/", "~", "7", "\ue000", "\U0010ffff"]
TEXTS = ["", " ", "plain", "aΣʕb", "ʕΣ", "aΣ\U0001171eb", "Straße", "STRASSE", "ὈΔΥΣΣΕΎΣ", "ΑΣ", "ΑΣ Β", "working", "WORKING", "hello World", "7up", "İstanbul", "it's", 'say "x"', "it's \"x\"", "\u0301a", "a\x1cb\xa0c\ufeffd",
         "😀" * 3, "x" * 84, "x" * 85, "x" * 86, "é" * 86, *many(lambda: words(PARTS, 14))]
texts = [[text, len(text), text.strip(), text.lstrip(), text.rstrip(), text.split(), " ".join(text.split()), text.casefold(), text.lower(), repr(text), json.dumps(text)] for text in TEXTS]
cuts = [[text, count, text[:count]] for text in TEXTS for count in sorted({0, 1, max(0, len(text) - 1), len(text), len(text) + 1, RANDOM.randrange(16)})]
STATES = ["", "working", "done", "WAITING", "needs input", "x", "é", "éCOLE", "ΟΔΟΣ", "Σ", "İX", "ñu", "語", "😀A", "1st Try", "\u0301A", "a\ua7cb", "a\u1c89", "a\ua7dc", "a\U00010d50", "\ua7cbA", "\u1c89Σ", "aΣ\ua7cbB", "aΣ\u200dB", "aΣ\u200d\ua7cbΣ", "ΑΣ Β", "not-installed", "background", "highlight", "ŉX", "ΰΑ", "ßBc", "ǄBc", "ﬁBc", "აბ", "ᲐᲑ", "ᾳΣ", "ʕΣ", "aΣʕb", "aΣ\U0001171eb", "aΣ\U0001171e", "İΣ\U0001171eʕ"]
capitals = [[text, text.capitalize()] for text in STATES]
orders = [[(items := [words(["a", "b", "B", "é", "\uffee", "😀", "語", " "], 4) for _ in range(8)]), sorted(items), sorted(items, key=len), sorted(items, key=len, reverse=True)] for _ in range(20)]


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


characters = {"space": ranges(str.isspace), "printable": ranges(str.isprintable),
              **{name: [[ord(char), change(char)] for char in map(chr, range(sys.maxunicode + 1)) if change(char) != char]
                 for name, change in (("casefold", str.casefold), ("capitalize", str.capitalize), ("lower", str.lower))},
              # The characters that do not end the word before them, and those that are the letter of a word before a sigma.
              "afterSigma": ranges(lambda char: ("aΣ" + char + "b").lower()[1] == "σ"), "beforeSigma": ranges(lambda char: (char + "Σ").lower()[-1] == "ς")}


def clean(value):
    """The value with U+FFFD for each lone surrogate."""
    if isinstance(value, dict):
        return {clean(key): clean(item) for key, item in value.items()}
    if isinstance(value, list):
        return [clean(item) for item in value]
    return re.sub("[\ud800-\udfff]", "\ufffd", value) if isinstance(value, str) else value


def json_row(source):
    """The error; the texts of the value with U+FFFD; and the texts of the exact value."""
    try:
        exact = json.loads(source)
    except ValueError as error:
        return [str(error), None, None]
    value = clean(exact)
    return [None, [json.dumps(value), json.dumps(value, separators=(",", ":")), str(value), bool(value)], [json.dumps(exact), json.dumps(exact, separators=(",", ":"))]]


def random_value(depth):
    return pick([number, lambda: RANDOM.randrange(-10 ** 6, 10 ** 6), lambda: words(PARTS, 5), lambda: None, lambda: RANDOM.random() < .5,
                 lambda: [random_value(depth - 1) for _ in range(RANDOM.randrange(4))] if depth else [],
                 lambda: {pick(["a", "b", "2", "1", "", "é", "😀"]): random_value(depth - 1) for _ in range(RANDOM.randrange(4))} if depth else {}])()


# Two records of one hour and app, whose models are the halves of one emoji.
USAGE_EXPORT = json.dumps({"format": "asb-usage-export", "version": 1, "exportedAtMs": 1766400000000, "machines": [{"machineId": "0" * 16, "name": "PC", "records": [
    [1766397600000, "codex", "m\ud83d", 1, 2, 3, 4], [1766397600000, "codex", "m\ude00", 5, 0, 0, 1]]}]})
JSON_TEXTS = [
    "", " ", "null", "true", "false", "0", "-0", "0.0", "-0.0", "1.0", "1", "1e0", "1E5", "1e+5", "1e-7", "1e16", "100000000000000000000", "-9223372036854775808", "-9223372036854775809", "9223372036854775808",
    "18446744073709551615", "18446744073709551616", "1e400", "-1e400", "1e-400", "01", "1.", ".5", "-", "+1", "-a", "1e", "1e+", "1.e5", "1.5e", "NaN", "Infinity", "-Infinity", "-Inf", "nan", "nul", "None",
    "[]", "{}", "[[]]", '[{}]', "[0]", '{"a":0}', '""', '"a"', '" "', "[1,]", "[1, ]", "[1,\n]", '{"a":1,}', '{"a":1 , }', "[,]", "{,}", "[1 2]", '{"a" 1}', '{"a":}', '{"a"}', "{1:2}", "{'a':1}", "{", "[", "[1",
    "[1,", '{"a":1', '{"a":1,', '{"a":', '{"a"', '{"', '"', '"a', '"a\\', '"\\x"', '"\\', '"\\u12"', '"\\u123', '"\\u1234', '"\\u1234"', '"\\u+123"', '"\\u12é4"', '"\\ud83d\\ude00"', '"\\ud83d"', '"\\ude00"', '"\\ud83dx"',
    '"\\ud83d\\u0041"', '"\\ud83d\\ud83d\\ude00"', '"\\ud83d\\u12"', '"\\ud83d\\ude00', '"\t"', '"a\nb"', '"\x7f\x85"', '"\\u0000\\u001f\\u007f\\b\\f\\n\\r\\t\\/\\\\\\""', "\ufeff1", "\ufeff", "1 x", "1\n\nx", "[1]\n é x", '"é😀" x',
    "\xa01", "\x0b1", " \t\r\n1 ", '{"b":1,"2":2,"1":3,"a":4}', '{"a":1,"b":2,"a":3}', '{"version": 1, "columnWidth": 240, "copyKind": "absolute"}', '{"mode": "custom", "colors": {"background": "#101010"}}',
    '[{"\\ufdd0number":"a b"}]', '{"\ufdd0number":"1"}', '{"\\ufdd0number":"1","\\ufdd0number\\ufdd0":"2","\\ufdd0number\\ufdd0\\ufdd0":[3]}', '{"\\ufdd0number\\ufdd0":"NaN"}', '{"\\ufdd0numbers":"1"}',
    '{"\\ufdd0number":NaN,"\\ud83d":1}', '{"\\ufdd0number\\ud83d":"1"}',
    '{"\\ud83d":1,"\\ude00":2}', '{"\\ud83d":1,"\\ud83d":2,"\\ufffd":3}', '"\\uD83Dd83d\\udfff\\ud800"', '"\\ufdd0"', '"\ufdd0"', '"\ufdd0d83d\\ufdd0d83d\\ud83dd83d"', '"\ufdd0é" x', '["\ufdd0",\n"\ufdd0é" x',
    '"\\ud83d\\uZ"', "[NaN, Infinity, -Infinity, 1e999, -1e999]", '{"a":NaN}', '{"n":100000000000000000001}', "[100000000000000000001, -100000000000000000001, 1e20]", "[NaN]x", "-" + "7" * 4300, "7" * 4301, "-" + "7" * 4301,
    USAGE_EXPORT, '{\n  "a": [1, 2,\n  é]\n}', '{\n "a": 1\n "b": 2}',
    *many(lambda: json.dumps(random_value(3), ensure_ascii=RANDOM.random() < .5, indent=pick([None, None, 1]))),
    *many(lambda: words(["{", "}", "[", "]", ",", ":", '"a"', "1", "-", "0", ".5", "e3", "true", "null", " ", "\n", '"\\u0041"', "é", '"'], 8)),
]
# A valid text with one character removed, doubled, or changed.
for _ in range(COUNT):
    base = json.dumps(random_value(3), indent=pick([None, 1]))
    at = RANDOM.randrange(len(base))
    JSON_TEXTS.append(base[:at] + pick(["", base[at] * 2, ",", "\\", "é", "\n"]) + base[at + 1:])
json_texts = [[text, *json_row(text)] for text in JSON_TEXTS]

SAMPLE = '{"a": "é😀", "b": [1, 2.0]}'
JSON_BYTES = [b"", b"1", b"\x00", b"1\x00", b"\x001", b"\x00\x00", b"12", b"123", b"1\x00\x00", b"\xef\xbb\xbf", b"\xef\xbb\xbf\xef\xbb\xbf1", b"\xff", b'"\xff"', b'"\xc3"', b'"\xed\xa0\xbd\xed\xb8\x80"', b'"\xed\xa0"', b"\xff\xfe", b"\xfe\xff",
              *(SAMPLE.encode(name) for name in ("utf-8", "utf-8-sig", "utf-16", "utf-16-le", "utf-16-be", "utf-32", "utf-32-le", "utf-32-be")),
              "\ufeff[1]".encode("utf-16-be"), "\ufeff[1]".encode("utf-32-be"), SAMPLE.encode("utf-16-le")[:-1], SAMPLE.encode("utf-32-le")[:-2], '"\ud83d"'.encode("utf-16-le", "surrogatepass"),
              '"\ud83d"'.encode("utf-32-le", "surrogatepass"), b'"\x00\x00\x00\x00\x00\x11\x00"\x00\x00\x00', b"[1, NaN, Infinity]",
              b'"\\\xed\xa0\xbd"', b'"\xed\xa0\xbd\\ude00"', b'{"\xed\xa0\xbd\xed\xb8\x80":1,"\xf0\x9f\x98\x80":2}', b'["\xed\xaf\xbf\xed\xbf\xbf", "\xed\xa0\x80"]', "\"\ufdd0d83d\"".encode(), "\"\ufdd0d83d\ud83d\"".encode("utf-16-be", "surrogatepass"),
              "\"\ufdd0\ude00\"".encode("utf-32-be", "surrogatepass"), b'\xed\xa0\xbd', USAGE_EXPORT.encode(), json.dumps(json.loads(USAGE_EXPORT), ensure_ascii=False).encode("utf-8", "surrogatepass")]
# Short texts of the bytes that select a charset or are bad in one.
JSON_BYTES += [bytes(RANDOM.choice(b"\0\0\x001\"\xd8\xdc\xff\xfe\x10\xef\xbb\xbf\xed\xa0\xc3\xf0\x9f") for _ in range(RANDOM.randrange(1, 11))) for _ in range(3 * COUNT)]
JSON_BYTES += [mark + data for mark in (b"\xef\xbb\xbf", b"\xff\xfe", b"\xfe\xff", b"\xff\xfe\0\0", b"\0\0\xfe\xff") for data in (b"\xff", b'"\xc3', b"1\0\xd8", b"\0\0\0\x31\0", b"\0\0\x11\0\0\x11\0\0", b"\0\xd8\x31", b"\xd8\0\0")]
json_bytes = [[data.hex(), *json_row(data)] for data in JSON_BYTES]


def deep_row(*parts):
    """The parts of a text with their counts, and the error. The limit is the one of Python 3.13. Near it, Python also fails while it makes the
    error for a bad text, so a bad text has other counts."""
    try:
        json.loads("".join(text * count for text, count in parts))
    except (ValueError, RecursionError) as error:
        return [parts, str(error)]
    return [parts, None]


# The first object counts too: 9,997 more are the limit. A generator has a smaller one, so these are lists.
DEEP_COUNTS = [998, 999, 1000, 1001, 1500, 4998, 4999, 9000, 9998, 20000]
json_deep = [deep_row(['{"error":"text","x":', 1], [start, count], [middle, 1], [end, count], ["}", 1])
             for start, middle, end in (("[", "", "]"), ('{"a":', "1", "}"), ('[ 1 , {"b" : ', "[]", "\n} ]")) for count in [*DEEP_COUNTS, 9996, 9997]]
json_deep += [deep_row(['{"error":"text","x":', 1], [start, count], [middle, 1], [end, count + more], ["}", 1])
              for start, middle, end, more in (("[", "1", "]", -1), ("[", "1 2", "]", 0), ("[", "1", ",]", 0), ('{"a":', "", "}", 0), ('{"a":1,', "", "}", 0)) for count in DEEP_COUNTS]


def read_row(data):
    with tempfile.TemporaryDirectory() as folder:
        path = Path(folder, "text")
        path.write_bytes(data)
        try:
            return [data.hex(), path.read_text(encoding="utf-8"), None]
        except UnicodeDecodeError as error:
            return [data.hex(), None, str(error)]


BYTES = [b"", b"a\r\nb\rc\n\r\n\r", b"\xef\xbb\xbf{}", "é😀".encode(), b"a\xff", b"a\x80b", b"\xc0\x80", b"\xc1", b"\xc3", b"\xc3(", b"\xe0\x80\x80", b"\xe2\x82", b"\xe2\x82(", b"\xe2(", b"\xed\xa0\x80", b"\xf0\x9f\x98", b"\xf0\x9f\x98(",
         b"\xf0\x9f(", b"\xf0(", b"\xf0\x80\x80\x80", b"\xf4\x90\x80\x80", b"\xf5\x80", b"x" * 9000 + b"\xe2\x82", *many(lambda: b"".join(pick([b"a", b"\r", b"\n", b"\xc3", b"\xa9", b"\xe2", b"\x82", b"\xac", b"\xf0", b"\x9f", b"\xed"]) for _ in range(6)))]
read_texts = [read_row(data) for data in BYTES]

# Midnight, noon, both clock changes of 2026 in New York, each weekday and month, a time before 1970, and parts of a second.
TIMES = [0, -1, -86_400_001, 1_772_953_199_999, 1_772_953_200_000, 1_793_512_799_999, 1_793_512_800_000, 1_798_779_599_999, 1_798_779_600_000, 1_766_379_600_000, 1_766_422_800_000,
         *(1_766_400_000_123 + day * 86_400_000 + day * 3_700_000 for day in range(7)), *(1_766_400_000_000 + month * 2_629_800_000 for month in range(12))]
FORMATS = ["%p", "%I:%M %p", "%H:%M", "%A ", "%A", "%B", "%Y-%m-%d", "%Y-%m-%d %H:%M", "asb-usage-%Y-%m-%d.json"]
strftimes = []
for name in ("C", "C.UTF-8", "en_US.UTF-8", "de_DE.UTF-8", "es_ES.UTF-8", "ja_JP.UTF-8", "ru_RU.UTF-8", "ar_EG.UTF-8", "zh_CN.gbk", "de_DE@euro"):
    locale.setlocale(locale.LC_ALL, name)
    for ms in TIMES:
        at = time.localtime(ms / 1000)
        strftimes.append([name, [at.tm_year, at.tm_mon - 1, at.tm_mday, (at.tm_wday + 1) % 7, at.tm_hour, at.tm_min, at.tm_sec], [[text, time.strftime(text, at)] for text in FORMATS]])

tables = {"numbers": numbers, "rounds": rounds, "divisions": divisions, "integers": integers, "groups": groups, "texts": texts, "cuts": cuts, "capitals": capitals, "orders": orders,
          "characters": characters, "json": json_texts, "jsonBytes": json_bytes, "jsonDeep": json_deep, "readText": read_texts, "strftime": strftimes}
print("{" + ",\n".join(
    json.dumps(name) + ":" + ("[\n" + ",\n".join(json.dumps(row, separators=(",", ":")) for row in table) + "\n]" if isinstance(table, list) else json.dumps(table, separators=(",", ":")))
    for name, table in tables.items()) + "}")
