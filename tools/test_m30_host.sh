#!/bin/sh
# Host tests for M30 modules: App Store catalog parsing/search
# (store.rs) and signed system-update bundle verification + rollback
# state (update.rs, using the real rsa/sha256 modules). The update
# fixtures are rebuilt first so the signed-bundle vector test runs.
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
case "$(uname -s)" in MINGW*|MSYS*) TMP="$(cygpath -m "$TMP")";; esac
ROOT="$PWD"
case "$(uname -s)" in MINGW*|MSYS*) ROOT="$(cygpath -m "$ROOT")";; esac
python3 tools/build_updates.py >/dev/null
mkdir -p "$TMP/src"
cat > "$TMP/Cargo.toml" <<'TOML'
[package]
name = "parsaos-m30-host-test"
version = "0.0.0"
edition = "2021"
TOML
cat > "$TMP/src/lib.rs" <<RS
extern crate alloc;
#[path = "$ROOT/kernel/arch/aarch64/src/sha256.rs"]
mod sha256;
#[path = "$ROOT/kernel/arch/aarch64/src/rsa.rs"]
mod rsa;
#[path = "$ROOT/kernel/arch/aarch64/src/update.rs"]
mod update;
#[path = "$ROOT/kernel/arch/aarch64/src/store.rs"]
mod store;
RS
export PATH="$HOME/.cargo/bin:$PATH"
export PARSA_UPDATE_BUNDLE="$ROOT/apps/updates/parsaos-0.23.pupd"
cargo test --manifest-path "$TMP/Cargo.toml" --release
