#!/usr/bin/env python3
"""Boot ParsaOS with virtio tablet + keyboard, inject pointer events
via QMP input-send-event (absolute coordinates, 0..32767), capture
serial log + screenshot.

The tablet is listed BEFORE the keyboard on the QEMU command line on
purpose: the kernel must tell the two virtio-input devices apart by
config-space EV_BITS, not by scan order.

Sequence (framebuffer is 1280x720, button is x 860..1180, y 140..196
in the header since milestone 11 moved it out of the shell terminal):
  move to (200, 200), left click     -> outside, count stays 0
  move to (1020, 168) (button centre), left click x3 -> count=3
  move to (1040, 176), screenshot    -> cursor hovering the button,
                                        label reads "click me: 3"
Expected serial evidence:
  mouse: virtio-tablet 'QEMU Virtio Tablet' ... abs x 0..32767 y 0..32767
  [mouse] move (200, 200)
  [mouse] click at (200, 200) outside button, count=0
  [mouse] move (1020, 168)
  [mouse] click at (1020, 168) inside button, count=1   (then 2, 3)
Screenshots saved to ~/workspace/your_files/parsaos-m8.png and
docs/screenshot-m8.png by default.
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
        """Absolute move to framebuffer pixel (x, y)."""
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
        time.sleep(2.5)  # boot + heap test + input init
        qmp = Qmp(SOCK)
        qmp.move(200, 200)
        qmp.click()               # outside the button
        qmp.move(1020, 168)       # button centre
        qmp.click()
        qmp.click()
        qmp.click()               # count = 3
        qmp.move(1040, 176)       # hover, cursor visible on the button
        time.sleep(0.5)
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
    docs = os.path.join(HERE, "../../../docs/screenshot-m8.png")
    ppm_to_png(PPM, docs)
    print(f"screenshot: {docs} ({w}x{h})")
    with open(LOG, encoding="utf-8", errors="replace") as f:
        print(f.read(), end="")


if __name__ == "__main__":
    main()
