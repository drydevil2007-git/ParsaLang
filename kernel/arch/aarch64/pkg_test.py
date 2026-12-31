#!/usr/bin/env python3
"""Milestone 19+23 QEMU test: deb/tar.gz/tar.xz package install.

Boots ParsaOS, drives the shell via QMP sendkey, asserts serial:
  - `pkg list /hello-parsa.deb` shows control metadata + entries
  - `install /hello-parsa.deb` extracts under /apps/hello-parsa/,
    installed ParsaLang source and readme are present, dependency status is recorded
  - `pkg list /hello-tar.tar.gz` refuses ../evil.txt + symlink
  - `install /hello-tar.tar.gz` extracts safe files only;
    /evil.txt and the symlink do not exist afterwards
  - milestone 23: `pkg list`/`install /hello-parsa-xz.deb`
    (control.tar.xz + data.tar.xz) extracts under
    /apps/hello-parsa-xz/, readme and source files are present
  - `pkg list`/`install /hello-tar.tar.xz` extracts the xz
    tarball, readme-xz.txt cats
  - M24: zstd control/data members and a top-level .tar.zst install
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
        command("cat /apps/parsa-runtime/usr/share/parsa-runtime/runtime.txt")
        command("cat /var/lib/dpkg/status")
        command("install /hello-parsa.deb")
        command("pkg list /hello-tar.tar.gz")
        command("install /hello-tar.tar.gz")
        command("cat /apps/hello-tar/hello-tar/readme.txt")
        command("cat /evil.txt")
        command("ls /apps/hello-tar/hello-tar")
        command("pkg list /hello-parsa-zst.deb")
        command("install /hello-parsa-zst.deb")
        command("cat /apps/hello-parsa-zst/usr/share/doc/hello-parsa-zst/readme.txt")
        command("pkg list /hello-parsa-xz.deb")
        command("install /hello-parsa-xz.deb")
        command("cat /apps/hello-parsa-xz/usr/share/doc/hello-parsa-xz/readme.txt")
        command("run /apps/hello-parsa-xz/usr/bin/hello", wait=3.0)
        command("install /hello-parsa-zst.deb")
        command("run /apps/hello-parsa-zst/usr/bin/hello", wait=3.0)
        command("cat /apps/hello-parsa-zst/usr/share/doc/hello-parsa-zst/readme.txt")
        command("pkg list /hello-tar.tar.xz")
        command("install /hello-tar.tar.xz")
        command("cat /apps/hello-tar/hello-tar/readme-xz.txt")
        command("install /hello-tar.tar.zst")
        command("cat /apps/hello-tar/hello-tar/readme-zst.txt")
        command("install /bad.tar.zst")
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
        "ramfs: 35 files seeded",
        "[shell] package format: deb",
        "[shell]   Package: hello-parsa 1.0 (arm64)",
        "Depends: parsa-runtime (>= 1.0)",
        "install ok: 2 packages, 3 files",
        "install prefix: /apps/hello-parsa",
        "parsa-runtime 1.0 installed from the local package cache.",
        "Package: parsa-runtime",
        "Status: install ok installed",
        "usr/bin/hello",
        "hello-parsa 1.0 is already installed",
        "hello-parsa 1.0 - installed from a .deb on ParsaOS (M19).",
        "[shell] package format: tar.gz",
        "refused:",
        "evil.txt",
        "hello-tar: unpacked from hello-tar.tar.gz on ParsaOS (M19).",
        "[shell] cat: no such file: /evil.txt",
        "[shell]   Package: hello-parsa-xz 1.0 (arm64)",
        "[shell] package format: deb",
        "hello-parsa-zst 1.0 - installed from a .deb on ParsaOS (M24).",
        "install prefix: /apps/hello-parsa-xz",
        "hello-parsa-xz 1.0 - installed from a .deb on ParsaOS (M23).",
        "[shell] package format: tar.xz",
        "[shell] package format: tar.zst",
        "install prefix: /apps/hello-tar",
        "hello-tar-xz: unpacked from hello-tar.tar.xz on ParsaOS (M23).",
        "hello-tar-zst: unpacked from hello-tar.tar.zst on ParsaOS (M24).",
        "invalid, unsupported or oversized zstd stream",
        "[shell] shell-alive-after-pkg",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    if log.count("[shell] [exit code 7]") < 3:
        failed.append("gzip/xz/zstd package ELF did not exit with code 7 three times")
        print("FAIL expected three installed ELF runs with exit code 7")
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
