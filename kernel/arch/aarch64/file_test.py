#!/usr/bin/env python3
"""Milestone 16 (part 2) QEMU test: run programs from ramfs files +
magic-byte format detection in the shell.

Boots ParsaOS, drives the terminal shell via QMP sendkey, and
asserts on the serial log:
  - `run /hello.pbc` executes the seeded ParsaLang bytecode file
    (same output as the embedded `parsa` demo, [parsa] serial lines)
  - `run /hello.parsa` prints the honest no-in-kernel-compiler
    message; `run /nope.pbc` and `run /samples/app.exe` error cleanly
  - `file <name>` detects PBC1, .parsa source, ELF, PE, deb,
    tar.gz, tar, plain text and unknown binary, each with its
    compat profile (native Parsa / Linux / Windows /
    archive-extract / none)
Saves ~/workspace/your_files/parsaos-m16.png.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser(
    "~/workspace/your_files/parsaos-m16.png")
SOCK = "/tmp/parsaos-qmp-m16.sock"
PPM = "/tmp/parsaos-screen-m16.ppm"
LOG = os.path.join(HERE, "qemu-file.log")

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

        def command(text):
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch))
            time.sleep(0.9)  # shell shares round-robin; let it run

        command("ls /samples")
        command("run /hello.pbc")
        command("run /hello.parsa")
        command("run /nope.pbc")
        command("run /samples/app.exe")
        command("file /hello.pbc")
        command("file /hello.parsa")
        command("file /samples/app.elf")
        command("file /samples/app.exe")
        command("file /samples/app.deb")
        command("file /samples/app.tar.gz")
        command("file /hello-tar.tar.zst")
        command("file /bad.tar.zst")
        command("file /samples/app.tar")
        command("file /welcome.txt")
        command("file /samples/blob.bin")
        command("file /nope")
        command("write /bad.pbc hello")
        command("run /bad.pbc")
        command("parsa /hello.pbc")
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
        "ramfs: 33 files seeded",
        "[shell] app.deb  app.elf  app.exe  app.tar  app.tar.gz  blob.bin",
        # run /hello.pbc: real VM output from the ramfs file
        "[shell] parsa> run /hello.pbc",
        "[parsa] running /hello.pbc (413 bytes)",
        "[parsa] سلام 0!",
        "[parsa] سلام 2!",
        "[parsa] شمارش کامل شد: 3",
        "[parsa] ParsaLang on ParsaOS: 42",
        "[parsa] 6! = 720",
        "[parsa] ok: ran in ",
        # honest source + error paths
        "[shell] run: /hello.parsa is ParsaLang source",
        "[shell]   in-kernel compile not available yet",
        "[shell]   host: parsac hello.parsa -o hello.pbc, then run the .pbc",
        "[shell] run: no such file: /nope.pbc",
        "[shell] run: /samples/app.exe: not a Parsa program",
        "[shell]   PE/COFF PE32+ executable (x86-64, console subsystem) -> profile: Windows",
        # file detection + compat profiles (3 lines each)
        "[shell] /hello.pbc (413 bytes)",
        "[shell]   ParsaLang bytecode (PBC1 v1)",
        "[shell] /hello.parsa (535 bytes)",
        "[shell]   ParsaLang source (.parsa)",
        "[shell]   profile: native Parsa",
        "[shell] /samples/app.elf (64 bytes)",
        "[shell]   ELF 64-bit little-endian executable (aarch64)",
        "[shell]   profile: Linux",
        "[shell] /samples/app.exe (256 bytes)",
        "[shell]   PE/COFF PE32+ executable (x86-64, console subsystem)",
        "[shell]   profile: Windows",
        "[shell] /samples/app.deb (72 bytes)",
        "[shell]   Debian package (.deb, ar archive)",
        "[shell] /samples/app.tar.gz (18 bytes)",
        "[shell] /hello-tar.tar.zst (",
        "zstd-compressed tar archive (.tar.zst)",
        "[shell] /bad.tar.zst (5 bytes)",
        "zstd-compressed tar archive (.tar.zst)",
        "[shell]   gzip-compressed tar archive (.tar.gz)",
        "[shell] /samples/app.tar (512 bytes)",
        "[shell]   tar archive (ustar)",
        "[shell]   profile: archive-extract",
        "[shell]   plain text (UTF-8)",
        "[shell] /samples/blob.bin (11 bytes)",
        "[shell]   unknown binary data",
        "[shell]   profile: none",
        "[shell] file: no such file: /nope",
        "[shell] run: /bad.pbc: bad magic (expected PBC1)",
        "[shell]   detected: plain text (UTF-8)",
        # parsa <file> alias runs the same file
        "[shell] parsa> parsa /hello.pbc",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if failed or (w, h) != (1280, 720):
        print(f"file test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("file test: PASS")


if __name__ == "__main__":
    main()
