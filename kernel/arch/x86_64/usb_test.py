#!/usr/bin/env python3
"""x86_64 USB test: boots with QEMU's q35 machine + qemu-xhci + usb-kbd
and verifies the xHCI driver + HID boot keyboard path.

Checks serial evidence for PCI discovery/BAR setup, controller reset,
port reset, slot addressing, descriptors, boot protocol, endpoint
configuration, decoded key reports (typed `hi` + Enter) and the Win32
window receiving the characters and exiting cleanly.
"""
import json
import os
import socket
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/parsaos-x86_64-qemu")
LOG = os.path.join(HERE, "qemu-usb.log")
SOCK = "/tmp/parsaos-qmp-x86-usb.sock"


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


def main():
    for p in (SOCK, LOG):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-x86_64", "-machine", "q35", "-m", "512M", "-vga", "std",
        "-device", "qemu-xhci",
        "-display", "none",
        "-serial", f"file:{LOG}", "-qmp", f"unix:{SOCK},server,nowait",
        "-no-reboot", "-kernel", KERNEL,
    ])
    def read_log():
        if os.path.exists(LOG):
            with open(LOG, encoding="utf-8", errors="replace") as f:
                return f.read()
        return ""

    def wait_log(substr, timeout=20.0):
        t0 = time.time()
        while time.time() - t0 < timeout:
            if substr in read_log():
                return True
            time.sleep(0.1)
        return False

    def wait_log_count(substr, count, timeout=15.0):
        t0 = time.time()
        while time.time() - t0 < timeout:
            if read_log().count(substr) >= count:
                return True
            time.sleep(0.1)
        return False

    try:
        wait_log("glass desktop ready")
        q = Qmp(SOCK)
        time.sleep(0.6)
        q.execute("device_add", {"driver": "usb-kbd", "id": "kbd0"})
        wait_log("[usb] hotplug: keyboard attached and ready", 12)
        wait_log("[usb] HID keyboard ready", 8)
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
        for k in ("h", "i", "ret"):
            q.sendkey(k)
        wait_log("[pe] wingui.exe exited with code 0", 10)
        time.sleep(0.3)
        q.execute("quit")
        time.sleep(0.5)
        proc.wait(timeout=10)
        q.sock.close()
    finally:
        if proc.poll() is None:
            proc.kill()

    with open(LOG, encoding="utf-8", errors="replace") as f:
        log = f.read()
    print("=== serial ===")
    print(log, end="")
    checks = [
        "ParsaOS x86_64: hello",
        "[usb] pci 00:",
        "[usb] xHCI at 0x",
        "[usb] xHCI running (polled, interrupts off)",
        "[usb] port 5: reset ok, enabled, speed 3",
        "[usb] slot 1 addressed (EP0 ready)",
        "[usb] device 0627:0001",
        "[usb] interface class 3 subclass 1 protocol 1 (HID boot keyboard = 3/1/1)",
        "[usb] no HID boot keyboard found on any port (hotplug polling enabled)",
        "[usb] hotplug: keyboard attached and ready",
        "[usb] HID keyboard ready: EP0x81 IN, mps 8, interval 7 ms (boot protocol)",
        "[usb] key usage 0x0b -> 0x68",
        "[usb] key usage 0x0c -> 0x69",
        "[win32] winapp: VirtualAlloc ok",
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
        "[win32] TextOutW",
        "[win32] PostQuitMessage(0)",
        "[pe] wingui.exe exited with code 0",
    ]
    missing = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if missing:
        print(f"x86 USB test: FAIL ({len(missing)} missing checks)")
        sys.exit(1)
    print(f"x86 USB test: PASS ({len(checks)} checks)")


if __name__ == "__main__":
    main()
