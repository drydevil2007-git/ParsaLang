#!/bin/sh
# Host tests for M27 modules: SHA-256, RSA verify, SQL database,
# signed license dongle and PDF renderer. Uses the exact kernel
# sources (no_std + alloc) compiled for the host.
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
case "$(uname -s)" in MINGW*|MSYS*) TMP="$(cygpath -m "$TMP")";; esac
ROOT="$PWD"
case "$(uname -s)" in MINGW*|MSYS*) ROOT="$(cygpath -m "$ROOT")";; esac
mkdir -p "$TMP/src"
cp kernel/arch/aarch64/src/font_fa.rs "$TMP/src/font_fa.rs"
cp -r kernel/arch/aarch64/src/font_fa "$TMP/src/font_fa"
cat > "$TMP/Cargo.toml" <<'TOML'
[package]
name = "parsaos-m27-host-test"
version = "0.0.0"
edition = "2021"
TOML
cat > "$TMP/src/lib.rs" <<RS
extern crate alloc;
#[path = "$ROOT/kernel/arch/aarch64/src/sha256.rs"]
mod sha256;
#[path = "$ROOT/kernel/arch/aarch64/src/rsa.rs"]
mod rsa;
#[path = "$ROOT/kernel/arch/aarch64/src/db.rs"]
mod db;
#[path = "$ROOT/kernel/arch/aarch64/src/dongle.rs"]
mod dongle;
mod font_fa;
#[path = "$ROOT/kernel/text/rtl.rs"]
mod rtl;
#[path = "$ROOT/kernel/arch/aarch64/src/print.rs"]
mod print;
RS
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --manifest-path "$TMP/Cargo.toml" --release
