#!/usr/bin/env python3
"""Boot ParsaOS in QEMU with ramfb, screendump via monitor, save PNG.

Usage: screenshot.py [output.png]   (default: ../../../docs/screenshot-m4.png)
Waits ~3.5s so a few timer ticks are visible in the status bar.
PPM -> PNG conversion is pure stdlib (zlib), no PIL needed.
"""
import os
import socket
import struct
import subprocess
import sys
import time
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m4.png")
SOCK = "/tmp/parsaos-monitor.sock"
PPM = "/tmp/parsaos-screen.ppm"
LOG = os.path.join(HERE, "qemu.log")


def ppm_to_png(ppm_path, png_path):
    with open(ppm_path, "rb") as f:
        data = f.read()
    # Parse P6 header (whitespace-separated, optional comments).
    tokens, i = [], 0
    while len(tokens) < 4:
        while data[i:i + 1].isspace():
            i += 1
        if data[i:i + 1] == b"#":
            while data[i:i + 1] != b"\n":
                i += 1
            continue
        j = i
        while not data[j:j + 1].isspace():
            j += 1
        tokens.append(data[i:j])
        i = j
    i += 1  # single whitespace after maxval
    assert tokens[0] == b"P6", tokens
    w, h, maxval = int(tokens[1]), int(tokens[2]), int(tokens[3])
    assert maxval == 255
    raw = data[i:i + w * h * 3]
    assert len(raw) == w * h * 3, (len(raw), w, h)
    scan = b"".join(b"\x00" + raw[y * w * 3:(y + 1) * w * 3] for y in range(h))

    def chunk(tag, payload):
        c = struct.pack(">I", len(payload)) + tag + payload
        return c + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)

    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(scan, 9))
           + chunk(b"IEND", b""))
    os.makedirs(os.path.dirname(os.path.abspath(png_path)), exist_ok=True)
    with open(png_path, "wb") as f:
        f.write(png)
    return w, h, raw


def main():
    for p in (SOCK, PPM):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb", "-device", "virtio-keyboard-device", "-display", "none",
        "-serial", f"file:{LOG}", "-monitor", f"unix:{SOCK},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(3.5)
        s = socket.socket(socket.AF_UNIX)
        s.connect(SOCK)
        s.settimeout(5)
        s.recv(4096)
        s.sendall(f"screendump {PPM}\n".encode())
        time.sleep(0.5)
        s.sendall(b"quit\n")
        time.sleep(0.5)
        s.close()
        proc.wait(timeout=10)
    finally:
        if proc.poll() is None:
            proc.kill()
    w, h, raw = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    with open(LOG) as f:
        print(f.read(), end="")


if __name__ == "__main__":
    main()
