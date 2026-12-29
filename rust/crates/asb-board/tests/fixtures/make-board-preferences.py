#!/usr/bin/env python3
"""Makes board-preferences.json: the texts of the public address of Preferences > AI accounts, and the start folder and the chosen path of the file
chooser of Preferences > Profiles, from the baseline.

Use: ASB_BASELINE=<folder of ASB 1.26.0> python3 make-board-preferences.py > board-preferences.json
It has no GTK: only the code before the import of GTK, the three functions, and `AppSourcesEditor.choose_path` with a made-up chooser run. The scenes of `make-board-preferences-scenes.py` have the other rules."""
import ast
import json
import os
import random
import tempfile
from pathlib import Path
from types import SimpleNamespace

SOURCE = Path(os.environ["ASB_BASELINE"]) / "scripts" / "asb-native.py"
TREE = ast.parse(SOURCE.read_text())
NODES = TREE.body[:next(index for index, node in enumerate(TREE.body) if isinstance(node, ast.Try))]
NODES += [node for node in TREE.body if isinstance(node, ast.FunctionDef) and node.name.startswith("tunnel_")]
EDITOR = next(node for node in TREE.body if isinstance(node, ast.ClassDef) and node.name == "AppSourcesEditor")
NODES += [node for node in EDITOR.body if isinstance(node, ast.FunctionDef) and node.name == "choose_path"]
SCOPE = {"__file__": str(SOURCE)}
exec(compile(ast.Module(body=NODES, type_ignores=[]), str(SOURCE), "exec"), SCOPE)


def result(name, *values):
    """`None` for an error that the page shows as a reply that is not valid."""
    try:
        return SCOPE[name](*values)
    except (KeyError, TypeError, ValueError):
        return None


def choose(text, is_folder, chosen=None):
    """The start folder, the text in the entry after the choice of the path `chosen`, and the message of the dialog."""
    folders, texts, messages, replies = [], [], [], []

    def set_text(path):
        # As PyGObject does it
        path.encode()
        texts.append(path)

    chooser = SimpleNamespace(set_initial_folder=folders.append, select_folder=lambda *args: replies.append(args[2]), open=lambda *args: replies.append(args[2]),
                              select_folder_finish=lambda path: SimpleNamespace(get_path=lambda: path), open_finish=lambda path: SimpleNamespace(get_path=lambda: path))
    SCOPE["Gtk"] = SimpleNamespace(FileDialog=lambda title: chooser)
    SCOPE["Gio"] = SimpleNamespace(File=SimpleNamespace(new_for_path=lambda path: path))
    SCOPE["GLib"] = SimpleNamespace(Error=ZeroDivisionError)
    nothing = lambda *_args, **_values: None
    editor = SimpleNamespace(closed=False, loading=False, choosing=False, update_controls=nothing, form_changed=nothing, flush_refresh=nothing, preferences=None,
                             owner=SimpleNamespace(closed=False), cancellable=SimpleNamespace(is_cancelled=lambda: False),
                             show_message=lambda text, dialog: messages.append(text))
    SCOPE["choose_path"](editor, SimpleNamespace(get_text=lambda: text, set_text=set_text), is_folder, "")
    if chosen is not None:
        replies[0](chooser, chosen)
    return (folders or [None])[0], (texts or [None])[0], (messages or [None])[0]


def byte_text(path):
    """One character for each byte, because a path that is not UTF-8 has no JSON text."""
    return os.fsencode(path).decode("latin-1")


def start_folders():
    """The folders of the test `the_start_folder_of_the_file_chooser_matches_the_baseline`"""
    texts = ["", "  ", "~", " ~/ ", "~/d", "~/d/x", "~/f", "~/f/x", "~/none/x", "~/usr", "~/usr/x", "~/./d/.", "~nobody-here", "~nobody-here/x", "~root",
             "/", "//", "///", "//usr", "///usr", "//usr/x", "/usr/", ".", "./x", "..", "../x", "x", "x/..", "none/x", "\u3000~\u3000",
             "<root>/h", "<root>/h/../h/d", "<root>/h/d/..", "<root>/é/x", "<root>/loop", "<root>/loop/x", "<root>/link", "<root>/link/x",
             "<root>/closed", "<root>/closed/", "<root>/closed/.", "<root>/closed/x", "<root>//closed//x/", "<root>/closed/x/y", "<root>/closed/it's",
             "/" + "a" * 255, "/" + "a" * 256, f"/{'a' * 255}/x", f"/{'a' * 256}/x", "/a" * 2047 + "/", "/a" * 2047 + "a", "/a" * 2048, "/a" * 2049]
    homes = [b"<root>/h", b"<root>/h//", b"", b"/", b"//", b"~x", b"h", b"<root>/none", b"<root>/h\xe9", b"<root>/closed\xe9", b"//usr"]
    with tempfile.TemporaryDirectory() as root:
        root = os.fsencode(root)
        for folder in (b"h/d", b"h\xe9/d", b"closed", b"closed\xe9"):
            os.makedirs(os.path.join(root, folder))
        for folder in (b"h", b"h\xe9"):
            open(os.path.join(root, folder, b"f"), "w").close()
        os.symlink("loop", os.path.join(root, b"loop"))
        os.symlink("h/d", os.path.join(root, b"link"))
        closed = [os.path.join(root, folder) for folder in (b"closed", b"closed\xe9")]
        for folder in closed:
            os.chmod(folder, 0)
        for home in homes:
            os.environ["HOME"] = os.fsdecode(home.replace(b"<root>", root))
            for text in texts:
                # Only the first home for a text that does not use it
                if home != homes[0] and text.strip()[:1] not in ("", "~"):
                    continue
                for is_folder in (True, False):
                    folder = error = None
                    try:
                        folder = choose(text.replace("<root>", os.fsdecode(root)), is_folder)[0]
                    except (OSError, RuntimeError) as raised:
                        error = f"{type(raised).__name__}: {raised}".replace(os.fsdecode(root), "<root>")
                    yield home.decode("latin-1"), text, is_folder, folder and byte_text(folder).replace(os.fsdecode(root), "<root>"), error
        for folder in closed:
            os.chmod(folder, 0o700)


CHOSEN = [b"/example/x", "/é/🦀".encode(), b"/example/caf\xe9/x", b"\xff", "/🦀/é".encode() + b"\xe9\xe8/\xe7", b"/a\xed\xa0\x80", b"/\xf0\x9f\xa6", b"/\xe2\x82b\x80",
          "/\ufffd".encode() + b"\x80", b"/\xc0\xaf", b"/\xf5\x80\x80\x80"]
ORIGINS = ["https://pc.example.net", "https://pc.example.net:8443", "https://a", "https://a:1", "https://a.b-c.d", "https://127.0.0.1:4631",
           "http://pc.example.net", "https://", "https://pc.example.net/mcp", "https://pc.example.net?x", "https://user@pc.example.net",
           "https://pc.example.net:", "https://pc.example.net:0", "https://pc.example.net:-1", "https://pc.example.net:1a", "https://é.net",
           "https://a:١", "https://a\n", "https://a b", " https://a", "HTTPS://a", "", None, 5, True, [], {}]
STATES = [({"platform": "linux", "funnel": "off"}, 4631), ({"platform": "linux", "funnel": "on", "publicUrl": "https://pc.example.net:8443"}, 4678),
          ({"platform": "unsupported"}, 4645), ({"platform": "unsupported", "funnel": "on"}, 0), ({"platform": "unsupported"}, None),
          ({"platform": "windows", "funnel": "off"}, None), ({"platform": None, "funnel": None}, 1), ({"funnel": "off"}, 4631), ({"platform": "linux"}, 4631),
          ({"platform": "linux", "funnel": "on", "publicUrl": "http://a"}, 1), ({"platform": "linux", "funnel": "on"}, 1), ({}, 1)]
PLANS = [{"text": "Install.", "commands": [["pkexec", "apt-get", "update"], ["pkexec", "apt-get", "install", "tailscale"]]},
         {"text": "", "commands": []}, {"text": "One", "commands": [["a"], []]}, {"text": 5, "commands": []}, {"text": None, "commands": []}, {"commands": [["a"]]},
         {"text": "x"}, {"text": "x", "commands": [5]}, {"text": "x", "commands": [["a", 5]]}, {"text": "x", "commands": 5}, {}]
chance = random.Random("preferences")
origins = {}
while len(origins) < 2000:
    text = list(chance.choice(ORIGINS[:6]))
    for _number in range(chance.randrange(4)):
        place = chance.randrange(len(text) + 1)
        text[place:place + chance.randrange(2)] = chance.choice(["a", "Z", "0", "9", ".", "-", ":", "/", "_", " ", "\n", "é", ""])
    origins["".join(text)] = None
print(json.dumps({
    "origins": [[origin, result("tunnel_origin", {"publicUrl": origin})] for origin in [*ORIGINS, *origins]],
    "states": [[reply, port, result("tunnel_state", reply, port)] for reply, port in STATES],
    "plans": [[reply, result("tunnel_plan", reply)] for reply in PLANS],
    "folders": list(start_folders()),
    "chosen": [[path.decode("latin-1"), *choose("/", True, os.fsdecode(path))[1:]] for path in CHOSEN],
}, ensure_ascii=False, separators=(",", ":")))
