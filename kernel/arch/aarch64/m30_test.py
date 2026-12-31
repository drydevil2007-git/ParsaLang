#!/usr/bin/env python3
"""Milestone 30 QEMU test: App Store and signed system updates.

Boot 1 (fresh 1 MiB virtio-blk disk):
  - `store` / `store info hello-parsa`: catalog listing + details
  - `store install hello-parsa`: installs hello-parsa + its dependency
    parsa-runtime from the local cache, then `run` executes the
    installed Linux ELF app
  - `store remove parsa-runtime`: refused (required by hello-parsa)
  - `store install hello-tar`, `store remove hello-parsa`
  - `store open`: opens the App Store window; clicking the Install
    button for hello-parsa-xz installs it through the GUI path
  - `update`: reports version 0.22, available 0.23 bundle, rejects the
    tampered-checksum and bad-signature bundles
  - `update apply /var/cache/parsa/updates/parsaos-0.23.pupd`: verifies
    checksum + RSA signature, updates/ adds/removes files and bumps the
    release version; `update apply` on the tampered/badsig fixtures fails
  - `sync`: persists apps, status and update state to ParsaFS
Boot 2 (same disk):
  - installed apps and the 0.23 update survive the reboot
  - `update rollback` restores /welcome.txt, /notes/todo.txt and
    /etc/parsaos-release to 0.22 and removes the added relnotes file

Saves docs/screenshot-m30.png (store window + installed apps).
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
IMG = os.path.join(HERE, "target/m30-test.img")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m30.png")
PPM = "/tmp/parsaos-screen-m30.ppm"

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp  # noqa: E402

KEYMAP = {
    " ": "spc", "/": "slash", ".": "dot", "-": "minus", "\n": "ret",
    ":": "shift-semicolon", "_": "shift-minus", "=": "equal",
}

# App Store window geometry (matches gui.rs): the Install/Remove button
# for catalog row `idx` (0-based) sits at x 1024..1136.
def store_button_center(idx):
    row_y = 110 + 48 + 4 + 64 + idx * 72
    return (1080, row_y + 30)


def run_boot(tag, commands, screenshot=False):
    sock = f"/tmp/parsaos-qmp-m30-{tag}.sock"
    log = os.path.join(HERE, f"qemu-m30-{tag}.log")
    for p in (sock, PPM if screenshot else sock):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device",
        "-device", "virtio-blk-device,drive=hd0",
        "-drive", f"if=none,file={IMG},format=raw,id=hd0",
        "-display", "none",
        "-serial", f"file:{log}", "-qmp", f"unix:{sock},server,nowait",
        "-kernel", KERNEL,
    ], stderr=subprocess.DEVNULL)
    try:
        time.sleep(3.0)
        q = Qmp(sock)
        for item in commands:
            if callable(item):
                item(q)
                continue
            text, wait = item
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch), delay=0.07)
            time.sleep(wait)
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


def click_store_install_xz(q):
    x, y = store_button_center(1)
    q.move(x, y)
    q.click()
    time.sleep(1.6)


def main():
    os.makedirs(os.path.dirname(IMG), exist_ok=True)
    with open(IMG, "wb") as f:
        f.truncate(1024 * 1024)

    log1 = run_boot("boot1", [
        ("store", 1.0),
        ("store info hello-parsa", 1.0),
        ("store install hello-parsa", 2.0),
        ("store", 1.0),
        ("run /apps/hello-parsa/usr/bin/hello", 3.0),
        ("store remove parsa-runtime", 1.0),
        ("store install hello-tar", 1.8),
        ("store remove hello-parsa", 1.0),
        ("store open", 1.0),
        click_store_install_xz,
        ("store", 1.0),
        ("update", 1.5),
        ("update apply /var/cache/parsa/updates/parsaos-0.23.pupd", 1.5),
        ("cat /welcome.txt", 1.0),
        ("update status", 1.0),
        ("update apply /var/cache/parsa/updates/parsaos-0.24.pupd", 1.5),
        ("cat /welcome.txt", 1.0),
        ("cat /usr/share/parsa/relnotes-0.24.txt", 1.0),
        ("update status", 1.0),
        ("update apply /var/cache/parsa/updates/parsaos-0.24-tampered.pupd", 1.0),
        ("update apply /var/cache/parsa/updates/parsaos-0.24-badsig.pupd", 1.0),
        ("sync", 1.5),
    ], screenshot=True)
    with open(IMG, "rb") as f:
        magic = f.read(8)

    log2 = run_boot("boot2", [
        ("store", 1.0),
        ("cat /welcome.txt", 1.0),
        ("update status", 1.0),
        ("cat /usr/share/parsa/relnotes-0.23.txt", 1.0),
        ("cat /usr/share/parsa/relnotes-0.24.txt", 1.0),
        ("update rollback", 1.5),
        ("cat /welcome.txt", 1.0),
        ("cat /usr/share/parsa/relnotes-0.23.txt", 1.0),
        ("update status", 1.0),
        ("update rollback", 1.5),
        ("cat /welcome.txt", 1.0),
        ("cat /notes/todo.txt", 1.0),
        ("update status", 1.0),
    ])
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    print("=== boot 1 serial ===")
    print(log1, end="")
    print("=== boot 2 serial ===")
    print(log2, end="")

    checks1 = [
        "ramfs: 35 files seeded",
        "[shell] hello-parsa 1.0 [available] (Demos) - Hello Parsa",
        "[shell] [store] 4 apps, 0 installed",
        "[shell] hello-parsa - Hello Parsa",
        "[shell]   status: not installed",
        "[shell]   package: /hello-parsa.deb",
        "[shell]   Package: parsa-runtime 1.0 (all)",
        "[shell]   Package: hello-parsa 1.0 (arm64)",
        "[shell] [store] installed hello-parsa 1.0 (2 packages, 3 files)",
        "[shell] hello-parsa 1.0 [installed] (Demos) - Hello Parsa",
        "[shell] [store] 4 apps, 2 installed",
        "[hello-elf] Hello from a Linux ELF on ParsaOS!",
        "[shell] [store] parsa-runtime is required by hello-parsa",
        "[shell] [store] installed hello-tar 1.0 (1 packages, 2 files)",
        "[shell] [store] removed hello-parsa (2 files)",
        "[gui] open store (id",
        "[store] installed hello-parsa-xz 1.0 (1 packages, 2 files)",
        "[shell] hello-parsa-xz 1.0 [installed] (Demos) - Hello Parsa XZ",
        "[shell] hello-tar 1.0 [installed] (Demos) - Hello Tarball",
        "[shell] [store] 4 apps, 3 installed",
        "[shell] [update] system version 0.22 (/etc/parsaos-release)",
        "[shell] [update] no active update (rollback unavailable)",
        "[shell] [update] available: parsaos-0.23.pupd (version 0.23, 4 files) - ParsaOS 0.23 update",
        "[shell] [update] available: parsaos-0.24.pupd (version 0.24, 3 files) - ParsaOS 0.24 update",
        "[shell] [update] rejected parsaos-0.24-badsig.pupd: signature verification failed",
        "[shell] [update] rejected parsaos-0.24-tampered.pupd: payload checksum mismatch",
        "[shell] [update] 4 bundle(s), 2 available for 0.22",
        "[shell] [update] verified parsaos-0.23.pupd (version 0.23, 4 records) - ParsaOS 0.23 update",
        "[shell] [update] applied: 2 updated, 1 added, 1 removed",
        "[shell] [update] system version 0.22 -> 0.23",
        "[shell] [update] rollback stack depth: 1",
        "[shell] Welcome to ParsaOS 0.23!",
        "[shell] سلام، به پارسا خوش آمدید — نسخهٔ ۰٫۲۳",
        "[shell] [update] active update from 0.22 (rollback available: 4 files, 3 backed up)",
        "[shell] [update] rollback stack depth: 1",
        "[shell] [update] applied: 2 updated, 1 added, 0 removed",
        "[shell] [update] system version 0.23 -> 0.24",
        "[shell] [update] rollback stack depth: 2",
        "[shell] Welcome to ParsaOS 0.24!",
        "[shell] [update] active update from 0.23 (rollback available: 3 files, 2 backed up)",
        "[shell] [update] rollback stack depth: 2",
        "[shell] [update] apply failed: /var/cache/parsa/updates/parsaos-0.24-tampered.pupd: payload checksum mismatch",
        "[shell] [update] apply failed: /var/cache/parsa/updates/parsaos-0.24-badsig.pupd: signature verification failed",
        "synced 50 files (",
    ]
    checks2 = [
        "pfs: loaded 50 files (",
        "[shell] hello-parsa-xz 1.0 [installed] (Demos) - Hello Parsa XZ",
        "[shell] hello-tar 1.0 [installed] (Demos) - Hello Tarball",
        "[shell] parsa-runtime 1.0 [installed] (Libraries) - ParsaLang Runtime",
        "[shell] [store] 4 apps, 3 installed",
        "[shell] Welcome to ParsaOS 0.23!",
        "[shell] [update] system version 0.24 (/etc/parsaos-release)",
        "[shell] [update] active update from 0.23 (rollback available: 3 files, 2 backed up)",
        "[shell] [update] rollback stack depth: 2",
        "[shell] ParsaOS 0.23 release notes",
        "[shell] ParsaOS 0.24 release notes",
        "[shell] [update] rollback stack depth: 1",
        "[shell] [update] rolled back 0.24 -> 0.23 (2 files restored)",
        "[shell] Welcome to ParsaOS 0.23!",
        "[shell] [update] active update from 0.22 (rollback available: 4 files, 3 backed up)",
        "[shell] [update] rollback stack depth: 1",
        "[shell] [update] rolled back 0.23 -> 0.22 (3 files restored)",
        "[shell] [update] no active update (rollback unavailable)",
        "[shell] Welcome to ParsaOS!",
        "[shell] Type 'help' to see shell commands.",
        "[shell] - GUI window manager",
        "[shell] [update] system version 0.22 (/etc/parsaos-release)",
        "[shell] [update] no active update (rollback unavailable)",
    ]
    failed = []
    for label, log, checks in (("boot1", log1, checks1), ("boot2", log2, checks2)):
        for c in checks:
            ok = c in log
            print(f"{'ok  ' if ok else 'FAIL'} [{label}] {c}")
            if not ok:
                failed.append((label, c))
    if magic != b"PARSAFS1":
        print(f"FAIL disk magic = {magic!r}")
        failed.append(("disk", "magic"))
    else:
        print("ok   [disk] superblock magic PARSAFS1")
    if failed or (w, h) != (1280, 720):
        print(f"m30 test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("m30 test: PASS")


if __name__ == "__main__":
    main()
