# Read by build-programs.sh and check-programs.sh, which set `root`.

# run_in <image> <setup> <command>: two shell texts, in the folder of this repository. The container has the Rust of this PC, and its crates are in
# /cargo, so that no path of this PC comes into a program. With ASB_RELEASE_HERE=1 the command runs on this PC with no container and no setup. That is
# only for a trial: such programs are for the C library of this PC.
run_in() {
  echo "== $1: $3" >&2
  if [ "${ASB_RELEASE_HERE:-}" = 1 ]; then
    (cd "$root" && sh -euc "$3")
    return
  fi
  toolchain=$(rustc --version)
  toolchain=${toolchain#rustc }
  toolchain=${toolchain%% *}-$(uname -m)-unknown-linux-gnu
  # The compiler of a musl system is another one.
  case $1 in alpine:*) toolchain=${toolchain%gnu}musl ;; esac
  mkdir -p "$root/rust/target/cargo"
  # --init: a stopped engine is gone only when its new parent waits for it.
  docker run --rm --init -v "$root:/asb" -v "$root/rust/target/cargo:/cargo" -v "${RUSTUP_HOME:-$HOME/.rustup}/toolchains:/toolchains:ro" \
    -w /asb -e CARGO_HOME=/cargo -e DEBIAN_FRONTEND=noninteractive "$1" \
    sh -euc "umask 022; PATH=/toolchains/$toolchain/bin:\$PATH; $2; $3"
}
