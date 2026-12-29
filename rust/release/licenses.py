"""The licenses of the crates in the ASB programs, for the end of THIRD_PARTY_NOTICES.md.

licenses.py           writes that part again, after a change of rust/Cargo.lock
licenses.py --check   ends with 1 when it is old, or when a crate has no known license or no license text"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).parents[2]
NOTICES = ROOT / "THIRD_PARTY_NOTICES.md"
HEADING = "## Rust crates\n"
PROGRAMS = ["asb", "asb-board", "asb-tray"]
TARGETS = [
    "x86_64-unknown-linux-gnu",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "x86_64-pc-windows-gnu",
    "x86_64-apple-darwin",
    "aarch64-apple-darwin",
]
# Read a license before you add it here: ASB must be able to follow it with a text in this file.
KNOWN = {"Apache-2.0", "BSD-2-Clause", "BSD-3-Clause", "CDLA-Permissive-2.0", "ISC", "MIT", "Unicode-3.0", "Zlib"}
# Of a choice ASB takes the first one here. Apache-2.0 needs its text only once.
CHOICE = ["Apache-2.0", "MIT"]
# The texts of a license that ASB did not choose. Another file of a crate that takes Apache-2.0 has a notice of its own.
PLAIN = re.compile(r"(LICENSE[-_](APACHE|MIT|ISC|BSD|ZLIB|UNICODE).*|LICENSE|COPYING|UNLICENSE|COPYRIGHT)(\.TXT)?", re.I)
APACHE_END = "END OF TERMS AND CONDITIONS"
# The GPL-2.0 of zstd is a choice beside its BSD license.
NOT_TAKEN = {"zstd/COPYING"}

# The code in the programs that is no crate.
OTHER_CODE = """\
The programs also have this code, which is no crate:

- The standard library of Rust (https://github.com/rust-lang/rust), Copyright (c) The Rust Project Contributors, under Apache-2.0. Its parts of LLVM are under Apache-2.0 with the LLVM exception.
- SQLite (https://sqlite.org), in the public domain, and the IANA time zone database, in the public domain.
- In the programs for Windows: the start code of mingw-w64 (https://www.mingw-w64.org), in the public domain, and of GCC, under GPL-3.0 with the GCC Runtime Library Exception.
- In the static programs for Linux: musl (https://musl.libc.org), under MIT.

### musl

```text
Copyright (c) 2005-2020 Rich Felker, et al.

Permission is hereby granted, free of charge, to any person obtaining
a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```
"""


def cargo(*arguments):
    command = [os.environ.get("CARGO") or "cargo", *arguments, "--locked", "--manifest-path", str(ROOT / "rust/Cargo.toml")]
    return subprocess.run(command, check=True, stdout=subprocess.PIPE, text=True).stdout


def linked_crates():
    """`{(name, version)}`: only what a program links, so no macro, build script, or test."""
    crates = set()
    for target in TARGETS:
        packages = [part for name in PROGRAMS for part in ("-p", name)]
        tree = cargo("tree", *packages, "--target", target, "-e", "normal,no-proc-macro", "--prefix", "none", "--no-dedupe")
        crates |= {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    return {(name, version.removeprefix("v")) for name, version in crates}


def read_text(file):
    lines = file.read_text(encoding="utf-8").splitlines()
    return "\n".join(line.rstrip() for line in lines).strip("\n")


def license_files(folder, pattern="*"):
    return sorted(file for file in folder.glob(pattern) if file.is_file() and re.match(r"(un)?licen[sc]e|copying|copyright", file.name, re.I))


def inner_license_files(folder):
    """The license files of code that a crate took from others, which are in its subfolders. The text of Apache-2.0 is in the notices once."""
    files = [file for file in license_files(folder, "*/**/*") if file.relative_to(folder).as_posix() not in NOT_TAKEN]
    return [file for file in files if not is_apache(read_text(file))]


def is_apache(text):
    return "Apache License" in text and APACHE_END in text


def chosen(expression):
    """The license that ASB takes from this expression, or None when it needs all of them."""
    options = re.split(r" OR |/", expression)
    if "(" in expression or " AND " in expression:
        return None
    return next((name for name in CHOICE if name in options), options[0])


def texts_of(expression, folder):
    """The license texts of a crate without the common one of Apache-2.0."""
    files = license_files(folder)
    choice = chosen(expression)
    if choice == "Apache-2.0":
        files = [file for file in files if not PLAIN.fullmatch(file.name)]
    elif choice == "MIT" and len(files) > 1:
        files = [file for file in files if "MIT" in file.name.upper()] or files
    return [read_text(file) for file in files + inner_license_files(folder)]


def crates_part(packages):
    """`packages`: `(name, version, license, folder)`. The result is the text of the part and the list of the faults."""
    rows, faults, apache = [], [], None
    texts = {}
    for name, version, expression, folder in sorted(packages):
        choice = chosen(expression)
        needed = {choice} if choice is not None else set(re.split(r" AND | OR |/", re.sub(r"[()]", "", expression)))
        if not needed <= KNOWN:
            faults.append(f"{name} {version} has no known license: {expression!r}")
            continue
        found = texts_of(expression, folder)
        if choice == "Apache-2.0":
            own = [text for text in map(read_text, license_files(folder)) if is_apache(text)]
            apache = apache or (own and own[0].split(APACHE_END)[0] + APACHE_END)
        elif not found:
            faults.append(f"{name} {version} has no license text")
        rows.append(f"| {name} | {version} | {expression} |")
        for text in dict.fromkeys(found):
            texts.setdefault(text, []).append(f"{name} {version}")
    if not apache:
        faults.append("No crate has the text of Apache-2.0")
    faults += [f"The license text of {names[0]} has a code fence" for text, names in texts.items() if "```" in text]
    start = [
        HEADING,
        "`rust/release/licenses.py` writes this part from `rust/Cargo.lock`.",
        "",
        "The programs of ASB contain these crates (https://crates.io). Where a crate gives a choice, ASB takes Apache-2.0, or else MIT.",
        "",
        "| Crate | Version | License |",
        "| --- | --- | --- |",
        *rows,
        "",
        OTHER_CODE,
    ]
    blocks = [("Apache License 2.0", apache), *((", ".join(names), text) for text, names in texts.items())]
    return "\n".join(start) + "".join(f"\n### {title}\n\n```text\n{text}\n```\n" for title, text in blocks), faults


def main(arguments):
    if arguments not in ([], ["--check"]):
        raise SystemExit(__doc__)
    linked = linked_crates()
    packages = [
        (package["name"], package["version"], package["license"] or "", Path(package["manifest_path"]).parent)
        for package in json.loads(cargo("metadata", "--format-version", "1"))["packages"]
        if package["source"] and (package["name"], package["version"]) in linked
    ]
    part, faults = crates_part(packages)
    old = NOTICES.read_text(encoding="utf-8")
    new = old.split(HEADING)[0].rstrip("\n") + "\n\n" + part
    if arguments and new != old:
        faults.append(f"{NOTICES.name} is old. Run: python3 rust/release/licenses.py")
    if faults:
        raise SystemExit("\n".join(faults))
    if not arguments:
        NOTICES.write_text(new, encoding="utf-8", newline="\n")
    print(f"{NOTICES.name} has the licenses of {len(packages)} crates.")


if __name__ == "__main__":
    main(sys.argv[1:])
