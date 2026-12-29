#!/bin/sh
# Builds the release programs of one system and writes programs/<system>.tar.gz: build-programs.sh <system>
# The systems of Linux and Windows need Docker, a Mac builds its own one. .github/workflows/programs.yml has the Rust toolchains.
set -eu
umask 022
system=$1
root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
. "$root/rust/release/run-in.sh"

# Each program reads its version from rust/Cargo.toml.
package=$(sed -n 's/^  "version": "\(.*\)",$/\1/p' "$root/package.json")
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/rust/Cargo.toml")
if [ "$version" != "$package" ]; then
  echo "rust/Cargo.toml has the version $version, and package.json has $package." >&2
  exit 1
fi

programs=$root/rust/target/programs/$system
rm -rf "$programs"
mkdir -p "$programs"

# build <image> <setup> <Rust target> <cargo arguments>. Each image has its own build folder, because C code of one C library does not fit another one.
# rust/Cargo.toml says what the two profiles `fast` and `release` are for.
profile=fast
build() {
  output=rust/target/release-$(echo "$1" | tr : -)
  run_in "$1" "$2" "rustc --version; cd rust; ${CARGO:-cargo} build --profile $profile --locked --target $3 --target-dir ../$output $4"
  output=$root/$output/$3/$profile
}

# The C library decides the oldest Linux that can start a program: the one of `asb` and `asb-tray` is that of the official Node.js builds (glibc 2.28).
# Alpine 3.20 has the same GTK 4.14 and Libadwaita 1.5 as Ubuntu 24.04, so a newer function stops the link of a board.
el8() { build almalinux:8 'dnf -y install gcc glib2-devel; ldd --version | head -n 1; pkg-config --modversion glib-2.0' "$1" "$2"; }
# The image of Ubuntu has no certificates, and cargo needs them for the crates.
ubuntu() { build ubuntu:24.04 "apt-get update; apt-get install -y ca-certificates $1; ldd --version | head -n 1" "$2" "$3"; }
alpine() { build alpine:3.20 "apk add $1; apk list --installed musl" "$2" "$3"; }
musl_flags() { echo "--config 'target.$1.rustflags=[\"-C\", \"target-feature=$2crt-static\"]'"; }

case $system in
  linux-x64*) processor=x86_64 ;;
  linux-arm64*) processor=aarch64 ;;
esac
case $system in
  linux-x64 | linux-arm64)
    names='asb asb-board asb-musl asb-tray'
    gnu=$processor-unknown-linux-gnu musl=$processor-unknown-linux-musl
    el8 "$gnu" '-p asb -p asb-tray'
    cp "$output/asb" "$output/asb-tray" "$programs"
    ubuntu 'gcc libgtk-4-dev libadwaita-1-dev; pkg-config --modversion gtk4 libadwaita-1' "$gnu" '-p asb-board'
    cp "$output/asb-board" "$programs"
    profile=release
    alpine 'gcc musl-dev' "$musl" "$(musl_flags "$musl" +) -p asb"
    cp "$output/asb" "$programs/asb-musl"
    ;;
  linux-x64-musl | linux-arm64-musl)
    names='asb asb-board asb-tray'
    musl=$processor-unknown-linux-musl
    alpine 'gcc musl-dev' "$musl" "$(musl_flags "$musl" +) -p asb"
    cp "$output/asb" "$programs"
    alpine 'gcc musl-dev gtk4.0-dev libadwaita-dev; pkg-config --modversion gtk4 libadwaita-1' "$musl" "$(musl_flags "$musl" -) -p asb-board -p asb-tray"
    cp "$output/asb-board" "$output/asb-tray" "$programs"
    ;;
  win32-x64)
    names='asb.exe asb-board.exe asb-tray.exe'
    run_in ubuntu:24.04 'apt-get update; apt-get install -y binutils-mingw-w64-x86-64' 'sh rust/release/windows/make-libraries.sh rust/target/windows-libraries'
    # The names with the target leave the build scripts alone, which run on Linux. Only the form with `-` wins against the other one of a caller.
    libraries='$PWD/target/windows-libraries'
    CARGO="env PKG_CONFIG_SYSROOT_DIR_x86_64-pc-windows-gnu=\"$libraries\" PKG_CONFIG_LIBDIR_x86_64-pc-windows-gnu=\"$libraries\" ${CARGO:-cargo}"
    ubuntu 'gcc gcc-mingw-w64-x86-64 pkgconf' x86_64-pc-windows-gnu '-p asb -p asb-board -p asb-tray'
    cp "$output/asb.exe" "$output/asb-board.exe" "$output/asb-tray.exe" "$programs"
    ;;
  darwin-x64 | darwin-arm64)
    names=asb
    case $system in *x64) target=x86_64-apple-darwin ;; *) target=aarch64-apple-darwin ;; esac
    # A panic text has the path of its crate, and the one of the user is private.
    CARGO_HOME=/tmp/asb-cargo cargo build --manifest-path "$root/rust/Cargo.toml" --profile "$profile" --locked --target "$target" -p asb
    cp "$root/rust/target/$target/$profile/asb" "$programs"
    ;;
  *) echo "ASB has no programs for this system: $system" >&2; exit 2 ;;
esac

# The form that asb_core::machine_update and the scripts of 1.x can unpack. Nothing of this PC and no time is in it, so two runs give the same bytes.
archive=$root/programs/$system.tar.gz
mkdir -p "$root/programs"
tar=$(command -v gtar || command -v tar)
"$tar" --format=ustar --mode=0755 --owner=0 --group=0 --numeric-owner --mtime=@0 -C "$programs" -cf "$programs.tar" $names
gzip -9n < "$programs.tar" > "$archive"
rm "$programs.tar"
echo "$archive"
