#!/bin/sh
# Build apps/hello-windows/realwin.exe — a REAL compiled Win32 PE
# (zig cc targeting x86_64-windows-gnu with mingw-w64 headers, no CRT,
# only KERNEL32/USER32/GDI32 imports: WriteFile, CreateFileA, heap,
# RegisterClassExA/CreateWindowExA, GetMessageA/TranslateMessage/
# DispatchMessageA, WndProc callback, TextOutA, ExitProcess).
# Needs zig (https://ziglang.org). The 7.7 KB binary is checked in so
# CI does not need zig.
set -eu
cd "$(dirname "$0")/.."
ZIG="${ZIG:-zig}"
ZIGDIR="${ZIGDIR:-$(dirname "$(command -v "$ZIG")")}"
"$ZIG" cc -target x86_64-windows-gnu -O2 -fno-stack-protector -nostdlib \
    -isystem "$ZIGDIR/lib/libc/include/any-windows-any" \
    -Wl,-e,entry -Wl,--subsystem,console \
    -o apps/hello-windows/realwin.exe apps/hello-windows/realwin.c \
    -lkernel32 -luser32 -lgdi32
ls -l apps/hello-windows/realwin.exe
