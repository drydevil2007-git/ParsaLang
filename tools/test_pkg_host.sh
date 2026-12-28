#!/bin/sh
# Host tests for the milestone-19 package code. This wraps the exact
# kernel sources in a tiny std crate and runs their cfg(test) suites.
set -eu
cd "$(dirname "$0")/.."
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
cat > "$TMP/host_test.rs" <<EOF
extern crate alloc;
#[path = "$PWD/kernel/arch/aarch64/src/inflate.rs"]
mod inflate;
mod ramfs {
    use alloc::collections::BTreeMap;
    use alloc::string::String;
    use alloc::vec::Vec;
    pub struct Ramfs { files: BTreeMap<String, Vec<u8>> }
    impl Ramfs {
        pub fn new() -> Self { Self { files: BTreeMap::new() } }
        pub fn read(&self, path: &str) -> Option<&[u8]> { self.files.get(path).map(|v| v.as_slice()) }
        pub fn put(&mut self, path: &str, data: &[u8]) { self.files.insert(path.into(), data.to_vec()); }
        pub fn paths(&self) -> Vec<String> { self.files.keys().cloned().collect() }
    }
}
#[path = "$PWD/kernel/arch/aarch64/src/pkg.rs"]
mod pkg;
EOF
cat > "$TMP/Cargo.toml" <<EOF
[package]
name = "parsaos-pkg-host-test"
version = "0.0.0"
edition = "2021"
[lib]
path = "host_test.rs"
[dependencies]
lzma-rust2 = { version = "0.27", default-features = false, features = ["xz"] }
zstd-codec = { version = "0.11", default-features = false }
EOF
export PATH="$HOME/.cargo/bin:$PATH"
cargo test --manifest-path "$TMP/Cargo.toml" --release
