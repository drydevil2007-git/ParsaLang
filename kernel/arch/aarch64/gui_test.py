#!/usr/bin/env python3
"""Milestone 13 QEMU test: GUI window manager, mouse, ramfs shell, viewer.

Boots ParsaOS with the virtio tablet listed BEFORE the keyboard (the
driver must tell them apart by config-space EV_BITS), drives pointer
events through QMP and keyboard events through the HMP `sendkey`
monitor command, asserts serial evidence, and saves a screenshot.

Checks:
  - boot log distinguishes mouse vs keyboard despite command-line order
  - mouse click focuses the viewer, titlebar drag moves it (clamped to
    the screen edges), X closes it
  - terminal accepts `help`, `ls`, `cat /notes/fa.txt`, Persian `echo`,
    `open /notes/fa.txt` (reopens viewer), `write`/`cat`, `windows`,
    `uname`, `uptime`
  - terminal window can be dragged
  - screenshot saved to docs/screenshot-m13.png (1280x720)
"""
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
DOCS = os.path.join(HERE, "../../../docs/screenshot-m13.png")
OUT = sys.argv[1] if len(sys.argv) > 1 else DOCS
SOCK = "/tmp/parsaos-qmp-m13.sock"
PPM = "/tmp/parsaos-screen-m13.ppm"
LOG = os.path.join(HERE, "qemu-gui.log")
FB_W, FB_H = 1280, 720

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402


class Qmp:
    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(path)
        self.sock.settimeout(10)
        self.buf = b""
        self._read_msg()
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

    def move(self, x, y, delay=0.45):
        self.execute("input-send-event", {
            "events": [
                {"type": "abs", "data": {
                    "axis": "x", "value": round(x * 32767 / (FB_W - 1))}},
                {"type": "abs", "data": {
                    "axis": "y", "value": round(y * 32767 / (FB_H - 1))}},
            ],
        })
        time.sleep(delay)

    def btn(self, down, button="left", delay=0.4):
        self.execute("input-send-event", {
            "events": [{"type": "btn", "data": {"down": down, "button": button}}],
        })
        time.sleep(delay)

    def click(self, button="left"):
        self.btn(True, button)
        self.btn(False, button)

    def sendkey(self, keys, delay=0.14):
        self.execute("human-monitor-command", {"command-line": f"sendkey {keys}"})
        time.sleep(delay)


KEYMAP = {" ": "spc", "/": "slash", ".": "dot", "-": "minus", "\n": "ret"}


def main():
    for p in (SOCK, PPM):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        # Tablet first on purpose: kernel must classify by EV_BITS.
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device",
        "-display", "none",
        "-serial", f"file:{LOG}", "-qmp", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(2.8)  # boot + heap + gui init
        q = Qmp(SOCK)

        def type_text(text):
            for ch in text:
                q.sendkey(KEYMAP.get(ch, ch))

        def command(text):
            type_text(text + "\n")
            time.sleep(0.9)

        def echo_fa(prefix):
            type_text(prefix)
            q.sendkey("alt-shift", 0.25)      # EN -> FA
            for key in ("s", "g", "h", "l"):  # سلام
                q.sendkey(key)
            q.sendkey("spc")
            for key in ("n", "k", "d", "h"):  # دنیا
                q.sendkey(key)
            q.sendkey("ret")
            time.sleep(0.9)
            q.sendkey("alt-shift", 0.25)      # FA -> EN

        # 1. Click viewer titlebar -> focus/raise; drag it (clamped at right).
        q.move(900, 120)
        q.click()
        q.btn(True)
        q.move(940, 150)
        q.btn(False)

        # 2. Close the viewer via its X box (now at window 730,134 + w550).
        q.move(1262, 148)
        q.click()

        # 3. Click terminal to focus it.
        q.move(300, 70)
        q.click()

        # 4. Shell commands via keyboard.
        command("help")
        command("ls")
        command("cat /notes/fa.txt")
        echo_fa("echo ")
        command("open /notes/fa.txt")
        command("write /notes/hello.txt hi-parsa")
        command("cat /notes/hello.txt")
        command("windows")
        command("uname")
        command("uptime")

        # 5. Drag terminal window a bit so the screenshot shows both moved.
        q.move(300, 70)
        q.btn(True)
        q.move(340, 100)
        q.btn(False)
        time.sleep(0.6)

        q.move(520, 300)  # park cursor inside terminal for the screenshot
        time.sleep(0.8)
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
        "mouse: virtio-tablet 'QEMU Virtio Tablet' at",
        "keyboard: virtio-input 'QEMU Virtio Keyboard' at",
        "ramfs: 15 files seeded",
        "ramfs: 15 files seeded",
        "gui: terminal window id=1 620x470, viewer id=2 550x420",
        "[mouse] move (900, 120)",
        "[mouse] click at (900, 120)",
        "[gui] focus viewer (id 2)",
        "[gui] drag start viewer at (900, 120)",
        "[gui] drag end viewer at (940, 150) -> (730, 134)",
        "[gui] close viewer (id 2)",
        "[gui] focus terminal (id 1)",
        "[shell] parsa> help",
        "[shell] ParsaOS shell commands:",
        "[shell] hello-parsa.deb  hello-tar.tar.gz  hello.elf  hello.parsa  hello.pbc  notes/  readme  samples/  welcome.txt",
        "[shell] hello-parsa.deb  hello-tar.tar.gz  hello.elf  hello.parsa  hello.pbc  notes/  readme  samples/  welcome.txt",
        "[shell] parsa> cat /notes/fa.txt",
        "[shell] سلام دنیا! این یک فایل فارسی است.",
        "[layout: FA]",
        "[shell] parsa> echo سلام دنیا",
        "[shell] سلام دنیا",
        "[shell] parsa> open /notes/fa.txt",
        "[shell] opened /notes/fa.txt in viewer",
        "[gui] viewer path=/notes/fa.txt (",
        "[shell] wrote /notes/hello.txt (8 bytes)",
        "[shell] hi-parsa",
        "[shell] terminal#1",
        "viewer#3",
        "[shell] ParsaOS 0.15 aarch64 (QEMU virt) gui+ramfs+shell+blk+parsavm",
        "[shell] up ",
        "[gui] drag start terminal at (300, 70)",
        "[gui] drag end terminal at (340, 100) -> (76, 88)",
        "tick 2",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed or (w, h) != (1280, 720):
        print(f"gui test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("gui test: PASS")


if __name__ == "__main__":
    main()
