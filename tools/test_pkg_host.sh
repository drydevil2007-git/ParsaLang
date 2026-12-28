#!/bin/sh
# Host tests for the package code (inflate.rs + xz.rs + pkg.rs,
# milestones 19 and 23). The included modules are the exact kernel
# sources; Cargo supplies the no_std zstd-codec decoder dependency.
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
mkdir -p "$TMP/src"
cat > "$TMP/Cargo.toml" <<'EOF'
[package]
name = "parsaos-pkg-host-test"
version = "0.0.0"
edition = "2021"
[dependencies]
zstd-codec = { version = "0.11", default-features = false }
EOF
cat > "$TMP/src/lib.rs" <<EOF
extern crate alloc;
#[path = "$PWD/kernel/arch/aarch64/src/inflate.rs"]
mod inflate;
#[path = "$PWD/kernel/arch/aarch64/src/xz.rs"]
mod xz;
#[path = "$PWD/kernel/arch/aarch64/src/pkg.rs"]
mod pkg;
EOF
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --manifest-path "$TMP/Cargo.toml" --release
