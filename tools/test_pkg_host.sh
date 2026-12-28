#!/bin/sh
# Host tests for the package code (inflate.rs + xz.rs + pkg.rs,
# milestones 19 and 23). All three modules are pure alloc-only
# logic with #[cfg(test)] suites; this wraps them in a tiny std
# crate by path inclusion and runs rustc --test, so the exact
# kernel sources are tested (stored/fixed/dynamic DEFLATE, gzip
# CRC, XZ/LZMA2 checks/resets/corruption, tar traversal/link
# rejection, .deb control parsing incl. xz members).
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/host_test.rs" <<EOF
extern crate alloc;
#[path = "$PWD/kernel/arch/aarch64/src/inflate.rs"]
mod inflate;
#[path = "$PWD/kernel/arch/aarch64/src/xz.rs"]
mod xz;
#[path = "$PWD/kernel/arch/aarch64/src/pkg.rs"]
mod pkg;
fn main() {}
EOF
export PATH="$HOME/.cargo/bin:$PATH"
rustc --edition 2021 --test -O -o "$TMP/host_test" "$TMP/host_test.rs"
"$TMP/host_test"
