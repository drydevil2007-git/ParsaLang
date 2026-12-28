#!/usr/bin/env python3
"""Milestone 15 QEMU test: ParsaLang bytecode VM native app on ParsaOS.

Boots the M15 kernel (with the embedded lang/examples/hello.pbc
bytecode), types `parsa` into the terminal shell via QMP
human-monitor-command sendkey, and verifies that the no_std VM runs the
real `.parsa` sample app and prints its output to both the serial log
(`[parsa] ...`) and the framebuffer terminal (screenshot).

Expected output:
  سلام 0!
  سلام 1!
  سلام 2!
  شمارش کامل شد: 3
  ParsaLang on ParsaOS: 42
  6! = 720
  Persian digits: ۱۲۳ - EN/FA mixed OK
Saves docs/screenshot-m15.png.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m15.png")
SOCK = "/tmp/parsaos-qmp-m15.sock"
PPM = "/tmp/parsaos-screen-m15.ppm"
LOG = os.path.join(HERE, "qemu-parsa.log")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp, KEYMAP  # noqa: E402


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
        time.sleep(2.8)
        q = Qmp(SOCK)
        for ch in "parsa\n":
            q.sendkey(KEYMAP.get(ch, ch))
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
        "[shell] parsa> parsa",
        "[parsa] running embedded hello.pbc (",
        "[parsa] سلام 0!",
        "[parsa] سلام 1!",
        "[parsa] سلام 2!",
        "[parsa] شمارش کامل شد: 3",
        "[parsa] ParsaLang on ParsaOS: 42",
        "[parsa] 6! = 720",
        "[parsa] Persian digits: ۱۲۳ - EN/FA mixed OK",
        "[parsa] ok: ran in ",
        "tick 2",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed or (w, h) != (1280, 720):
        print(f"parsa test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("parsa test: PASS")


if __name__ == "__main__":
    main()
