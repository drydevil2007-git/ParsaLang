#!/usr/bin/env python3
"""Boot ParsaOS, drive the shell in the GUI terminal window via QEMU monitor
sendkey, capture serial log + screenshot, assert on the log.

Sequence (EN unless noted): help, ls, cat /welcome.txt,
echo + Alt+Shift + سلام (ISIRI: s g h l) + Alt+Shift back,
write /notes/hello.txt hi-parsa, ls /notes, cat /notes/hello.txt,
uname, uptime, a typo fixed with backspace (helx<BS>p), clear,
then ls + cat /welcome.txt + echo سلام again so the screenshot
shows the post-clear terminal with shaped Persian and a prompt.

Expected serial evidence (shell mirrors every line as [shell] ...):
  [shell] ParsaOS shell ready (ramfs at /, type 'help')
  [shell] parsa> help        + command list
  [shell] bad.tar.zst  etc/  fs.elf  hello-dyn.elf  hello-parsa-xz.deb  hello-parsa-zst.deb  hello-parsa.deb  hello-tar.tar.gz  hello-tar.tar.xz  hello-tar.tar.zst  hello.elf  hello.parsa  hello.pbc  lib/  musl.elf  notes/  readme  samples/  sql/  usr/  var/  welcome.txt
  [shell] سلام، به پارسا خوش آمدید
  [layout: FA] ... [shell] parsa> echo سلام ... [layout: EN]
  [shell] wrote /notes/hello.txt (8 bytes)
  [shell] hi-parsa
  [shell] ParsaOS 0.22 aarch64 (QEMU virt) gui+ramfs+shell+blk+parsavm
Screenshot: ~/workspace/your_files/parsaos-m11.png (the historical
docs/screenshot-m11.png is kept as-is). Exits non-zero on failure.
"""
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/parsaos-m11.png")
SOCK = "/tmp/parsaos-monitor-shell.sock"
PPM = "/tmp/parsaos-screen-shell.ppm"
LOG = os.path.join(HERE, "qemu-shell.log")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402

KEYMAP = {" ": "spc", "/": "slash", ".": "dot", "-": "minus", "\n": "ret"}


def main():
    for p in (SOCK, PPM):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-keyboard-device",
        "-device", "virtio-tablet-device",  # must not confuse kbd scan
        "-display", "none",
        "-serial", f"file:{LOG}", "-monitor", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(2.5)  # boot + heap + ramfs + shell task up
        s = socket.socket(socket.AF_UNIX)
        s.connect(SOCK)
        s.settimeout(5)
        s.recv(4096)

        def sendkey(keys, delay=0.13):
            s.sendall(f"sendkey {keys}\n".encode())
            time.sleep(delay)
            try:
                s.recv(4096)
            except socket.timeout:
                pass

        def type_text(text):
            for ch in text:
                sendkey(KEYMAP.get(ch, ch))

        def command(text):
            type_text(text + "\n")
            time.sleep(0.9)  # shell shares round-robin; let it run

        def echo_salam():
            type_text("echo ")
            sendkey("alt-shift", 0.3)          # EN -> FA
            for key in ("s", "g", "h", "l"):   # سلام on ISIRI 9147
                sendkey(key)
            sendkey("ret")
            time.sleep(0.9)
            sendkey("alt-shift", 0.3)          # FA -> EN

        command("help")
        command("ls")
        command("cat /welcome.txt")
        echo_salam()
        command("write /notes/hello.txt hi-parsa")
        command("ls /notes")
        command("cat /notes/hello.txt")
        command("uname")
        command("uptime")
        type_text("helx")
        sendkey("backspace", 0.3)
        command("p")                            # -> "help" after fix
        command("clear")
        command("ls")
        command("cat /welcome.txt")
        echo_salam()
        time.sleep(1.2)
        s.sendall(f"screendump {PPM}\n".encode())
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
    with open(LOG, encoding="utf-8", errors="replace") as f:
        log = f.read()
    print(log, end="")
    checks = [
        "ramfs: 34 files seeded",
        "[shell] ParsaOS shell ready",
        "[shell] parsa> help",
        "[shell]   ls [dir]         list ramfs files",
        "[shell] bad.tar.zst  etc/  fs.elf  hello-dyn.elf  hello-parsa-xz.deb  hello-parsa-zst.deb  hello-parsa.deb  hello-tar.tar.gz  hello-tar.tar.xz  hello-tar.tar.zst  hello.elf  hello.parsa  hello.pbc  lib/  musl.elf  notes/  readme  samples/  sql/  usr/  var/  welcome.txt",
        "[shell] سلام، به پارسا خوش آمدید",
        "[layout: FA]",
        "[shell] parsa> echo سلام",
        "[shell] سلام",
        "[layout: EN]",
        "[shell] wrote /notes/hello.txt (8 bytes)",
        "[shell] fa.txt  hello.txt  todo.txt",
        "[shell] hi-parsa",
        "[shell] ParsaOS 0.22 aarch64 (QEMU virt) gui+ramfs+shell+blk+parsavm",
        "[shell] up ",
        "[shell] parsa> clear",
        "tick ",  # timer/scheduler still alive alongside shell
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed:
        print(f"shell test: FAIL ({len(failed)} checks)")
        sys.exit(1)
    print("shell test: PASS")


if __name__ == "__main__":
    main()
