#!/usr/bin/env python3
"""Milestone 21 QEMU test: Settings app + minimize/restore.

QMP pointer: dock Settings icon opens settings window, sunset
swatch changes wallpaper hue, layout button toggles FA, terminal
minimize button minimizes, dock Terminal icon restores it.
Asserts serial evidence, saves docs/screenshot-m21.png.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    HERE, "../../../docs/screenshot-m21.png")
SOCK = "/tmp/parsaos-qmp-m21.sock"
PPM = "/tmp/parsaos-screen-m21.ppm"
LOG = os.path.join(HERE, "qemu-settings.log")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp  # noqa: E402


def main():
    for p in (SOCK, PPM):
        if os.path.exists(p):
            os.unlink(p)
    os.makedirs(os.path.dirname(OUT), exist_ok=True)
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

        def click(x, y):
            q.move(x, y)
            q.click()
            time.sleep(0.6)

        click(650, 656)   # dock Settings icon
        click(584, 250)   # sunset swatch
        click(550, 359)   # layout toggle -> FA
        click(598, 82)    # terminal minimize button
        click(458, 656)   # dock Terminal -> restore
        click(650, 656)   # dock Settings -> raise for screenshot
        time.sleep(1.0)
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
        "[gui] dock settings",
        "[gui] open settings",
        "[gui] settings wallpaper hue 1",
        "[gui] settings layout FA",
        "[gui] minimize terminal",
        "[gui] dock terminal",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed or (w, h) != (1280, 720):
        print(f"settings test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("settings test: PASS")


if __name__ == "__main__":
    main()
