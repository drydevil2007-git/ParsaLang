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
        if hasattr(socket, "AF_UNIX"):
            self.sock = socket.socket(socket.AF_UNIX)
            self.sock.connect(path)
        else:
            raise RuntimeError("no AF_UNIX")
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


def main():
    for p in (SOCK, PPM):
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
        time.sleep(3.5)
        q = Qmp(SOCK)
        for k in ("h", "i"):
            q.sendkey(k)
        time.sleep(1.2)
        q.execute("screendump", {"filename": PPM})
        time.sleep(0.5)
        q.sendkey("ret")
        time.sleep(1.5)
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
        "[pe] loaded DLL parsa_ui.dll at 0x1a0000000 (preferred 0x1b0000000, 1 DIR64 relocs, 1 imports, 1 exports)",
        "[win32] parsa_ui.dll: real PE DLL export running in ring 3 via Win32 syscall stubs!",
        "[pe] hello.exe loaded at 0x140000000 for ring 3",
        "[win32] Hello from a Windows EXE on ParsaOS!",
        "[pe] ExitProcess(42)",
        "[pe] hello.exe exited with code 42",
        "[win32] WriteConsoleA rejected invalid user pointer 0x40000000",
        "[pe] ring3 fault: #PF (vector 14) err 0x7",
        "-> process killed (user isolation OK)",
        "[pe] isolation.exe killed (exit code 0xc0000005)",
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
