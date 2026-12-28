#!/usr/bin/env python3
"""Milestone 14 QEMU test: virtio-blk driver + ParsaFS reboot persistence.

Creates a fresh 1 MiB raw disk image, boots ParsaOS with
`-device virtio-blk-device,drive=hd0 -drive if=none,file=...,format=raw,id=hd0`
and verifies:
  boot 1: driver detects 2048 sectors, sector read/write self-test PASS,
          seeded ramfs (17 files), shell `write /notes/persist.txt ...` +
          `sync` writes a ParsaFS1 snapshot (5 files) and flushes;
  disk:   raw image starts with magic "PARSAFS1";
  boot 2: same disk image, kernel loads 5 files from ParsaFS before the
          shell starts; `cat /notes/persist.txt` returns the saved text
          and `ls /notes` lists it.
Saves docs/screenshot-m14.png from boot 2 after the persisted cat.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
IMG = os.path.join(HERE, "target/blk-test.img")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m14.png")
PPM = "/tmp/parsaos-screen-m14.ppm"

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp, KEYMAP  # noqa: E402


def run_boot(tag, commands, screenshot=False, modern=False):
    sock = f"/tmp/parsaos-qmp-m14-{tag}.sock"
    log = os.path.join(HERE, f"qemu-blk-{tag}.log")
    for p in (sock, PPM if screenshot else sock):
        if os.path.exists(p):
            os.unlink(p)
    args = [
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device",
        "-device", "virtio-blk-device,drive=hd0",
        "-drive", f"if=none,file={IMG},format=raw,id=hd0",
        "-display", "none",
        "-serial", f"file:{log}", "-qmp", f"unix:{sock},server,nowait",
        "-kernel", KERNEL,
    ]
    if modern:
        args += ["-global", "virtio-mmio.force-legacy=false"]
    proc = subprocess.Popen(args)
    try:
        time.sleep(2.8)
        q = Qmp(sock)
        for text in commands:
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch))
            time.sleep(0.9)
        if screenshot:
            time.sleep(0.7)
            q.execute("screendump", {"filename": PPM})
            time.sleep(0.5)
        q.execute("quit")
        time.sleep(0.5)
        proc.wait(timeout=10)
        q.sock.close()
    finally:
        if proc.poll() is None:
            proc.kill()
    with open(log, encoding="utf-8", errors="replace") as f:
        return f.read()



def main():
    os.makedirs(os.path.dirname(IMG), exist_ok=True)
    with open(IMG, "wb") as f:
        f.truncate(1024 * 1024)  # 1 MiB = 2048 sectors

    log1 = run_boot(
        "boot1",
        [
            "write /notes/persist.txt saved-across-reboots",
            "sync",
            "cat /notes/persist.txt",
        ],
    )
    with open(IMG, "rb") as f:
        magic = f.read(8)

    log2 = run_boot(
        "boot2",
        [
            "cat /notes/persist.txt",
            "ls /notes",
        ],
        screenshot=True,
    )
    log3 = run_boot(
        "boot3-modern",
        ["cat /notes/persist.txt"],
        modern=True,
    )
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    print("=== boot 1 serial ===")
    print(log1, end="")
    print("=== boot 2 serial ===")
    print(log2, end="")
    print("=== boot 3 serial (modern transport) ===")
    print(log3, end="")

    checks1 = [
        "blk: virtio-blk at",
        "2048 sectors = 1024 KiB",
        "blk: sector read/write self-test: PASS",
        "pfs: no ParsaFS snapshot on disk yet, using seeded ramfs (17 files)",
        "[shell] wrote /notes/persist.txt (20 bytes)",
        "[shell] synced 18 files (",
        "[shell] saved-across-reboots",
    ]
    checks2 = [
        "pfs: loaded 18 files (",
        "[shell] parsa> cat /notes/persist.txt",
        "[shell] saved-across-reboots",
        "[shell] fa.txt  persist.txt  todo.txt",
        "tick 2",
    ]
    checks3 = [
        "blk: virtio-blk at",
        "modern, 2048 sectors = 1024 KiB",
        "pfs: loaded 18 files (",
        "[shell] saved-across-reboots",
    ]
    failed = []
    for label, log, checks in (
        ("boot1", log1, checks1),
        ("boot2", log2, checks2),
        ("boot3-modern", log3, checks3),
    ):
        for c in checks:
            ok = c in log
            print(f"{'ok  ' if ok else 'FAIL'} [{label}] {c}")
            if not ok:
                failed.append((label, c))
    if magic != b"PARSAFS1":
        print(f"FAIL disk magic = {magic!r} (expected b'PARSAFS1')")
        failed.append(("disk", "magic"))
    else:
        print("ok   [disk] superblock magic PARSAFS1")
    if failed or (w, h) != (1280, 720):
        print(f"blk test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("blk test: PASS")


if __name__ == "__main__":
    main()
