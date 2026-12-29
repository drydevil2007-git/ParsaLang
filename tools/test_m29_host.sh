#!/bin/sh
# Host tests for M29 modules: PCM sine tone synthesis (audio.rs) and
# USB HID boot-protocol keyboard report decoding (usbhid.rs). Uses the
# exact kernel sources (no_std + alloc) compiled for the host.
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
case "$(uname -s)" in MINGW*|MSYS*) TMP="$(cygpath -m "$TMP")";; esac
ROOT="$PWD"
case "$(uname -s)" in MINGW*|MSYS*) ROOT="$(cygpath -m "$ROOT")";; esac
mkdir -p "$TMP/src"
cat > "$TMP/Cargo.toml" <<'TOML'
[package]
name = "parsaos-m29-host-test"
version = "0.0.0"
edition = "2021"
TOML
cat > "$TMP/src/lib.rs" <<RS
extern crate alloc;
#[path = "$ROOT/kernel/arch/aarch64/src/audio.rs"]
mod audio;
#[path = "$ROOT/kernel/arch/aarch64/src/usbhid.rs"]
mod usbhid;
RS
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --manifest-path "$TMP/Cargo.toml" --release
