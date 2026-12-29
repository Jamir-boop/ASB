#!/bin/sh
# The made-up systemctl, tray, and board of the oracle `engine-process`. 1.26.0 starts one Python (ASB_PYTHON) for the probe, the tray, and the
# board; 2.0.0 starts `asb-tray` and `asb-board`. Each start writes its lines to $FAKE_LOG, which the test compares.
case "${0##*/} ${1:-}" in
  "python -c" | "asb-tray --probe") role=probe ;;
  "python "*/asb-tray.py | "asb-tray ") role=tray ;;
  "python "*/asb-board.py) role=board; shift ;;
  "asb-board "*) role=board ;;
  "systemctl "* | "kitty "*) role=${0##*/} ;;
  *) role="unknown $0 $*" ;;
esac
say() { printf '%s\n' "$role: $*" >>"$FAKE_LOG"; }
# The names that ASB gives, without the ones of the test and of the shell. ASB_NODE goes away in 2.0.0 (D-08).
names() { env | sed 's/=.*//' | grep -v '^FAKE_\|^ASB_NODE$\|^ASB_PYTHON$\|^PWD$\|^OLDPWD$\|^SHLVL$\|^_$' | sort | tr '\n' ' '; }
is_there() { if [ -e "$1" ]; then echo yes; else echo no; fi; }
listens() { if grep -q ":$(printf '%04X' "$PORT") 00000000:0000 0A" /proc/net/tcp; then echo yes; else echo no; fi; }
case "$role" in
  systemctl)
    say "$*"
    case "$2 ${3:-}" in
      "is-enabled "*) [ -n "${FAKE_ENABLED:-}" ] && echo enabled && exit 0; echo disabled; exit 1 ;;
      "start "*) [ -n "${FAKE_START_SLEEP:-}" ] && sleep "$FAKE_START_SLEEP"; [ -z "${FAKE_START_FAILS:-}" ] ;;
      "show --property=ConditionResult") echo "${FAKE_CONDITION:-yes}" ;;
      "show -p") echo "${FAKE_MAIN_PID:-0}" ;;
      *) exit 1 ;;
    esac ;;
  probe)
    say "record $(is_there "$XDG_RUNTIME_DIR/asb/service.json") listens $(listens)"
    [ -n "${FAKE_PROBE_SLEEP:-}" ] && sleep "$FAKE_PROBE_SLEEP"
    say end
    printf '%s\n' "$FAKE_PROBE"
    [ -n "${FAKE_PROBE_REMOVES:-}" ] && rm "$0"
    exit "${FAKE_PROBE_CODE:-0}" ;;
  tray)
    say "$(names)"
    say "record $(is_there "$XDG_RUNTIME_DIR/asb/service.json") listens $(listens)"
    say "board ${ASB_BOARD-unset} launcher $ASB_LAUNCHER url $ASB_ENGINE_URL token ${#ASB_SOURCE_TOKEN} parent $([ "$ASB_ENGINE_PID" = "$PPID" ] && echo yes)"
    trap 'say end; exit 0' TERM
    case "${FAKE_TRAY:-}" in exit*) exit "${FAKE_TRAY#exit}" ;; kill) kill -KILL $$ ;; esac
    while kill -0 "$PPID" 2>/dev/null; do sleep 0.05; done ;;
  board)
    say "$*"
    say "$(names)"
    if [ "${FAKE_BOARD:-}" = stubborn ]; then trap 'say term' TERM; else trap 'say term; exit 0' TERM; fi
    case "${FAKE_BOARD:-}" in early*) say end; exit "${FAKE_BOARD#early}" ;; esac
    line=
    read -r line
    say "line $(printf '%s' "$line" | sed "s/$PORT/PORT/; s/\"token\":\"[0-9a-f]\{64\}\"/TOKEN/; s/\"pid\":[1-9][0-9]*/PID/; s/\"node\":\"[^\"]*\"/NODE/")"
    case "${FAKE_BOARD:-}" in exit*) exit "${FAKE_BOARD#exit}" ;; kill) kill -KILL $$ ;; esac
    while kill -0 "$PPID" 2>/dev/null; do sleep 0.05; done ;;
  *) say "$(names)" ;;
esac
