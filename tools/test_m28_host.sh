#!/bin/sh
# Host tests for M28 modules: network protocol encode/decode
# (Ethernet/ARP/IPv4/ICMP/UDP/DNS/TCP/HTTP/URL) and the HTML subset
# parser + line layout. Uses the exact kernel sources (no_std + alloc)
# compiled for the host.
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
name = "parsaos-m28-host-test"
version = "0.0.0"
edition = "2021"
TOML
cat > "$TMP/src/lib.rs" <<RS
extern crate alloc;
#[path = "$ROOT/kernel/arch/aarch64/src/netstack.rs"]
mod netstack;
#[path = "$ROOT/kernel/arch/aarch64/src/browser.rs"]
mod browser;
RS
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --manifest-path "$TMP/Cargo.toml" --release
