#!/bin/sh
# Build apps/hello-linux/hello.elf — the static aarch64 Linux test
# program seeded into ramfs as /hello.elf (ParsaOS milestone 18).
#
# Needs clang + ld.lld (no cross libc: the program is freestanding,
# raw Linux syscalls). Output is a static PIE (ET_DYN, PT_LOAD
# segments at small vaddrs, relocated by the ParsaOS ELF loader to
# its load bias). --build-id=none + -s keep the checked-in binary
# small and reproducible: same clang/lld version, same bytes.
set -eu
cd "$(dirname "$0")/.."
clang --target=aarch64-linux-gnu -O2 -fPIE -fvisibility=hidden \
    -fno-stack-protector -fno-builtin -nostdlib -fuse-ld=lld -static-pie \
    -Wl,-e,_start -Wl,--build-id=none -Wl,-z,max-page-size=4096 -Wl,-s \
    -o apps/hello-linux/hello.elf apps/hello-linux/hello.c
ls -l apps/hello-linux/hello.elf
