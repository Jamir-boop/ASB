#!/bin/sh
# Checks a release commit before its tag: check-release.sh [<npm file>]
# It checks the versions, the finished programs in programs/ (check-programs.sh), and the files of each package that `npm run build` makes in dist/. An
# npm file (agent-switch-board-<version>.tgz) is also checked. It prints each fault, and ends with 1 when there is one.
# It needs Node.js, npm, dpkg-deb, and what check-programs.sh needs. Without rpmbuild it says that it did not check the RPMs.
set -eu
umask 022
npm_file=${1:+$(realpath "$1")}
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
cd "$root"
faults=0
fault() {
  echo "FAULT: $*" >&2
  faults=$((faults + 1))
}
mkdir -p rust/target
work=$(mktemp -d "$root/rust/target/release-XXXXXX")
trap 'rm -rf "$work"' EXIT

git diff --quiet HEAD || fault 'a file differs from the commit'
version=$(node -p 'require("./package.json").version')
grep -qx "version = \"$version\"" rust/Cargo.toml || fault "rust/Cargo.toml has not the version $version"
bridge=$(node -p 'require("./bridge/package.json").version')
for file in bridge/.codex-plugin/plugin.json bridge/dist/agy.js bridge/dist/mcode.js bridge/dist/opencode.js bridge/dist/pi-host.js; do
  grep -qE "\"?version\"?: ?\"$bridge\"" "$file" || fault "$file has not the version $bridge of ASB Bridge"
done
[ -f "docs/releases/v$version.md" ] || fault "docs/releases/v$version.md is missing"

sh rust/release/check-programs.sh programs/*.tar.gz programs/sha256.json || fault 'the programs (see above)'

node -p 'require("./package.json").files.filter((file) => file !== "programs/").join("\n")' > "$work/files"
{ echo programs/sha256.json; node -p 'Object.keys(require("./programs/sha256.json")).map((system) => `programs/${system}.tar.gz`).join("\n")'; } > "$work/programs"
# A commit has its time and its full name in src/build.txt.
stamp=$(git log -1 --format='%H %ct')

# package <name> <folder> [<system>]: the folder has each file of the list with the bytes of this commit, the programs of this system, and nothing else.
# Without a system it is the npm package.
package() {
  name=$1 folder=$2 system=${3:-}
  cat "$work/files" "$work/programs" > "$work/wanted"
  if [ -n "$system" ]; then
    # A Mac has no engine, so no machine of a group asks for its programs. Only npm brings them.
    sed -i '/^programs\/darwin-/d' "$work/wanted"
    rm -rf "${work:?}/bin"
    mkdir "$work/bin"
    tar -xzf "programs/$system.tar.gz" -C "$work/bin"
    for program in "$work/bin"/*; do
      echo "bin/${program##*/}" >> "$work/wanted"
      cmp "$program" "$folder/bin/${program##*/}" || fault "$name has another ${program##*/}"
    done
    echo bridge/bin/asb >> "$work/wanted"
    cmp "$work/bin/asb" "$folder/bridge/bin/asb" || fault "$name has another program for ASB Bridge"
  fi
  LC_ALL=C sort -o "$work/wanted" "$work/wanted"
  (cd "$folder" && find . ! -type d | sed 's#^\./##' | LC_ALL=C sort) > "$work/found"
  diff "$work/wanted" "$work/found" || fault "$name has other files (< is missing, > is too much)"
  while read -r file; do
    [ "$file" != src/build.txt ] || continue
    cmp "$file" "$folder/$file" || fault "$name has another $file"
  done < "$work/files"
  [ "$(cat "$folder/src/build.txt")" = "$stamp" ] || fault "$name has not the build of this commit"
  # The programs have their own check.
  private=$(cd "$folder" && xargs grep -noE '/(home|Users)/[A-Za-z0-9._-]+' < "$work/files" | grep -vE '/home/linuxbrew$' | tr '\n' ' ')
  [ -z "$private" ] || fault "$name has private paths: $private"
}

# The build starts the unpacked program of this folder, which can be older than the archives.
rm -rf dist bin bridge/bin
npm run --silent build || fault 'the build of the packages (see above)'
(cd dist && sha256sum --check --quiet SHA256SUMS) || fault 'dist/SHA256SUMS'
for type in x64:amd64:x86_64 arm64:arm64:aarch64; do
  system=linux-${type%%:*} debian=${type#*:} rpm=${type##*:}
  debian=${debian%:*}
  for file in "asb-$version-$system.tar.gz" "asb_${version}_$debian.deb" "asb-$version-1.$rpm.rpm"; do
    case $file in *.rpm)
      if ! command -v rpmbuild >/dev/null; then
        echo "NOT CHECKED: $file needs rpmbuild"
        continue
      fi ;;
    esac
    if [ ! -f "dist/$file" ]; then
      fault "dist/$file is missing"
      continue
    fi
    tree=$work/$file
    mkdir "$tree"
    case $file in
      *.tar.gz) tar -xzf "dist/$file" -C "$tree" && folder=$tree/asb-$version ;;
      *.deb) dpkg-deb -x "dist/$file" "$tree" && folder=$tree/usr/lib/asb ;;
      *.rpm) rpm2cpio "dist/$file" | (cd "$tree" && cpio --quiet -idm) && folder=$tree/usr/lib/asb ;;
    esac
    package "$file" "$folder" "$system"
    rm -rf "$tree"
  done
done
[ -f dist/PKGBUILD ] || fault 'dist/PKGBUILD is missing'

node -p 'JSON.parse(fs.readFileSync(0, "utf8"))[0].files.map((file) => file.path).join("\n")' > "$work/found" <<PACK
$(npm pack --dry-run --json --ignore-scripts --offline 2>/dev/null)
PACK
LC_ALL=C sort -o "$work/found" "$work/found"
cat "$work/files" "$work/programs" | LC_ALL=C sort | diff - "$work/found" || fault 'npm packs other files (< is missing, > is too much)'
if [ -n "$npm_file" ]; then
  mkdir "$work/npm"
  tar -xzf "$npm_file" -C "$work/npm"
  package "${npm_file##*/}" "$work/npm/package"
fi

echo "$faults faults"
[ "$faults" = 0 ]
