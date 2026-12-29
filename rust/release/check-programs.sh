#!/bin/sh
# Checks finished programs: check-programs.sh <system>.tar.gz... [sha256.json]
# With sha256.json, each system must be there with its hash. It prints each fault, and ends with 1 when there is one.
# A start needs Docker for the systems of Linux, and a PC of the same system and processor type. It says which programs it did not start.
set -eu
umask 022
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
. "$root/rust/release/run-in.sh"
version=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$root/package.json")
here=$(uname -s)-$(uname -m)
user=$(id -un)
faults=0
fault() {
  echo "FAULT: $*" >&2
  faults=$((faults + 1))
}

mkdir -p "$root/rust/target"
work=$(mktemp -d "$root/rust/target/check-XXXXXX")
trap 'rm -rf "$work"' EXIT

# The next functions check `$program`, and name it `$label` in a fault.
# elf <machine> <newest glibc> <libraries>: a program for this processor type that needs no newer glibc and only these libraries (an extended
# regular expression). An empty version is for musl, and with no libraries the program is static.
elf() {
  if ! readelf --file-header "$program" 2>/dev/null | grep -q "Machine: *.*$1"; then
    fault "$label is no program for $1"
    return
  fi
  libraries=$(readelf --dynamic --wide "$program" | sed -n 's/.*(NEEDED).*\[\(.*\)\]$/\1/p')
  wrong=$(echo "$libraries" | grep -vxE "$3" | tr '\n' ' ')
  [ -z "${wrong# }" ] || fault "$label needs $wrong"
  if [ -z "$3" ] && readelf --program-headers --wide "$program" | grep -q INTERP; then fault "$label is not static"; fi
  # With musl there is no glibc. The libgcc_s of Alpine for ARM64 has names with the version GLIBC_2.0.
  [ -n "$2" ] || return 0
  newest=$(readelf --version-info --wide "$program" | sed -n 's/.*Name: GLIBC_\([^ ]*\).*/\1/p' | sort -Vu | tail -n 1)
  # A name such as GLIBC_ABI_DT_RELR also sorts after the numbers.
  if [ "$(printf '%s\n' "$newest" "$2" | sort -V | tail -n 1)" != "$2" ]; then fault "$label needs glibc $newest, and $2 is the newest for it"; fi
  if [ -z "$newest" ]; then fault "$label does not name glibc"; fi
}

# dlls <DLL names>: a Windows program for x64 with 8 MB of stack for its main thread and no build time that needs, besides Windows, only these DLLs.
dlls() {
  echo "NOT STARTED: $label needs Windows (the job start-windows of programs.yml)"
  headers=$(TZ=UTC objdump -p "$program") || { fault "$label is no Windows program"; return; }
  echo "$headers" | grep -q 'file format pei-x86-64$' || fault "$label is no program for x64"
  wrong=$(echo "$headers" | sed -n 's/.*DLL Name: //p' | grep -vixF "$windows
$1" | tr '\n' ' ')
  [ -z "$wrong" ] || fault "$label needs $wrong"
  echo "$headers" | grep -q 'SizeOfStackReserve.*0800000$' || fault "$label has not 8 MB of stack (rust/.cargo/config.toml)"
  echo "$headers" | grep -q '^Time/Date.* 00:00:00 1970$' || fault "$label has its build time (rust/.cargo/config.toml)"
}

# ends <arguments> <exit code> <line>: the start that gave `$code` and `$said` ended with this code and printed this whole line (an extended regular expression).
ends() {
  if [ "$code" != "$2" ]; then
    fault "$label $1 ends with $code, not $2: $said"
  elif ! printf '%s\n' "$said" | grep -qxE "$3"; then
    fault "$label $1 prints \"$said\", not \"$3\""
  fi
}

# start <image> <setup> <arguments> <exit code> <line>
start() {
  can_start=
  case $here in
    Linux-x86_64) machine=X86-64 ;;
    Linux-aarch64 | Linux-arm64) machine=AArch64 ;;
    *) machine=none ;;
  esac
  if ! readelf --file-header "$program" | grep -q "Machine: *.*$machine"; then
    echo "NOT STARTED: $label is for another processor type"
    return
  fi
  can_start=1 code=0
  said=$(run_in "$1" "$2" "env -i HOME=/nonexistent '${program#"$root/"}' $3 2>&1") || code=$?
  ends "$3" "$4" "$5"
}

# asb <image>: `asb` starts, and its engine gives the version of package.json and the build of the src/build.txt beside it. The programs are older than
# the commit of a release, so a build inside them would be a wrong one.
asb() {
  start "$1" : --help 2 "$usage"
  [ -n "$can_start" ] || return 0
  package=$work/package
  rm -rf "$package"
  mkdir -p "$package/bin" "$package/src"
  cp "$program" "$package/bin/asb"
  echo "$build 1800000000" > "$package/src/build.txt"
  port=$(python3 -c 'import socket; free = socket.create_server(("127.0.0.1", 0)); print(free.getsockname()[1])')
  code=0
  said=$(run_in "$1" : "
    home=\$(mktemp -d)
    asb() { env -i HOME=\"\$home\" XDG_RUNTIME_DIR=\"\$home\" PATH=\"\$PATH\" PORT=$port '${package#"$root/"}/bin/asb' \"\$@\"; }
    trap 'asb engine stop >&2; rm -rf \"\$home\"' EXIT
    asb engine start >&2 || { cat \"\$home/.local/state/asb/engine.log\" >&2; exit 1; }
    asb group status --json 2>&1") || code=$?
  ends 'group status --json' 0 '.*"asbVersion": *"'"$version"'", *"asbBuild": *"'"$build"'", *"asbBuildAtMs": *1800000000000[,}].*'
}

# The DLLs of Windows that the programs use now. A new one that each Windows has can go here.
windows='advapi32.dll
api-ms-win-core-synch-l1-2-0.dll
bcrypt.dll
bcryptprimitives.dll
iphlpapi.dll
kernel32.dll
msvcrt.dll
ntdll.dll
shell32.dll
user32.dll
userenv.dll
winmm.dll
ws2_32.dll'

# What a start prints when it found all its libraries. The board ends before it uses the address.
usage='Usage: asb \[engine\|.*' probe='\{"gtk": .*, "glib": \[2, .*'
address=http://127.0.0.1:9 no_display="RuntimeError: Gtk couldn't be initialized\\..*"
build=$(printf 'b%.0s' $(seq 40))

files=
for file; do
  files="$files$(CDPATH= cd -- "$(dirname -- "$file")" && pwd)/$(basename "$file")
"
done
export ASB_RELEASE_FILES="$files"
${CARGO:-cargo} test --locked --manifest-path "$root/rust/Cargo.toml" -p asb-engine --test release_programs -- --include-ignored --nocapture ||
  fault 'the form or the size of an archive (see the test)'

glibc='(lib(c|m|dl|rt|pthread|gcc_s)|ld-linux-(x86-64|aarch64))\.so\.[0-9]+'
# Not the same as on glibc: a program with the C library of the system takes the unwinder of GCC from the package libgcc of Alpine.
musl='(libc\.musl-(x86_64|aarch64)|libgcc_s)\.so\.[0-9]+'
glib='lib(glib|gobject|gio)-2\.0\.so\.0'
gtk="$glib|lib(gtk-4|adwaita-1|gdk_pixbuf-2\.0|pango-1\.0|cairo|cairo-gobject|graphene-1\.0)\.so\.[0-9]+"
for archive; do
  case $archive in *.tar.gz) ;; *) continue ;; esac
  system=$(basename "$archive" .tar.gz)
  programs=$work/$system
  mkdir "$programs"
  if ! tar -xzf "$archive" -C "$programs"; then
    fault "$archive is no archive"
    continue
  fi
  wc -c "$archive" "$programs"/*
  for program in "$programs"/*; do
    label=$system/$(basename "$program")
    # The panic texts have the paths of the crates. ASB looks for Node.js in the folder of Homebrew.
    private=$(LC_ALL=C grep -aoE '/(home|Users)/[A-Za-z0-9._-]+' "$program" | grep -vxF /home/linuxbrew | sort -u | tr '\n' ' ')
    [ -z "$private" ] || fault "$label has private paths: $private"
    if [ "$user" != root ] && [ "$user" != runner ] && LC_ALL=C grep -aqF "$user" "$program"; then fault "$label has the user name $user"; fi

    case $system in *arm64*) machine=AArch64 ;; *) machine=X86-64 ;; esac
    case $label in
      linux-*-musl/asb | linux-*/asb-musl)
        elf "$machine" '' ''
        asb alpine:3.20
        ;;
      linux-*-musl/asb-board)
        elf "$machine" '' "$musl|$gtk"
        start alpine:3.20 'apk add gtk4.0 libadwaita libgcc >&2' "$address" 0 "$no_display"
        ;;
      linux-*-musl/asb-tray)
        elf "$machine" '' "$musl|$glib"
        start alpine:3.20 'apk add glib libgcc >&2' --probe 0 "$probe"
        ;;
      linux-*/asb)
        elf "$machine" 2.28 "$glibc"
        asb almalinux:8
        ;;
      linux-*/asb-tray)
        elf "$machine" 2.28 "$glibc|$glib"
        start almalinux:8 'dnf -y install glib2 >&2' --probe 0 "$probe"
        ;;
      linux-*/asb-board)
        elf "$machine" 2.39 "$glibc|$gtk"
        start ubuntu:24.04 '(apt-get update; apt-get install -y libgtk-4-1 libadwaita-1-0) >&2' "$address" 0 "$no_display"
        ;;
      win32-*/asb-board.exe) dlls "$(sed -n 's/^LIBRARY "\(.*\)"$/\1/p' "$root"/rust/release/windows/*.def)" ;;
      win32-*) dlls '' ;;
      darwin-*)
        if [ "${here%%-*}" != Darwin ]; then
          echo "NOT CHECKED: $label needs a Mac"
          continue
        fi
        wrong=$(otool -L "$program" | tail -n +2 | grep -vE '^[[:space:]]+/(usr/lib|System)/' | tr '\n' ' ')
        [ -z "$wrong" ] || fault "$label needs $wrong"
        code=0
        said=$("$program" --help 2>&1) || code=$?
        ends --help 2 "$usage"
        ;;
    esac
  done
done

set -- "$work"/win32-*/asb-board.exe
[ -e "$1" ] || shift
python3 "$root/rust/release/windows/imports.py" check "$@" || fault 'a function of GTK for Windows (see above)'
python3 "$root/rust/release/licenses.py" --check || fault 'the licenses (see above)'

echo "$faults faults"
[ "$faults" = 0 ]
