#!/usr/bin/env bash
# Collect the licence notices of every Rust crate in the application.
#
#   scripts/third-party-licenses.sh      → out/app/THIRD-PARTY-LICENSES.txt
#   OUT=dir scripts/third-party-licenses.sh
#
# The device binary links the crates below statically and embeds the frontend,
# and MIT, BSD, ISC and Apache-2.0 require their notices to travel with it.
# Needs cargo-about: cargo install --locked cargo-about@0.9.3 --features cli
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
OUT=${OUT:-$ROOT/out/app}
CONF=$ROOT/ci/licenses
version=$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n1)

notices() { # manifest target
    cargo about generate --locked --fail --config "$CONF/about.toml" \
        --manifest-path "$1" --target "$2" --workspace "$CONF/about.hbs"
}

mkdir -p "$OUT"
out=$OUT/THIRD-PARTY-LICENSES.txt
{
    echo "RustKVM $version: third-party licences"
    echo
    echo "RustKVM is GPL-2.0-only (see LICENSE). rustkvm_app also contains the Rust"
    echo "standard library (MIT OR Apache-2.0, https://github.com/rust-lang/rust) and"
    echo "the crates below. SOURCES.md in the source archive lists the firmware parts."
    echo
    echo "PART 1: device application"
    echo
    notices "$ROOT/Cargo.toml" aarch64-unknown-linux-gnu
    echo "PART 2: web frontend"
    echo
    notices "$ROOT/crates/rkvm-web/Cargo.toml" wasm32-unknown-unknown
} >"$out"
echo "==> $out"
