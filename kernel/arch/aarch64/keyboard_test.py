#!/usr/bin/env python3
"""Boot ParsaOS with virtio keyboard, inject keys via QEMU monitor
sendkey, capture serial log + screenshot.

Sequence: type "hi " (EN), Alt+Shift (toggle to FA), then on
ISIRI 9147: S G H L (سلام), space, N K D H (دنیا), space,
1 2 3 (۱۲۳), space, L D Shift+B O comma H I L (می‌خواهم, with
ZWNJ), Enter. Expected serial evidence (milestone 11: keys go to the shell task,
which mirrors the submitted line; "hi ..." is not a command):
  [layout: FA]
  [shell] parsa> hi سلام دنیا ۱۲۳ می‌خواهم
  [shell] unknown command: hi (try help)
Screenshots saved to ~/workspace/your_files/parsaos-m7.png and
docs/screenshot-m7.png by default. The shell prompt line must show
the Persian shaped and joined (milestone 7 renderer), not <U+XXXX>.
"""
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/parsaos-m7.png")
SOCK = "/tmp/parsaos-monitor-kbd.sock"
PPM = "/tmp/parsaos-screen-kbd.ppm"
LOG = os.path.join(HERE, "qemu-kbd.log")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402


def main():
    for p in (SOCK, PPM):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-keyboard-device",
        "-device", "virtio-tablet-device",  # m8: must not confuse keyboard scan
        "-display", "none",
        "-serial", f"file:{LOG}", "-monitor", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(2.5)  # boot + heap test + keyboard init
        s = socket.socket(socket.AF_UNIX)
        s.connect(SOCK)
        s.settimeout(5)
        s.recv(4096)

        def sendkey(keys):
            s.sendall(f"sendkey {keys}\n".encode())
            time.sleep(0.35)
            try:
                s.recv(4096)
            except socket.timeout:
                pass

        sendkey("h")
        sendkey("i")
        sendkey("spc")
        sendkey("alt-shift")   # toggle EN -> FA
        for key in ("s", "g", "h", "l"):        # سلام
            sendkey(key)
        sendkey("spc")
        for key in ("n", "k", "d", "h"):        # دنیا
            sendkey(key)
        sendkey("spc")
        for key in ("1", "2", "3"):             # ۱۲۳
            sendkey(key)
        sendkey("spc")
        sendkey("l")           # م
        sendkey("d")           # ی
        sendkey("shift-b")     # ZWNJ
        sendkey("o")           # خ
        sendkey("comma")       # و
        sendkey("h")           # ا
        sendkey("i")           # ه
        sendkey("l")           # م
        time.sleep(0.5)
        s.sendall(f"screendump {PPM}\n".encode())
        time.sleep(0.5)
        sendkey("ret")
        time.sleep(0.5)
        s.sendall(b"quit\n")
        time.sleep(0.5)
        s.close()
        proc.wait(timeout=10)
    finally:
        if proc.poll() is None:
            proc.kill()
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    docs = os.path.join(HERE, "../../../docs/screenshot-m7.png")
    ppm_to_png(PPM, docs)
    print(f"screenshot: {docs} ({w}x{h})")
    with open(LOG, encoding="utf-8", errors="replace") as f:
        print(f.read(), end="")


if __name__ == "__main__":
    main()
