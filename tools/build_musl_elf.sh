#!/bin/sh
# Build apps/hello-linux/musl.elf — a REAL musl libc static-PIE
# aarch64 Linux binary (stdio, malloc, file I/O, unlink) used to test
# ParsaOS against a real libc startup rather than raw-syscall fixtures.
# Needs zig (https://ziglang.org): zig bundles musl + compiler-rt.
# The resulting 38 KB binary is checked in so CI does not need zig.
set -eu
cd "$(dirname "$0")/.."
ZIG="${ZIG:-zig}"
"$ZIG" cc --target=aarch64-linux-musl -O2 -fPIE -pie -s \
    -o apps/hello-linux/musl.elf apps/hello-linux/musl.c
ls -l apps/hello-linux/musl.elf
