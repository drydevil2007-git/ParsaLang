#!/usr/bin/env python3
"""Milestone 19 QEMU test: deb/tar.gz package install.

Boots ParsaOS, drives the shell via QMP sendkey, asserts serial:
  - `pkg list /hello-parsa.deb` shows control metadata + entries
  - `install /hello-parsa.deb` extracts under /apps/hello-parsa/,
    installed readme cats, installed ELF runs
  - `pkg list /hello-tar.tar.gz` refuses ../evil.txt + symlink
  - `install /hello-tar.tar.gz` extracts safe files only;
    /evil.txt and the symlink do not exist afterwards
Saves docs/screenshot-m19.png.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    HERE, "../../../docs/screenshot-m19.png")
SOCK = "/tmp/parsaos-qmp-m19.sock"
PPM = "/tmp/parsaos-screen-m19.ppm"
LOG = os.path.join(HERE, "qemu-pkg.log")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp, KEYMAP  # noqa: E402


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

        def command(text, wait=1.2):
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch))
            time.sleep(wait)

        command("pkg list /hello-parsa.deb")
        command("install /hello-parsa.deb")
        command("ls /apps/hello-parsa/usr/share/doc/hello-parsa")
        command("cat /apps/hello-parsa/usr/share/doc/hello-parsa/readme.txt")
        command("run /apps/hello-parsa/usr/bin/hello", wait=3.0)
        command("pkg list /hello-tar.tar.gz")
        command("install /hello-tar.tar.gz")
        command("cat /apps/hello-tar/hello-tar/readme.txt")
        command("cat /evil.txt")
        command("ls /apps/hello-tar/hello-tar")
        command("echo shell-alive-after-pkg")
        time.sleep(1.2)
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
        "ramfs: 15 files seeded",
        "[shell] package format: deb",
        "[shell]   Package: hello-parsa 1.0 (arm64)",
        "usr/bin/hello",
        "[shell] install ok:",
        "under /apps/hello-parsa",
        "[shell] readme.txt",
        "hello-parsa 1.0 - installed from a .deb on ParsaOS (M19).",
        "[hello-elf] Hello from a Linux ELF on ParsaOS!",
        "[shell] [exit code 7]",
        "[shell] package format: tar.gz",
        "refused:",
        "evil.txt",
        "hello-tar: unpacked from hello-tar.tar.gz on ParsaOS (M19).",
        "[shell] cat: no such file: /evil.txt",
        "[shell] shell-alive-after-pkg",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    # Symlink must not be installed as a file.
    if "installed /apps/hello-tar/hello-tar/link" in log:
        failed.append("symlink was installed")
        print("FAIL symlink was installed")
    if "installed /apps/hello-tar/../evil.txt" in log or "[shell]   installed /evil.txt" in log:
        failed.append("traversal entry was installed")
        print("FAIL traversal entry was installed")
    if failed or (w, h) != (1280, 720):
        print(f"pkg test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("pkg test: PASS")


if __name__ == "__main__":
    main()
