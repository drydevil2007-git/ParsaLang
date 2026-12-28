#!/usr/bin/env python3
"""Boot ParsaOS with virtio tablet + keyboard, inject pointer events
via QMP input-send-event (absolute coordinates, 0..32767), capture
serial log + screenshot.

The tablet is listed BEFORE the keyboard on the QEMU command line on
purpose: the kernel must tell the two virtio-input devices apart by
config-space EV_BITS, not by scan order.

Sequence (framebuffer 1280x720; milestone-13 desktop superseded the
milestone-8 click button this test originally drove):
  move to (900, 120), click   -> viewer focused/raised, drag starts
  move to (940, 150), release -> viewer dragged to (730, 134)
  move to (300, 70), click    -> terminal focused
  move to (520, 300)          -> cursor parked in terminal, screenshot
Expected serial evidence:
  mouse: virtio-tablet 'QEMU Virtio Tablet' ... abs x 0..32767 y 0..32767
  [mouse] move (900, 120) / click at (900, 120)
  [gui] focus viewer (id 2), drag end viewer ... -> (730, 134)
  [gui] focus terminal (id 1)
Screenshot saved to ~/workspace/your_files/parsaos-m8.png by default
(the historical docs/screenshot-m8.png is kept as-is).
Exits non-zero if any check fails.
"""
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/parsaos-m8.png")
SOCK = "/tmp/parsaos-qmp-mouse.sock"
PPM = "/tmp/parsaos-screen-mouse.ppm"
LOG = os.path.join(HERE, "qemu-mouse.log")
FB_W, FB_H = 1280, 720

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402


class Qmp:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(path)
        self.sock.settimeout(5)
        self.buf = b""
        self._read_msg()  # greeting
        self.execute("qmp_capabilities")

    def _read_msg(self):
        while b"\n" not in self.buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("QMP socket closed")
            self.buf += chunk
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line)

    def execute(self, command, arguments=None):
        req = {"execute": command}
        if arguments is not None:
            req["arguments"] = arguments
        self.sock.sendall((json.dumps(req) + "\n").encode())
        while True:
            msg = self._read_msg()
            if "return" in msg or "error" in msg:
                if "error" in msg:
                    raise RuntimeError(f"QMP {command}: {msg['error']}")
                return msg["return"]
            # else: asynchronous event, keep reading

    def move(self, x, y):
        """Boot ParsaOS with virtio tablet + keyboard, inject pointer events
via QMP input-send-event (absolute coordinates, 0..32767), capture
serial log + screenshot.

The tablet is listed BEFORE the keyboard on the QEMU command line on
purpose: the kernel must tell the two virtio-input devices apart by
config-space EV_BITS, not by scan order.

Sequence (framebuffer 1280x720; milestone-13 desktop superseded the
milestone-8 click button this test originally drove):
  move to (900, 120), click   -> viewer focused/raised, drag starts
  move to (940, 150), release -> viewer dragged to (730, 134)
  move to (300, 70), click    -> terminal focused
  move to (520, 300)          -> cursor parked in terminal, screenshot
Expected serial evidence:
  mouse: virtio-tablet 'QEMU Virtio Tablet' ... abs x 0..32767 y 0..32767
  [mouse] move (900, 120) / click at (900, 120)
  [gui] focus viewer (id 2), drag end viewer ... -> (730, 134)
  [gui] focus terminal (id 1)
Screenshot saved to ~/workspace/your_files/parsaos-m8.png by default
(the historical docs/screenshot-m8.png is kept as-is).
Exits non-zero if any check fails.
"""
        # NB: no "device" field — QEMU 8.2 crashes looking it up with
        # -display none; absolute events route to the tablet anyway.
        self.execute("input-send-event", {
            "events": [
                {"type": "abs", "data": {
                    "axis": "x", "value": round(x * 32767 / (FB_W - 1))}},
                {"type": "abs", "data": {
                    "axis": "y", "value": round(y * 32767 / (FB_H - 1))}},
            ],
        })
        time.sleep(0.35)

    def btn(self, down, button="left"):
        self.execute("input-send-event", {
            "events": [{"type": "btn", "data": {
                "down": down, "button": button}}],
        })
        time.sleep(0.35)

    def click(self, button="left"):
        for down in (True, False):
            self.execute("input-send-event", {
                "events": [{"type": "btn", "data": {
                    "down": down, "button": button}}],
            })
            time.sleep(0.35)


def main():
    for p in (SOCK, PPM):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device",
        "-display", "none",
        "-serial", f"file:{LOG}", "-qmp", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(2.5)  # boot + heap test + input/gui init
        qmp = Qmp(SOCK)
        qmp.move(900, 120)        # viewer titlebar
        qmp.btn(True)             # focus/raise + drag start
        qmp.move(940, 150)        # drag (clamped at right edge)
        qmp.btn(False)            # drag end -> viewer at (730, 134)
        qmp.move(300, 70)         # terminal titlebar
        qmp.click()               # focus terminal
        qmp.move(520, 300)       # park cursor for the screenshot
        time.sleep(0.8)
        qmp.execute("screendump", {"filename": PPM})
        time.sleep(0.5)
        qmp.execute("quit")
        time.sleep(0.5)
        proc.wait(timeout=10)
    finally:
        if proc.poll() is None:
            proc.kill()
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    with open(LOG, encoding="utf-8", errors="replace") as f:
        log = f.read()
    print(log, end="")
    checks = [
        "mouse: virtio-tablet 'QEMU Virtio Tablet'",
        "[mouse] move (900, 120)",
        "[mouse] click at (900, 120)",
        "[gui] focus viewer (id 2)",
        "[gui] drag end viewer at (940, 150) -> (730, 134)",
        "[gui] focus terminal (id 1)",
        "[mouse] move (520, 300)",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed or (w, h) != (FB_W, FB_H):
        print(f"mouse test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("mouse test: PASS")


if __name__ == "__main__":
    main()
