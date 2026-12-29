#!/bin/sh
# Makes the import libraries of GTK for the link of asb-board.exe from the .def files, with no file of MSYS2: make-libraries.sh <folder>
# The folder gets the .pc files too. A function that is not in a .def file stops the link: `imports.py update` adds it.
set -eu
from=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
rm -rf "$1"
mkdir -p "$1/lib-asb"
cp "$from"/*.pc "$1"
for file in "$from"/*.def; do
  x86_64-w64-mingw32-dlltool -d "$file" -l "$1/lib-asb/lib$(basename "$file" .def).dll.a"
done
