#!/bin/sh
# Writes programs/sha256.json, the hashes of all archives in programs/. A package and `asb --package build` compare each archive with it.
set -eu
cd "$(dirname -- "$0")/../../programs"
separator='{'
for archive in *.tar.gz; do
  hash=$(sha256sum "$archive")
  printf '%s\n  "%s": "%s"' "$separator" "${archive%.tar.gz}" "${hash%% *}"
  separator=,
done > sha256.json.new
printf '\n}\n' >> sha256.json.new
mv sha256.json.new sha256.json
