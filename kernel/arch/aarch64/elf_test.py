#!/usr/bin/env python3
"""Milestone 18 QEMU test: Linux ELF loader + syscall profile.

Boots ParsaOS, drives the terminal shell via QMP sendkey, and
asserts on the serial log:
  - `file /hello.elf` detects the seeded static aarch64 PIE
  - `run /hello.elf world` loads it as an EL0 process under the
    Linux profile: the program's own [hello-elf] checks pass
    (write, argc/argv/envp/auxv, uname, getpid, data+BSS, brk,
    mmap/munmap, read-stdin EOF, fstat, -EBADF, -ENOSYS) and it
    exits with code 7, reported by the shell; output lines are
    drained into the terminal scrollback ([shell] prefix) as well
    as raw on serial
  - `run /fs.elf` (writable-fs/pipe syscall fixture) passes its
    checks and exits with code 9
  - `run /musl.elf` (real musl libc static-PIE binary) runs stdio,
    malloc and file I/O and exits with code 11
  - `run /samples/app.elf` (header-only sample) fails cleanly
  - a second `run /hello.elf` works too (frames reaped, no leak),
    and the shell is still alive afterwards
Saves docs/screenshot-m18.png.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    HERE, "../../../docs/screenshot-m18.png")
SOCK = "/tmp/parsaos-qmp-m18.sock"
PPM = "/tmp/parsaos-screen-m18.ppm"
LOG = os.path.join(HERE, "qemu-elf.log")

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

        command("file /hello.elf")
        command("run /hello.elf world", wait=3.0)
        command("run /samples/app.elf", wait=1.5)
        command("run /hello.elf", wait=3.0)
        command("file /fs.elf")
        command("run /fs.elf", wait=3.5)
        command("file /musl.elf")
        command("run /musl.elf musl-arg", wait=3.5)
        command("echo shell-alive-after-elf")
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
        "ramfs: 34 files seeded",
        # file detection sees the real ELF
        "[shell] /hello.elf (",
        "[shell]   ELF 64-bit little-endian executable (aarch64)",
        "[shell]   profile: Linux",
        # loader + spawn (raw serial from the kernel)
        "[linux] loaded /hello.elf pid 100: ET_DYN (PIE) aarch64, 4 PT_LOAD, entry 0x8000",
        "[shell] Linux profile: /hello.elf (",
        # the program's own checks, raw on serial
        "[hello-elf] Hello from a Linux ELF on ParsaOS!",
        "[hello-elf] argc=2 argv[0]=/hello.elf argv[1]=world",
        "[hello-elf] envp=PATH=/ AT_PAGESZ=4096",
        "[hello-elf] uname: Linux parsaos aarch64",
        "[hello-elf] getpid=100",
        "[hello-elf] data+bss ok",
        "[hello-elf] brk ok",
        "[hello-elf] mmap+munmap ok",
        "[hello-elf] read stdin: EOF",
        "[hello-elf] fstat stdout ok",
        "[hello-elf] -EBADF/-ENOSYS ok",
        "[hello-elf] openat+read /welcome.txt ok",
        "[hello-elf] all checks passed, exit_group(7)",
        # unknown syscall logged (once per process; two runs below)
        "[linux] unimplemented syscall 9999 -> -ENOSYS",
        "[linux] pid 100 exit_group(7)",
        "[linux] /hello.elf exited with code 7",
        "[shell] [exit code 7]",
        # output also drained into the terminal scrollback
        "[shell]   [hello-elf] Hello from a Linux ELF on ParsaOS!",
        "[linux] pid 100 reaped (",
        # header-only sample ELF fails cleanly, shell survives
        "[shell] run: /samples/app.elf: bad ELF program header table",
        # second run: fresh pid, argc=1, frames were reaped
        "[linux] loaded /hello.elf pid 101:",
        "[hello-elf] argc=1 argv[0]=/hello.elf",
        "[hello-elf] getpid=101",
        "[linux] pid 101 exit_group(7)",
        "[linux] pid 101 reaped (",
        # writable-fs/pipe fixture: /fs.elf
        "[shell] /fs.elf (",
        "[fs-elf] Linux filesystem syscall fixture",
        "[fs-elf] mkdirat ok",
        "[fs-elf] openat/read/lseek/fstat/newfstatat ok",
        "[fs-elf] O_APPEND+ftruncate ok",
        "[fs-elf] openat dir + getdents64 ok",
        "[fs-elf] renameat + faccessat ok",
        "[fs-elf] pipe2/dup/dup3/fcntl ok",
        "[fs-elf] nested dir + unlinkat ok",
        "[fs-elf] nanosleep ok",
        "[fs-elf] all checks passed, exit_group(9)",
        "[linux] pid 102 exit_group(9)",
        "[linux] /fs.elf exited with code 9",
        "[shell] [exit code 9]",
        "[linux] pid 102 reaped (",
        # real musl libc static-PIE fixture
        "[shell] /musl.elf (",
        "[real-linux] Hello from a real musl libc aarch64 binary!",
        "[real-linux] argc=2 argv[1]=musl-arg",
        "[real-linux] malloc works, pid=103",
        "[real-linux] read back: hello from musl stdio",
        "[real-linux] all real-libc checks passed, exit 11",
        "[linux] pid 103 exit_group(11)",
        "[linux] /musl.elf exited with code 11",
        "[shell] [exit code 11]",
        "[linux] pid 103 reaped (",
        "[shell] shell-alive-after-elf",
        "tick ",
    ]
    failed = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if "[hello-elf] FAIL" in log:
        failed.append("hello-elf reported FAIL")
        print("FAIL hello-elf reported FAIL")
    if "[real-linux] fopen" in log or "[real-linux] fgets" in log:
        failed.append("musl fixture reported FAIL")
        print("FAIL musl fixture reported FAIL")
    if "[fs-elf] FAIL" in log:
        failed.append("fs-elf reported FAIL")
        print("FAIL fs-elf reported FAIL")
    if log.count("[linux] unimplemented syscall 9999") != 2:
        failed.append("ENOSYS log count != 2 (once per run)")
        print("FAIL ENOSYS log count != 2 (once per run)")
    if failed or (w, h) != (1280, 720):
        print(f"elf test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("elf test: PASS")


if __name__ == "__main__":
    main()
