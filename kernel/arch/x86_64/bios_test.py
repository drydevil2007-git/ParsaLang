#!/usr/bin/env python3
"""Milestone 29 QEMU test: bare-metal x86_64 boot (BIOS disk image or
GRUB multiboot ISO) with a real VBE framebuffer, PS/2 keyboard and
the Win32 desktop.

By default boots the raw BIOS image `target/parsaos-boot.img` built by
`tools/build_boot_image.py` (our own MBR + stage2 loader: VBE mode
selection, multiboot info with framebuffer, unreal-mode kernel load,
protected-mode entry). Pass an `.iso` path to boot the GRUB multiboot
ISO instead (`tools/make_iso.sh`, built in CI).

Asserts serial evidence: multiboot framebuffer 1280x720x32 from the
loader (UEFI also accepts the kernel's Bochs VBE fallback when GOP
gives no multiboot framebuffer info), desktop ready from the
framebuffer, PE apps running, typed `hi` reaching the Win32 window over
PS/2, ticks continuing. Saves docs/screenshot-m29-bios.png (or the given output path).
"""
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
BOOT_IMG = os.path.join(HERE, "target/parsaos-boot.img")
ISO = os.path.join(HERE, "target/parsaos.iso")
SOCK = "/tmp/parsaos-qmp-x86-bios.sock"
PPM = "/tmp/parsaos-screen-x86-bios.ppm"
sys.path.insert(0, os.path.join(HERE, "../aarch64"))
from screenshot import ppm_to_png  # noqa: E402


class Qmp:
    def __init__(self, path):
        deadline = time.time() + 10.0
        while True:
            self.sock = socket.socket(socket.AF_UNIX)
            try:
                self.sock.connect(path)
                break
            except OSError:
                self.sock.close()
                if time.time() >= deadline:
                    raise
                time.sleep(0.05)
        self.sock.settimeout(10)
        self.buf = b""
        self._read()
        self.execute("qmp_capabilities")

    def _read(self):
        while b"\n" not in self.buf:
            self.buf += self.sock.recv(4096)
        line, self.buf = self.buf.split(b"\n", 1)
        return json.loads(line)

    def execute(self, command, arguments=None):
        req = {"execute": command}
        if arguments is not None:
            req["arguments"] = arguments
        self.sock.sendall((json.dumps(req) + "\n").encode())
        while True:
            msg = self._read()
            if "return" in msg or "error" in msg:
                if "error" in msg:
                    raise RuntimeError(f"QMP {command}: {msg['error']}")
                return msg["return"]

    def sendkey(self, keys, delay=0.25):
        self.execute("human-monitor-command", {"command-line": f"sendkey {keys}"})
        time.sleep(delay)


def find_ovmf():
    candidates = [
        "/usr/share/ovmf/OVMF.fd",
        "/usr/share/OVMF/OVMF.fd",
        "/usr/share/OVMF/OVMF_CODE.fd",
        "/usr/share/OVMF/OVMF_CODE_4M.fd",
    ]
    for path in candidates:
        if os.path.exists(path):
            return path
    return None


def main():
    args = [a for a in sys.argv[1:]]
    uefi = "--uefi" in args
    args = [a for a in args if a != "--uefi"]
    boot = BOOT_IMG
    out = os.path.join(HERE, "../../../docs/screenshot-m29-bios.png")
    if args and args[0].endswith(".iso"):
        boot = args[0]
        out = os.path.join(HERE, "../../../docs/screenshot-m29-uefi.png" if uefi else "../../../docs/screenshot-m29-iso.png")
        log = os.path.join(HERE, "qemu-uefi.log" if uefi else "qemu-iso.log")
    else:
        if args:
            boot = args[0]
        if len(args) > 1:
            out = args[1]
        log = os.path.join(HERE, "qemu-bios.log")
    if not os.path.exists(boot):
        print(f"missing boot image: {boot}")
        sys.exit(1)
    for p in (SOCK, PPM, log):
        if os.path.exists(p):
            os.unlink(p)
    os.makedirs(os.path.dirname(out), exist_ok=True)
    if boot.endswith(".iso"):
        drive_args = ["-cdrom", boot, "-boot", "d"]
    else:
        drive_args = ["-drive", f"format=raw,file={boot}", "-boot", "c"]
    machine_args = ["-machine", "q35"] if uefi else []
    if uefi:
        ovmf = find_ovmf()
        if not ovmf:
            print("missing OVMF firmware (install the ovmf package)")
            sys.exit(1)
        if ovmf.endswith(".fd") and ("CODE" in os.path.basename(ovmf)):
            vars_src = ovmf.replace("CODE", "VARS")
            vars_copy = os.path.join(HERE, "target/ovmf-vars.fd")
            os.makedirs(os.path.dirname(vars_copy), exist_ok=True)
            with open(vars_src, "rb") as fsrc, open(vars_copy, "wb") as fdst:
                fdst.write(fsrc.read())
            fw_args = ["-drive", f"if=pflash,format=raw,readonly=on,file={ovmf}",
                       "-drive", f"if=pflash,format=raw,file={vars_copy}"]
        else:
            fw_args = ["-bios", ovmf]
        print(f"UEFI firmware: {ovmf}")
    else:
        fw_args = []
    proc = subprocess.Popen([
        "qemu-system-x86_64", "-m", "512M", "-vga", "std",
        "-display", "none",
        "-serial", f"file:{log}", "-qmp", f"unix:{SOCK},server,nowait",
        "-no-reboot",
    ] + machine_args + fw_args + drive_args)
    def wait_log(substr, timeout=30.0):
        t0 = time.time()
        while time.time() - t0 < timeout:
            if os.path.exists(log):
                with open(log, encoding="utf-8", errors="replace") as f:
                    if substr in f.read():
                        return True
            time.sleep(0.1)
        return False

    try:
        wait_log("glass desktop ready")
        q = Qmp(SOCK)
        wait_log('CreateWindowExW "WinApp Demo"')
        time.sleep(0.3)
        for k in ("h", "i", "ret"):
            q.sendkey(k)
        wait_log('CreateWindowExA "RealWin Demo"')
        time.sleep(0.3)
        for k in ("h", "i", "ret"):
            q.sendkey(k)
        wait_log('CreateWindowExW "ParsaOS Win32 Demo"')
        time.sleep(0.3)
        for k in ("h", "i"):
            q.sendkey(k)
        time.sleep(1.2)
        q.execute("screendump", {"filename": PPM})
        time.sleep(0.5)
        q.sendkey("ret")
        wait_log("[pe] wingui.exe exited with code 0", 10)
        time.sleep(0.3)
        q.execute("quit")
        time.sleep(0.5)
        proc.wait(timeout=10)
        q.sock.close()
    finally:
        if proc.poll() is None:
            proc.kill()

    w, h, _ = ppm_to_png(PPM, out)
    print(f"screenshot: {out} ({w}x{h})")
    with open(log, encoding="utf-8", errors="replace") as f:
        text = f.read()
    print(text, end="")
    checks = [
        "ParsaOS x86_64: hello",
        "[pe] loaded DLL parsa_ui.dll at 0x1a0000000 (preferred 0x1b0000000, 1 DIR64 relocs, 1 imports, 1 exports, 0 forwarded)",
        "[pe] DllMain parsa_ui.dll (DLL_PROCESS_ATTACH) -> 1",
        "[win32] Hello from a Windows EXE on ParsaOS!",
        "[pe] hello.exe exited with code 42",
        "-> process killed (user isolation OK)",
        "[win32] winapp: VirtualAlloc ok",
        "[win32] winapp: HeapAlloc ok",
        "[win32] win32 file data",
        "[win32] winapp: forwarded export works",
        "[win32] DispatchMessageW hwnd 1 msg 0x102 wp 0x68 lp 0x1 -> WndProc 0x140001000",
        "[win32] winapp: WndProc got WM_CHAR",
        "[win32] WndProc returned 119",
        "[pe] winapp.exe exited with code 0",
        "[win32] CreateWindowExA \"RealWin Demo\"",
        "[win32] [realwin] Hello from a real compiled Win32 PE!",
        "[win32] [realwin] file write ok",
        "[win32] [realwin] Registry ok",
        "[pe] loaded DLL realwin_dll.dll at 0x1a0020000",
        '[win32] LoadLibraryA "realwin_dll.dll" -> 0x1a0020000 (loaded)',
        "[win32] [realdll] DllMain PROCESS_ATTACH",
        "[pe] DllMain returned ",
        "[win32] [realwin] real DLL ok",
        "[win32] [realwin] WndProc WM_CHAR",
        "[pe] realwin.exe exited with code 7",
        "[pe] wingui.exe loaded at 0x140000000 for ring 3",
        "[win32] CreateWindowExW \"ParsaOS Win32 Demo\" at 340,120 560x320 -> hwnd 1",
        "[win32] TextOutW hdc=1 x=0 y=24 \"hi\"",
        "[win32] PostQuitMessage(0)",
        "[pe] wingui.exe exited with code 0",
        "tick ",
    ]
    failed = [c for c in checks if c not in text]
    for c in checks:
        print(f"{'ok  ' if c in text else 'FAIL'} {c}")
    boot_fb = ("boot: multiboot framebuffer 1280x720x32" in text and
               "[desktop] x86_64 glass desktop ready 1280x720 (multiboot framebuffer" in text)
    vbe_fb = ("bochs vbe id" in text and
              "[desktop] x86_64 glass desktop ready 1280x720" in text)
    fb_ok = (boot_fb or vbe_fb) if uefi else boot_fb
    fb_label = ("boot framebuffer 1280x720x32 (multiboot or Bochs VBE fallback)"
                if uefi else "boot: multiboot framebuffer 1280x720x32 + desktop from framebuffer")
    print(f"{'ok  ' if fb_ok else 'FAIL'} {fb_label}")
    if not fb_ok:
        failed.append(fb_label)
    if failed or (w, h) != (1280, 720):
        print(f"x86 bare-metal boot test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("x86 bare-metal boot test: PASS")


if __name__ == "__main__":
    main()
