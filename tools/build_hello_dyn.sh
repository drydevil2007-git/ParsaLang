#!/bin/sh
# Build the M25 dynamic-linking fixtures in apps/hello-dyn/:
#   libparsa-base.so  (seeded /usr/lib/libparsa-base.so)
#   libparsa.so       (seeded /lib/libparsa.so, DT_NEEDED base)
#   hello-dyn.elf     (seeded /hello-dyn.elf, PT_INTERP +
#                      DT_NEEDED libparsa.so)
#
# Needs clang + ld.lld (no cross libc: everything is freestanding,
# raw Linux syscalls in the program). --build-id=none + -s keep the
# checked-in binaries small and reproducible: same clang/lld
# version, same bytes. The PT_INTERP names the usual glibc loader
# path on purpose: ParsaOS does not ship it, the kernel dynamic
# linker (elf.rs) does the loading itself.
set -eu
cd "$(dirname "$0")/.."
OUT=apps/hello-dyn
COMMON="--target=aarch64-linux-gnu -O2 -fno-stack-protector -fno-builtin -nostdlib -fuse-ld=lld -Wl,--build-id=none -Wl,-z,max-page-size=4096 -Wl,-s"

# shellcheck disable=SC2086
clang $COMMON -fPIC -shared -Wl,-soname,libparsa-base.so \
    -o $OUT/libparsa-base.so $OUT/libparsa_base.c
# shellcheck disable=SC2086
clang $COMMON -fPIC -shared -Wl,-soname,libparsa.so \
    -o $OUT/libparsa.so $OUT/libparsa.c -L$OUT -lparsa-base
# shellcheck disable=SC2086
clang $COMMON -fPIE -Wl,--dynamic-linker,/lib/ld-linux-aarch64.so.1 \
    -Wl,-e,_start \
    -o $OUT/hello-dyn.elf $OUT/hello_dyn.c -L$OUT -lparsa
ls -l $OUT/hello-dyn.elf $OUT/libparsa.so $OUT/libparsa-base.so
