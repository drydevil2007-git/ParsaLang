#!/usr/bin/env python3
"""Milestone 20+22 QEMU test: x86_64 glass desktop + PE loader.

Boots with std VGA, asserts serial: Bochs VBE desktop ready,
embedded hello.exe (PE32+) imports resolved to Win32 stubs,
WriteConsoleA output, ExitProcess code 42; then types "hi" +
Enter via QMP sendkey (PS/2 IRQ1) and checks [kbd] echo.
Saves screenshot (default ~/workspace/your_files/parsaos-m20.png).
"""
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/x86_64-unknown-none/release/parsaos-x86_64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/parsaos-m20.png")
SOCK = "/tmp/parsaos-qmp-x86.sock"
PPM = "/tmp/parsaos-screen-x86.ppm"
LOG = os.path.join(HERE, "qemu-desktop.log")
sys.path.insert(0, os.path.join(HERE, "../aarch64"))
from screenshot import ppm_to_png  # noqa: E402


class Qmp:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(path)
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
        time.sleep(3.0)
        q = Qmp(SOCK)
        for k in ("h", "i", "ret"):
            q.sendkey(k)
        time.sleep(1.5)
        q.execute("screendump", {"filename": PPM})
        time.sleep(0.5)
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
        "[pe] imports from kernel32.dll",
        "[pe]   WriteConsoleA -> stub",
        "[pe]   ExitProcess -> stub",
        "[win32] Hello from a Windows EXE on ParsaOS!",
        "[pe] hello.exe exited with code 42",
        "[kbd] hi",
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
