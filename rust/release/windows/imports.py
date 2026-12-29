"""The .def files of this folder: the functions that asb-board.exe takes from the DLLs of MSYS2.

imports.py update <asb-board.exe>   writes them from the imports of a program that was linked with the real import libraries
imports.py check [<program>...]     compares them, and the imports of these programs, with the real import libraries

The real libraries are the ones of MSYS2 in $PKG_CONFIG_SYSROOT_DIR_x86_64_pc_windows_gnu/ucrt64/lib. A PC without them, for example CI, skips that
compare."""

import os
import re
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).parent
SYSROOT = Path(os.environ.get("PKG_CONFIG_SYSROOT_DIR_x86_64_pc_windows_gnu", "/nonexistent")) / "ucrt64/lib"


def run(tool, *arguments):
    return subprocess.run([f"x86_64-w64-mingw32-{tool}", *arguments], check=True, capture_output=True, text=True).stdout


def real_exports():
    """`{link name: (DLL, functions, data)}` of the real import libraries."""
    exports = {}
    for library in sorted(SYSROOT.glob("*.dll.a")):
        symbols = set(re.findall(r" ([A-Z]) (\S+)$", run("nm", str(library)), re.M))
        names = {name.removeprefix("__imp_") for kind, name in symbols if name.startswith("__imp_")}
        data = {name for name in names if ("T", name) not in symbols}
        exports[library.name.removeprefix("lib").removesuffix(".dll.a")] = (run("dlltool", "-I", str(library)).strip(), names - data, data)
    return exports


def program_imports(program):
    """`{DLL: names}`"""
    blocks = re.split(r"DLL Name: ", run("objdump", "-p", program))[1:]
    line = re.compile(r"^\s+[0-9a-f]+\s+(?:<none>|[0-9a-f]+)\s+[0-9a-f]+\s+(\S+)$", re.M)
    return {block.split("\n", 1)[0].strip(): line.findall(block.split("\n\n")[0]) for block in blocks}


def update(program):
    exports = real_exports()
    imports = program_imports(program)
    known = {dll for dll, _, _ in exports.values()}
    for dll in imports:
        if dll.startswith("lib") and dll not in known:
            raise SystemExit(f"{dll} is not in {SYSROOT}.")
    # The bindings name a library also when the program uses no function of it.
    linked = {name for pc in HERE.glob("*.pc") for name in re.findall(r"-l(\S+)", pc.read_text())}
    for file in HERE.glob("*.def"):
        file.unlink()
    for name in sorted(linked):
        dll, _, data = exports[name]
        lines = [f"  {function}{' DATA' if function in data else ''}" for function in sorted(imports.get(dll, []))]
        (HERE / f"{name}.def").write_text("\n".join([f'LIBRARY "{dll}"', "EXPORTS", *lines]) + "\n")


def check(programs):
    exports = real_exports()
    if not exports:
        print(f"The import libraries of MSYS2 are not on this PC ({SYSROOT}), so the .def files are not compared.")
        return 0
    faults = []
    for file in sorted(HERE.glob("*.def")):
        library, _, *lines = file.read_text().splitlines()
        dll, functions, data = exports[file.stem]
        if library != f'LIBRARY "{dll}"':
            faults.append(f"{file.name} names {library}, and MSYS2 has {dll}")
        wanted = {f"  {name}" for name in functions} | {f"  {name} DATA" for name in data}
        faults += [f"{dll} does not have {line.strip()}" for line in lines if line not in wanted]
    known = {dll: functions | data for dll, functions, data in exports.values()}
    for program in programs:
        for dll, names in program_imports(program).items():
            if dll in known:
                faults += [f"{program}: {dll} does not have {name}" for name in names if name not in known[dll]]
    print(*faults or ["The .def files fit the import libraries of MSYS2."], sep="\n")
    return 1 if faults else 0


if __name__ == "__main__":
    match sys.argv[1:]:
        case ["update", program]:
            update(program)
        case ["check", *programs]:
            sys.exit(check(programs))
        case _:
            sys.exit(__doc__)
