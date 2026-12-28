#!/bin/sh
# Host tests for the milestone-19 package code (inflate.rs +
# pkg.rs). Both modules are pure alloc-only logic with #[cfg(test)]
# suites; this wraps them in a tiny std crate by path inclusion
# and runs rustc --test, so the exact kernel sources are tested
# (stored/fixed/dynamic DEFLATE, gzip CRC, tar traversal/link
# rejection, .deb control parsing, xz honest-error).
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/host_test.rs" <<EOF
extern crate alloc;
#[path = "$PWD/kernel/arch/aarch64/src/inflate.rs"]
mod inflate;
#[path = "$PWD/kernel/arch/aarch64/src/pkg.rs"]
mod pkg;
fn main() {}
EOF
export PATH="$HOME/.cargo/bin:$PATH"
rustc --edition 2021 --test -O -o "$TMP/host_test" "$TMP/host_test.rs"
"$TMP/host_test"
