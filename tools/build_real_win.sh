#!/bin/sh
# Build apps/hello-windows/realwin.exe and realwin_dll.dll — REAL
# compiled Win32 PEs (zig cc targeting x86_64-windows-gnu with
# mingw-w64 headers, no CRT). The exe imports KERNEL32/USER32/GDI32/
# ADVAPI32 (WriteFile, CreateFileA, heap, registry, Win32 message loop,
# WndProc, TextOutA, ExitProcess) and dynamically loads realwin_dll.dll
# via LoadLibraryA/GetProcAddress; the DLL has a real DllMain and
# exported functions. Needs zig (https://ziglang.org). Both binaries
# are checked in so CI does not need zig.
set -eu
cd "$(dirname "$0")/.."
ZIG="${ZIG:-zig}"
ZIGDIR="${ZIGDIR:-$(dirname "$(command -v "$ZIG")")}"
"$ZIG" cc -target x86_64-windows-gnu -O2 -fno-stack-protector -nostdlib \
    -isystem "$ZIGDIR/lib/libc/include/any-windows-any" \
    -Wl,-e,entry -Wl,--subsystem,console \
    -o apps/hello-windows/realwin.exe apps/hello-windows/realwin.c \
    -lkernel32 -luser32 -lgdi32 -ladvapi32
"$ZIG" cc -target x86_64-windows-gnu -O2 -fno-stack-protector -nostdlib \
    -isystem "$ZIGDIR/lib/libc/include/any-windows-any" \
    -shared -Wl,-e,DllMain \
    -o apps/hello-windows/realwin_dll.dll apps/hello-windows/realwin_dll.c \
    -lkernel32
ls -l apps/hello-windows/realwin.exe apps/hello-windows/realwin_dll.dll
