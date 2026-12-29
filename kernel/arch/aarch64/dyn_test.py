#!/usr/bin/env python3
"""Milestone 25 QEMU test: Linux dynamic linking (kernel ld.so).

Boots ParsaOS, drives the terminal shell via QMP sendkey, and
asserts on the serial log:
  - `ls /lib` and `ls /usr/lib` show the seeded shared libraries
  - `run /hello-dyn.elf` loads the PT_INTERP program, finds
    libparsa.so in /lib and (transitively) libparsa-base.so in
    /usr/lib, relocates everything, runs constructors and the
    program's own [hello-dyn] checks pass (auxv AT_BASE/AT_PHDR/
    AT_ENTRY, PLT/JUMP_SLOT, ABS64, GLOB_DAT shared data, lib BSS,
    TLS local-exec + initial-exec + global-dynamic), exit code 9
  - a second run works too (frames reaped, fresh TLS/counter)
  - `run /lib/libparsa.so` as a program fails cleanly (it is a
    library: entry point not executable / no _start), shell alive
  - after `rm /lib/libparsa.so`, running the program reports the
    missing library with the searched paths, shell alive
Saves docs/screenshot-m25.png.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    HERE, "../../../docs/screenshot-m25.png")
SOCK = "/tmp/parsaos-qmp-m25.sock"
PPM = "/tmp/parsaos-screen-m25.ppm"
LOG = os.path.join(HERE, "qemu-dyn.log")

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

        def command(text, wait=0.9):
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch))
            time.sleep(wait)  # shell shares round-robin; let it run

        command("ls /lib")
        command("ls /usr/lib")
        command("run /hello-dyn.elf", wait=3.0)
        command("run /hello-dyn.elf again", wait=3.0)
        command("run /lib/libparsa.so", wait=1.5)
        command("rm /lib/libparsa.so")
        command("run /hello-dyn.elf", wait=1.5)
        command("echo shell-alive-after-dyn")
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
        "ramfs: 27 files seeded",
        "[shell] libparsa.so",
        "[shell] libparsa-base.so",
        # library search + transitive DT_NEEDED (kernel ld.so)
        "[linux] dynamic: libparsa.so at 0x90000000 (from /lib/libparsa.so, needed by /hello-dyn.elf)",
        "[linux] dynamic: libparsa-base.so at 0x900",
        "(from /usr/lib/libparsa-base.so, needed by /lib/libparsa.so)",
        "[linux] loaded /hello-dyn.elf pid 100: ET_DYN (PIE) aarch64, 4 PT_LOAD, entry 0x8000",
        "dynamic: interp /lib/ld-linux-aarch64.so.1, 2 shared libraries, TLS TP 0x900",
        "kernel ld.so",
        "[shell] Linux profile: /hello-dyn.elf (",
        # the program's own checks, raw on serial
        "[hello-dyn] Hello from a dynamically linked ELF on ParsaOS!",
        "[hello-dyn] argc=1 argv[0]=/hello-dyn.elf",
        "[hello-dyn] auxv AT_BASE/AT_PHDR/AT_ENTRY ok",
        "[hello-dyn] constructors ok (lib init via libparsa-base)",
        "[hello-dyn] PLT call + ABS64 function pointer ok",
        "[hello-dyn] exported data (GLOB_DAT) shared ok",
        "[hello-dyn] lib BSS counter ok",
        "[hello-dyn] TLS ok (local-exec + initial-exec + global-dynamic)",
        "[hello-dyn] all checks passed, exit_group(9)",
        "[linux] pid 100 exit_group(9)",
        "[linux] /hello-dyn.elf exited with code 9",
        "[shell] [exit code 9]",
        "[shell]   [hello-dyn] Hello from a dynamically linked ELF on ParsaOS!",
        "[linux] pid 100 reaped (",
        # second run: fresh pid, argv, TLS and counter state
        "[linux] loaded /hello-dyn.elf pid 101:",
        "[hello-dyn] argc=2 argv[0]=/hello-dyn.elf",
        "[linux] pid 101 exit_group(9)",
        "[linux] pid 101 reaped (",
        "[shell] run: /lib/libparsa.so: entry point",
        "not in an executable segment",
        "[shell] removed /lib/libparsa.so",
        "[shell] run: /hello-dyn.elf: shared library libparsa.so not found (searched /libparsa.so, /lib/libparsa.so, /usr/lib/libparsa.so",
        "[shell] shell-alive-after-dyn",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if "[hello-dyn] FAIL" in log:
        failed.append("hello-dyn reported FAIL")
        print("FAIL hello-dyn reported FAIL")
    if log.count("\n[hello-dyn] all checks passed") != 2:
        failed.append("hello-dyn pass count != 2")
        print("FAIL hello-dyn pass count != 2")
    if failed or (w, h) != (1280, 720):
        print(f"dyn test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("dyn test: PASS")


if __name__ == "__main__":
    main()
