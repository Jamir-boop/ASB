#!/bin/sh
# Puts the finished programs of a run of .github/workflows/programs.yml into programs/: get-programs.sh [<run ID>]
# A release commit has the list of their hashes, so there only the programs of that list count. In a commit with the empty list, the newest run counts.
# It needs the GitHub CLI (`gh`), signed in or with GH_TOKEN.
set -eu
umask 022
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$root"
# A checkout on Windows can have CRLF line ends.
list() { tr -d '[:space:]' < "$1"; }
wanted=$(list programs/sha256.json)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
runs=${1:-$(gh run list --workflow programs.yml --status success --limit 10 --json databaseId --jq '.[].databaseId')}
for run in $runs; do
  # The files of a run go after 90 days.
  gh run download "$run" --name programs --dir "$work/$run" || continue
  if [ "$wanted" = '{}' ] || [ "$(list "$work/$run/sha256.json")" = "$wanted" ]; then
    cp "$work/$run"/*.tar.gz "$work/$run/sha256.json" programs/
    echo "The programs come from run $run."
    exit 0
  fi
done
echo 'No finished run of programs.yml has these programs. Start it, or run this script with the ID of its run.' >&2
exit 1
