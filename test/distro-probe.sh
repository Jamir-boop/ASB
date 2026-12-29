#!/bin/sh
# Usage: sh test/distro-probe.sh board|engine <family>
#
# Reports what this system has for ASB. It installs nothing and starts no ASB program.
# It prints one JSON object on stdout, also when a tool is missing, and writes the same object to
# $ASB_PROBE_OUT when that is set. Then it exits with code 1 when a check fails (code 2 for bad arguments).
# Both tiers need openssl and xdg-open. The board tier also needs GTK 4.14, Libadwaita 1.5, Xvfb, and dbus-run-session. With
# ASB_PROBE_WINDOW=skip (a release without Xvfb), the board tier does not check Xvfb.
# The programs of ASB for the C library of this system are in /programs (ASB_PROBE_PROGRAMS names another folder). They name the family and
# the versions of the libraries.
#
# Keys (a value is null when the command is missing or fails):
#   tier, family        the arguments
#   id, id_like, version_id   ID, ID_LIKE, and VERSION_ID of /etc/os-release, quotes removed (the file is not run)
#   detect              the output of asb linux-distros detect, for example "debian normal"
#   openssl, xdg_open   the first line of the version output of each tool
#   gtk, adw, glib      [major, minor, micro] of GTK 4, Libadwaita 1, and GLib, or null
#   board_error         the first reason why the board cannot run with these libraries (the engine tier has it too)
#   pw_play, paplay, aplay, xvfb, dbus_run_session   the path of each program
#   errors              the failed checks, as sentences
#   ok                  true when errors is empty
set -u

tier=${1:-}
family=${2:-}
programs=${ASB_PROBE_PROGRAMS:-/programs}
errors=''
code=0

fail() {
  errors="$errors${errors:+,}$(str "$1")"
  [ "$code" -ne 0 ] || code=1
}

# A JSON string, or null for an empty value. The values are single lines; control characters are dropped.
str() {
  if [ -z "$1" ]; then printf 'null'; return; fi
  printf '"%s"' "$(printf '%s' "$1" | tr -d '\000-\037' | sed 's/\\/\\\\/g; s/"/\\"/g')"
}

# The first output line of a command, or nothing when the command fails.
first() {
  out=$("$@" 2>/dev/null) || return 0
  printf '%s\n' "$out" | head -n 1
}

# One os-release value with its outer quotes removed.
release() {
  [ -r /etc/os-release ] || return 0
  sed -n "s/^$1=//p" /etc/os-release | head -n 1 | sed "s/^\"\(.*\)\"\$/\1/; s/^'\(.*\)'\$/\1/"
}

path_of() { str "$(command -v "$1" 2>/dev/null)"; }

case "$tier:$family" in board:?*|engine:?*) ;; *) fail "usage: sh test/distro-probe.sh board|engine <family>"; code=2 ;; esac

detect=$(first "$programs/asb" linux-distros detect)
openssl=$(first openssl version)
xdg_open=$(first xdg-open --version)

# {"gtk": [4, 14, 5], "adw": [1, 5, 0], "glib": [2, 80, 0], "trayHost": false}, with null for a library that is not there.
libraries=$(first "$programs/asb-tray" --probe)
version() {
  value=$(printf '%s\n' "$libraries" | sed -n "s/.*\"$1\": *\(\[[0-9, ]*\]\).*/\1/p" | tr -d ' ')
  printf '%s' "${value:-null}"
}
gtk=$(version gtk)
adw=$(version adw)
glib=$(version glib)
# at_least <[major,minor,micro] or null> <major> <minor>
at_least() {
  numbers=$(printf '%s' "$1" | tr -d '[]' | tr ',' ' ')
  # shellcheck disable=SC2086 # Three numbers, or the word null.
  set -- "$2" "$3" $numbers
  [ "$#" -eq 5 ] && { [ "$3" -gt "$1" ] || { [ "$3" -eq "$1" ] && [ "$4" -ge "$2" ]; }; }
}

board_error=''
if ! at_least "$gtk" 4 14; then board_error="GTK is missing or older than 4.14."
elif ! at_least "$adw" 1 5; then board_error="Libadwaita is missing or older than 1.5."; fi

[ -n "$openssl" ] || fail "openssl does not run."
[ -n "$xdg_open" ] || fail "xdg-open does not run."
[ "${detect%% *}" = "$family" ] || fail "The detected family is not $family."
if [ "$tier" = board ]; then
  at_least "$gtk" 4 14 || fail "GTK is missing or older than 4.14."
  at_least "$adw" 1 5 || fail "Libadwaita is missing or older than 1.5."
  [ "${ASB_PROBE_WINDOW:-}" = skip ] || command -v Xvfb >/dev/null 2>&1 || fail "Xvfb is missing."
  command -v dbus-run-session >/dev/null 2>&1 || fail "dbus-run-session is missing."
fi

if [ -n "$errors" ]; then ok=false; else ok=true; fi
json=$(printf '{"tier":%s,"family":%s,"id":%s,"id_like":%s,"version_id":%s,"detect":%s,"openssl":%s,"xdg_open":%s,' \
  "$(str "$tier")" "$(str "$family")" "$(str "$(release ID)")" "$(str "$(release ID_LIKE)")" "$(str "$(release VERSION_ID)")" \
  "$(str "$detect")" "$(str "$openssl")" "$(str "$xdg_open")"
printf '"gtk":%s,"adw":%s,"glib":%s,"board_error":%s,"pw_play":%s,"paplay":%s,"aplay":%s,"xvfb":%s,"dbus_run_session":%s,' \
  "$gtk" "$adw" "$glib" "$(str "$board_error")" "$(path_of pw-play)" "$(path_of paplay)" "$(path_of aplay)" "$(path_of Xvfb)" "$(path_of dbus-run-session)"
printf '"errors":[%s],"ok":%s}' "$errors" "$ok")

printf '%s\n' "$json"
if [ -n "${ASB_PROBE_OUT:-}" ]; then
  printf '%s\n' "$json" > "$ASB_PROBE_OUT" || { echo "Cannot write $ASB_PROBE_OUT." >&2; exit 1; }
fi
exit "$code"
