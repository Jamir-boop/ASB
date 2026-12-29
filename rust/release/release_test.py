"""The checks of this folder with wrong input: python3 rust/release/release_test.py. It needs a C compiler, and Linux on x64."""

import io
import json
import os
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest import mock

HERE = Path(__file__).parent
sys.path[:0] = [str(HERE), str(HERE / "windows")]
import imports  # noqa: E402
import licenses  # noqa: E402


class Release(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.folder = Path(folder.name)

    def program(self, name, code, *options, compiler="cc"):
        source = self.folder / "source.c"
        source.write_text(code)
        output = self.folder / name
        subprocess.run([compiler, "-w", "-o", output, source, *map(str, options)], check=True)
        return output.read_bytes()

    def check_programs(self, files, **env):
        """The faults that check-programs.sh prints, and its other lines."""
        env = {**os.environ, "ASB_RELEASE_HERE": "1", **env}
        result = subprocess.run(["sh", HERE / "check-programs.sh", *files], env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 1, result.stderr)
        return result.stderr, result.stdout

    def archive(self, system, programs):
        file = self.folder / f"{system}.tar.gz"
        with tarfile.open(file, "w:gz", format=tarfile.USTAR_FORMAT) as archive:
            for name, data in programs.items():
                entry = tarfile.TarInfo(name)
                entry.size, entry.mode = len(data), 0o755
                archive.addfile(entry, io.BytesIO(data))
        return file

    def test_wrong_programs(self):
        self.program("libwrong.so", "int wrong(void) { return 0; }", "-shared", "-fPIC", "-Wl,-soname,libwrong.so")
        # An engine with a build of its own. glibc has `gettid` since 2.30.
        version = json.loads((licenses.ROOT / "package.json").read_text())["version"]
        reply = json.dumps({"self": {"asbVersion": version, "asbBuild": "a" * 40, "asbBuildAtMs": 1_800_000_000_000}})
        new = f"""int gettid(void); int puts(const char *);
            int main(int count) {{
                if (count == 2) puts("/home/someone Usage: asb [engine|");
                if (count == 4) puts({json.dumps(reply)});
                return count == 2 ? 2 : gettid() < 0;
            }}"""
        wrong = self.program("tray", "int wrong(void); int main(void) { return wrong(); }", self.folder / "libwrong.so")
        linux = {
            "asb": self.program("asb", new),
            "asb-board": b"text",
            "asb-musl": self.program("musl", "int main(void) { return 0; }"),
            "asb-tray": wrong,
        }
        files = [self.archive("linux-x64", linux), self.archive("win32-x64", {"asb.exe": b"text"})]
        faults, output = self.check_programs(files)
        for fault in [
            "the form or the size of an archive (see the test)",
            "asb needs glibc 2.",
            "asb has private paths: /home/someone",
            'asb --help prints "/home/someone Usage: asb [engine|", not "',
            f'asb group status --json prints "{reply}", not "',
            "asb-board is no program for X86-64",
            "asb-musl needs libc.so.6",
            "asb-musl is not static",
            "asb-musl --help ends with 0, not 2",
            "asb-tray needs libwrong.so",
            "asb-tray --probe ends with 127, not 0",
            "asb.exe is no Windows program",
        ]:
            self.assertRegex(faults, f"(?m)^FAULT: .*{re.escape(fault)}")
        self.assertIn("NOT STARTED: win32-x64/asb.exe needs Windows", output)

    @unittest.skipUnless(shutil.which("x86_64-w64-mingw32-gcc") and shutil.which("i686-w64-mingw32-gcc"), "mingw-w64 is not on this PC.")
    def test_wrong_windows_programs(self):
        gcc = "x86_64-w64-mingw32-gcc"
        code = "int main(void) { return 0; }"
        flags = ["-s", "-Wl,--stack,8388608", "-Wl,--no-insert-timestamp"]
        self.program("zlib1.dll", "int other(void) { return 0; }", "-shared", compiler=gcc)
        definition = self.folder / "gtk.def"
        definition.write_text('LIBRARY "libgtk-4-1.dll"\nEXPORTS\n  gtk_wrong\n')
        library = self.folder / "libgtk.a"
        subprocess.run(["x86_64-w64-mingw32-dlltool", "-d", definition, "-l", library], check=True)
        other = "int other(void); int main(void) { return other(); }"
        wrong = {
            "asb.exe": self.program("asb.exe", other, self.folder / "zlib1.dll", *flags, compiler=gcc),
            "asb-board.exe": self.program("asb-board.exe", other.replace("other", "gtk_wrong"), library, *flags, compiler=gcc),
            "asb-tray.exe": self.program("asb-tray.exe", code, compiler="i686-w64-mingw32-gcc"),
            "good.exe": self.program("good.exe", code, *flags, compiler=gcc),
        }
        # No cargo: the form of the archive and the licenses are not in this test.
        faults, output = self.check_programs([self.archive("win32-x64", wrong)], CARGO="false")
        for fault in [
            "win32-x64/asb.exe needs zlib1.dll",
            "win32-x64/asb-tray.exe is no program for x64",
            "win32-x64/asb-tray.exe has not 8 MB of stack",
            "win32-x64/asb-tray.exe has its build time",
        ]:
            self.assertIn(f"FAULT: {fault}", faults)
        self.assertNotIn("good.exe", faults)
        self.assertNotIn("asb-board.exe needs", faults)
        if imports.SYSROOT.is_dir():
            self.assertIn("FAULT: a function of GTK for Windows", faults)
            self.assertIn("asb-board.exe: libgtk-4-1.dll does not have gtk_wrong", output)

    def test_images_and_profiles_of_the_builds(self):
        (self.folder / "rust").mkdir()
        (self.folder / "rust/release").symlink_to(HERE.resolve())
        (self.folder / "package.json").write_text('{\n  "version": "1.0.0",\n}\n')
        (self.folder / "rust/Cargo.toml").write_text('version = "1.0.0"\n')
        # In place of Docker: it writes down the image and the command, and the "built" programs are there already.
        docker = self.folder / "bin/docker"
        docker.parent.mkdir()
        docker.write_text(f"""#!/bin/sh
            for last; do case $last in almalinux:*|alpine:*|ubuntu:*) image=$last ;; esac; done
            echo "$image $last" >> '{self.folder}/log'
            """)
        docker.chmod(0o755)
        for target, suffix in [("x86_64-unknown-linux-gnu", ""), ("x86_64-unknown-linux-musl", ""), ("x86_64-pc-windows-gnu", ".exe")]:
            for image in ["almalinux-8", "ubuntu-24.04", "alpine-3.20"]:
                for profile in ["fast", "release"]:
                    output = self.folder / f"rust/target/release-{image}/{target}/{profile}"
                    output.mkdir(parents=True)
                    for name in ["asb", "asb-board", "asb-tray"]:
                        (output / (name + suffix)).write_text("x")
        env = {**os.environ, "PATH": f"{docker.parent}:{os.environ['PATH']}", "ASB_RELEASE_HERE": ""}
        for system in ["linux-x64", "win32-x64"]:
            subprocess.run(["sh", self.folder / "rust/release/build-programs.sh", system], env=env, check=True, capture_output=True)
        builds = [line for line in (self.folder / "log").read_text().splitlines() if line.startswith("ubuntu") and " build --profile fast" in line]
        self.assertEqual(len(builds), 2)
        for line in builds:
            self.assertRegex(line, "apt-get install -y [^;]*\\bca-certificates\\b.* build --profile fast")
        # Only the static program of linux-x64 is the small one.
        small = [line for line in (self.folder / "log").read_text().splitlines() if " build --profile release" in line]
        self.assertEqual([line.split()[0] for line in small], ["alpine:3.20"])

    def crate(self, name, expression, **files):
        folder = self.folder / name
        folder.mkdir()
        for file, text in files.items():
            (folder / file).parent.mkdir(parents=True, exist_ok=True)
            (folder / file).write_text(text)
        return name, "1.0.0", expression, folder

    def test_licenses(self):
        apache = "Apache License\nEND OF TERMS AND CONDITIONS\nappendix"
        part, faults = licenses.crates_part([
            self.crate("choice", "MIT/Apache-2.0", LICENSE_APACHE=apache, LICENSE_MIT="not taken"),
            self.crate("one", "MIT", LICENSE="the text of one"),
            self.crate("both", "ISC AND (MIT OR Apache-2.0)", LICENSE="the text of both"),
            self.crate("silent", "MIT"),
            self.crate("strange", "GPL-3.0", LICENSE="x"),
            self.crate("none", "", LICENSE="x"),
        ])
        self.assertEqual(faults, [
            "none 1.0.0 has no known license: ''",
            "silent 1.0.0 has no license text",
            "strange 1.0.0 has no known license: 'GPL-3.0'",
        ])
        self.assertIn("### Apache License 2.0\n\n```text\nApache License\nEND OF TERMS AND CONDITIONS\n```\n", part)
        self.assertIn("### one 1.0.0\n\n```text\nthe text of one\n```\n", part)
        self.assertIn("### both 1.0.0\n\n```text\nthe text of both\n```\n", part)

    def test_licenses_of_inner_code(self):
        apache = "Apache License\nEND OF TERMS AND CONDITIONS"
        inner = {"a/b/LICENSE-APACHE": apache, "a/b/LICENSE-MIT": "inner text", "a/c/LICENSE": "inner text", "a/COPYING.rs/x": "no license"}
        part, faults = licenses.crates_part([
            self.crate("choice", "MIT OR Apache-2.0", **{"LICENSE-APACHE": apache, "LICENSE-MIT": "not taken"}, **inner),
            self.crate("zstd", "BSD-3-Clause", **{"LICENSE": "BSD", "zstd/COPYING": "the GPL"}),
        ])
        self.assertEqual(faults, [])
        self.assertIn("### choice 1.0.0\n\n```text\ninner text\n```\n", part)
        self.assertEqual(part.count(apache), 1)
        for text in ["not taken", "no license", "the GPL"]:
            self.assertNotIn(text, part)

    def test_old_notices(self):
        old = self.folder / "NOTICES.md"
        old.write_text(licenses.NOTICES.read_text().replace("| tokio |", "| tokio-old |"))
        with mock.patch.object(licenses, "NOTICES", old), self.assertRaisesRegex(SystemExit, "NOTICES.md is old"):
            licenses.main(["--check"])

    @unittest.skipUnless(imports.SYSROOT.is_dir(), "The import libraries of MSYS2 are not on this PC.")
    def test_wrong_function_of_gtk(self):
        (self.folder / "gtk-4.def").write_text('LIBRARY "libgtk-4-1.dll"\nEXPORTS\n  gtk_init\n  gtk_wrong\n')
        with mock.patch.object(imports, "HERE", self.folder), mock.patch("builtins.print") as output:
            self.assertEqual(imports.check([]), 1)
        output.assert_called_once_with("libgtk-4-1.dll does not have gtk_wrong", sep="\n")


if __name__ == "__main__":
    unittest.main()
