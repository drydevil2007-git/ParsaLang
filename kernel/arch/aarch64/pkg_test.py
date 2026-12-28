#!/usr/bin/env python3
"""M19 QEMU test: inspect/install .deb and .tar.gz packages safely.

Saves docs/screenshot-m19.png by default and checks that good files are
installed beneath /apps while traversal and link entries are refused.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "..", "..", "..", "docs", "screenshot-m19.png")
SOCK = "/tmp/parsaos-qmp-m19.sock"
PPM = "/tmp/parsaos-screen-m19.ppm"
LOG = os.path.join(HERE, "qemu-pkg.log")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp, KEYMAP  # noqa: E402


def main():
    for path in (SOCK, PPM):
        if os.path.exists(path):
            os.unlink(path)
    os.makedirs(os.path.dirname(os.path.abspath(OUT)), exist_ok=True)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device", "-display", "none",
        "-serial", f"file:{LOG}", "-qmp", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(2.8)
        q = Qmp(SOCK)

        def command(text):
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch))
            time.sleep(0.9)

        command("pkg list /hello-parsa.deb")
        command("install /hello-parsa.deb")
        command("cat /apps/hello-parsa/usr/share/doc/hello-parsa/readme.txt")
        command("cat /apps/hello-parsa/usr/share/parsa/hello.parsa")
        command("pkg list /hello-parsa-xz.deb")
        command("pkg list /hello-parsa-zst.deb")
        command("pkg list /hello-tar.tar.gz")
        command("install /hello-tar.tar.gz")
        command("cat /apps/hello-tar/hello-tar/readme.txt")
        command("ls /apps/hello-tar/hello-tar")
        command("cat /apps/evil.txt")
        time.sleep(0.7)
        q.execute("screendump", {"filename": PPM})
        time.sleep(0.4)
        q.execute("quit")
        time.sleep(0.4)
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
        "ramfs: 17 files seeded",
        "[shell] package format: deb",
        "[shell]   Package: hello-parsa 1.0 (arm64)",
        "[shell]   Depends: libc6 (>= 2.36)",
        "[shell] install prefix: /apps/hello-parsa",
        "install ok: 2 files under /apps/hello-parsa",
        "hello-parsa 1.0 - installed from a .deb on ParsaOS (M19).",
        "[shell]   file usr/share/parsa/hello.parsa (",
        "[shell] package format: tar.gz",
        "[shell] refused: \"../evil.txt\": path traversal (..) rejected",
        "[shell] refused: \"hello-tar/link\": symlink not created (links are refused)",
        "install prefix: /apps/hello-tar",
        "hello-tar: unpacked from hello-tar.tar.gz on ParsaOS (M19).",
        "[shell] readme.txt  run.sh",
        "[shell] cat: no such file: /apps/evil.txt",
    ]
    failed = [s for s in checks if s not in log]
    if log.count("[shell] package format: deb") < 3:
        failed.append("gzip/xz/zstd Debian inspection did not all succeed")
        print("FAIL gzip/xz/zstd Debian inspection did not all succeed")
    for check in checks:
        print(f"{'ok  ' if check in log else 'FAIL'} {check}")
    if failed or (w, h) != (1280, 720):
        print(f"package test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("package test: PASS")


if __name__ == "__main__":
    main()
