#!/usr/bin/env python3
"""Milestone 20+22+26 QEMU test: x86_64 glass desktop, PE/DLL loader,
ring-3 user isolation and Win32 GUI window.

Boots with std VGA and asserts serial evidence:
  - Bochs VBE desktop ready
  - parsa_ui.dll loads as a real PE DLL at 0x1a0000000 (relocated from
    0x1b0000000 with one DIR64 fixup, one import, one export)
  - hello.exe runs at ring 3 and exits 42
  - isolation.exe: syscall rejects a kernel pointer, a direct ring-3
    write to kernel memory faults and kills only the process
  - wingui.exe calls the DLL export, creates a Win32 window, paints
    text, receives typed characters through WM_CHAR/TextOutW, and
    exits cleanly on Enter
Types "hi" + Enter via QMP sendkey (PS/2 IRQ1) and saves a 1280x720
screenshot (default docs/screenshot-m26.png).
"""
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/parsaos-x86_64-qemu")  # .multiboot stripped, see Makefile
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    HERE, "../../../docs/screenshot-m26.png")
SOCK = "/tmp/parsaos-qmp-x86.sock"
PPM = "/tmp/parsaos-screen-x86.ppm"
LOG = os.path.join(HERE, "qemu-desktop.log")
sys.path.insert(0, os.path.join(HERE, "../aarch64"))
from screenshot import ppm_to_png  # noqa: E402


class Qmp:
    def __init__(self, path):
        if not hasattr(socket, "AF_UNIX"):
            raise RuntimeError("no AF_UNIX")
        deadline = time.time() + 10.0
        while True:
            self.sock = socket.socket(socket.AF_UNIX)
            try:
                self.sock.connect(path)
                break
            except OSError:
                self.sock.close()
                if time.time() >= deadline:
                    raise
                time.sleep(0.05)
        self.sock.settimeout(10)
        self.buf = b""
        self._read()
        self.execute("qmp_capabilities")

    def _read(self):
        while b"\n" not in self.buf:
            self.buf += self.sock.recv(4096)
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line)

    def execute(self, command, arguments=None):
        req = {"execute": command}
        if arguments is not None:
            req["arguments"] = arguments
        self.sock.sendall((json.dumps(req) + "\n").encode())
        while True:
            msg = self._read()
            if "return" in msg or "error" in msg:
                if "error" in msg:
                    raise RuntimeError(f"QMP {command}: {msg['error']}")
                return msg["return"]

    def sendkey(self, keys, delay=0.25):
        self.execute("human-monitor-command", {"command-line": f"sendkey {keys}"})
        time.sleep(delay)


def wait_log(substr, timeout=15.0):
    t0 = time.time()
    while time.time() - t0 < timeout:
        if os.path.exists(LOG):
            with open(LOG, encoding="utf-8", errors="replace") as f:
                if substr in f.read():
                    return True
        time.sleep(0.1)
    return False


def main():
    for p in (SOCK, PPM, LOG):
        if os.path.exists(p):
            os.unlink(p)
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
    proc = subprocess.Popen([
        "qemu-system-x86_64", "-m", "512M", "-vga", "std",
        "-display", "none",
        "-serial", f"file:{LOG}", "-qmp", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        q = Qmp(SOCK)
        wait_log('CreateWindowExW "WinApp Demo"')
        time.sleep(0.3)
        for k in ("h", "i", "ret"):
            q.sendkey(k)
        wait_log('CreateWindowExA "RealWin Demo"')
        time.sleep(0.3)
        for k in ("h", "i", "ret"):
            q.sendkey(k)
        wait_log('CreateWindowExW "ParsaOS Win32 Demo"')
        time.sleep(0.3)
        for k in ("h", "i"):
            q.sendkey(k)
        time.sleep(1.0)
        q.execute("screendump", {"filename": PPM})
        time.sleep(0.5)
        q.sendkey("ret")
        wait_log("[pe] wingui.exe exited with code 0", 10)
        time.sleep(0.3)
        q.execute("quit")
        time.sleep(0.5)
        proc.wait(timeout=10)
        q.sock.close()
    finally:
        if proc.poll() is None:
            proc.kill()

    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    with open(LOG, encoding="utf-8", errors="replace") as f:
        log = f.read()
    print(log, end="")
    checks = [
        "ParsaOS x86_64: hello",
        "[desktop] x86_64 glass desktop ready 1280x720",
        "[pe] loaded DLL parsa_ui.dll at 0x1a0000000 (preferred 0x1b0000000, 1 DIR64 relocs, 1 imports, 1 exports, 0 forwarded)",
        "[pe] DllMain parsa_ui.dll (DLL_PROCESS_ATTACH) -> 1",
        "[win32] parsa_ui.dll: real PE DLL export running in ring 3 via Win32 syscall stubs!",
        "[pe] hello.exe loaded at 0x140000000 for ring 3",
        "[win32] Hello from a Windows EXE on ParsaOS!",
        "[pe] ExitProcess(42)",
        "[pe] hello.exe exited with code 42",
        "[win32] WriteConsoleA rejected invalid user pointer 0x40000000",
        "[pe] ring3 fault: #PF (vector 14) err 0x7",
        "-> process killed (user isolation OK)",
        "[pe] isolation.exe killed (exit code 0xc0000005)",
        "[pe] loaded DLL winlib.dll at 0x1a0010000 (preferred 0x1a0010000, 0 DIR64 relocs, 1 imports, 3 exports, 1 forwarded)",
        "[pe] winapp.exe loaded at 0x140000000 for ring 3",
        "[win32] winapp: start",
        "[win32] winapp.exe",
        "[win32] winapp: VirtualAlloc ok",
        "[win32] winapp: HeapAlloc ok",
        "[win32] CreateFileA \"parsa.txt\" disp 2 -> handle 0x100",
        "[win32] WriteFile(0x100, 15 bytes) -> 15 written (file now 15 bytes)",
        "[win32] ReadFile(0x100) -> 15 bytes",
        "[win32] win32 file data",
        "[win32] GetProcAddress(0x1a0010000, \"winlib_banner\") -> 0x1a0011000",
        "[win32] winlib.dll: named export via GetProcAddress",
        "[win32] winlib.dll: ordinal-only export called via IAT",
        "[win32] winapp: forwarded export works",
        "[win32] RegisterClassExW \"ParsaWinApp\" wndproc 0x140001000 -> atom 1",
        "[win32] CreateWindowExW \"WinApp Demo\" at 200,120 480x260 -> hwnd 1",
        "[win32] WndProc 0x140001000 bound to hwnd 1 (class \"ParsaWinApp\")",
        "[win32] DispatchMessageW hwnd 1 msg 0x102 wp 0x68 lp 0x1 -> WndProc 0x140001000",
        "[win32] winapp: WndProc got WM_CHAR",
        "[win32] WndProc returned 119",
        "[win32] winapp: done",
        "[pe] winapp.exe exited with code 0",
        "[pe] realwin.exe loaded at 0x140000000 for ring 3",
        "[win32] [realwin] Hello from a real compiled Win32 PE!",
        "[win32] [realwin] VirtualAlloc ok",
        "[win32] [realwin] HeapAlloc ok",
        "[win32] [realwin] file write ok",
        "[win32] [realwin] Registry ok",
        "[pe] loaded DLL realwin_dll.dll at 0x1a0020000",
        '[win32] LoadLibraryA "realwin_dll.dll" -> 0x1a0020000 (loaded)',
        "[win32] [realdll] DllMain PROCESS_ATTACH",
        "[pe] DllMain returned ",
        "[win32] [realwin] real DLL ok",
        "[win32] RegisterClassExA \"RealWinClass\"",
        "[win32] CreateWindowExA \"RealWin Demo\" at 100,100 420x220 -> hwnd 1",
        "[win32] TextOutA hdc=1 x=10 y=10 \"Hello from compiled C\"",
        "[win32] [realwin] WndProc WM_CHAR",
        "[pe] ExitProcess(7)",
        "[pe] realwin.exe exited with code 7",
        "[pe] wingui.exe loaded at 0x140000000 for ring 3",
        "[win32] CreateWindowExW \"ParsaOS Win32 Demo\" at 340,120 560x320 -> hwnd 1",
        "[win32] ShowWindow(hwnd 1, cmd 5)",
        "[win32] UpdateWindow(hwnd 1)",
        "[win32] TextOutW hdc=1 x=0 y=0 \"Ready. Type something and press Enter.\"",
        "[win32] TextOutW hdc=1 x=0 y=24 \"hi\"",
        "[win32] PostQuitMessage(0)",
        "[pe] ExitProcess(0)",
        "[pe] wingui.exe exited with code 0",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed or (w, h) != (1280, 720):
        print(f"x86 desktop test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("x86 desktop test: PASS")


if __name__ == "__main__":
    main()
