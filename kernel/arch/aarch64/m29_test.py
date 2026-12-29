#!/usr/bin/env python3
"""Milestone 29 QEMU test: virtio-snd audio + PCIe xHCI USB keyboard.

Boots with a virtio-sound-device backed by QEMU's WAV audiodev and a
qemu-xhci controller with a usb-kbd (and no virtio keyboard, so every
keystroke travels over the xHCI HID boot-protocol path), then drives
the shell:

  - `sound`: virtio-snd device, modern transport, playback stream
  - `beep 440 500`: synthesizes and plays a 440 Hz stereo S16 tone
    through the control + tx virtqueues; the WAV file written by QEMU
    is checked on the host for format, duration and signal level
  - `usb`: xHCI controller, slot, port, HID keyboard endpoint
  - `echo usb-ok`: typed over the USB keyboard (reports decoded from
    interrupt-IN transfer events and pushed into the shell key ring)

Asserts serial + WAV evidence and saves docs/screenshot-m29.png.
"""
import os
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m29.png")
PPM = "/tmp/parsaos-screen-m29.ppm"
WAV = os.path.join(HERE, "target/m29-audio.wav")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp  # noqa: E402

KEYMAP = {
    " ": "spc", "/": "slash", ".": "dot", "-": "minus", "\n": "ret",
    ":": "shift-semicolon", "_": "shift-minus",
}


def parse_wav(path):
    data = open(path, "rb").read()
    if len(data) < 44 or data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError("not a RIFF/WAVE file")
    pos = 12
    fmt = None
    pcm = None
    while pos + 8 <= len(data):
        cid = data[pos:pos + 4]
        size = struct.unpack_from("<I", data, pos + 4)[0]
        body = data[pos + 8:pos + 8 + size] if size != 0xFFFFFFFF else data[pos + 8:]
        if cid == b"fmt ":
            fmt = struct.unpack_from("<HHIIHH", body, 0)
        elif cid == b"data":
            pcm = body
            break
        pos += 8 + size + (size & 1)
    if fmt is None or pcm is None:
        raise ValueError("missing fmt/data chunk")
    return fmt, pcm


def check_tone(freq=440, ms=500):
    fmt, pcm = parse_wav(WAV)
    tag, channels, rate, _byte_rate, _align, bits = fmt
    frames = len(pcm) // 4
    samples = struct.unpack_from(f"<{frames * 2}h", pcm, 0)
    peak = max(max(samples), -min(samples))
    left = samples[0::2]
    right = samples[1::2]
    assert left == right, "stereo channels differ"
    start = frames // 5
    end = frames - frames // 5
    crossings = 0
    prev = left[start]
    for s in left[start + 1:end]:
        if (prev < 0) != (s < 0):
            crossings += 1
        prev = s
    expected = (end - start) * 2 * freq / rate
    print(f"wav: {tag=} {channels=} {rate=} {bits=} frames={frames} peak={peak} "
          f"crossings={crossings} (expected ~{expected:.0f})")
    assert tag == 1 and channels == 2 and rate == 44100 and bits == 16, "bad WAV format"
    want_frames = rate * ms // 1000
    assert want_frames - 1024 <= frames <= want_frames + 64, f"frames {frames} vs {want_frames}"
    assert 8000 <= peak <= 13000, f"peak {peak} out of range"
    assert abs(crossings - expected) < expected * 0.1, "wrong tone frequency"
    return frames, peak, crossings


def run_boot(commands):
    sock = "/tmp/parsaos-qmp-m29.sock"
    log = os.path.join(HERE, "qemu-m29.log")
    for p in (sock, PPM, log, WAV):
        if os.path.exists(p):
            os.unlink(p)
    os.makedirs(os.path.dirname(WAV), exist_ok=True)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "qemu-xhci", "-device", "usb-kbd",
        "-audiodev", f"wav,id=snd0,path={WAV}",
        "-device", "virtio-sound-device,audiodev=snd0",
        "-global", "virtio-mmio.force-legacy=false",
        "-display", "none",
        "-serial", f"file:{log}", "-qmp", f"unix:{sock},server,nowait",
        "-kernel", KERNEL,
    ], stderr=subprocess.DEVNULL)
    try:
        time.sleep(3.5)
        q = Qmp(sock)
        for text, wait, shot in commands:
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch), delay=0.09)
            time.sleep(wait)
            if shot:
                q.execute("screendump", {"filename": PPM})
                time.sleep(0.5)
        q.execute("quit")
        time.sleep(0.6)
        proc.wait(timeout=10)
        q.sock.close()
    finally:
        if proc.poll() is None:
            proc.kill()
    with open(log, encoding="utf-8", errors="replace") as f:
        return f.read()


def main():
    log = run_boot([
        ("sound", 0.9, False),
        ("beep 440 500", 1.6, False),
        ("usb", 0.9, False),
        ("echo usb-ok", 1.2, True),
    ])
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    print("=== serial ===")
    print(log, end="")

    checks = [
        "sound: virtio-snd at",
        "sound: playback stream 0 ready (stereo S16 44100 Hz)",
        "[shell] [sound] virtio-snd at",
        "(modern), 2 stream(s), playback stream 0",
        "[sound] beep 440 Hz 500 ms",
        "[sound] played 22050 frames (88200 bytes, 440 Hz, stereo S16 44100 Hz, 22 chunks, 500 ms)",
        "[shell] [sound] played 22050 frames",
        "[usb] pci 00:02.0",
        "usb: xHCI at 0x10000000 (version 0x100,",
        "usb: port 5: reset ok, enabled, speed 3",
        "usb: HID keyboard ready: EP0x81 IN, mps 8, interval 7 ms (boot protocol)",
        "[shell] [usb] xHCI at 0x10000000: slot 1, port 5, speed 3, HID keyboard EP0x81 IN mps 8,",
        "[usb] key usage 0x08 -> 0x65",
        "[usb] key usage 0x2d -> 0x2d",
        "[shell] parsa> echo usb-ok",
        "[shell] usb-ok",
    ]
    missing = [c for c in checks if c not in log]
    if missing:
        print("FAIL: missing evidence:")
        for m in missing:
            print("  -", m)
        sys.exit(1)
    try:
        frames, peak, crossings = check_tone()
    except Exception as e:
        print(f"FAIL: WAV check: {e}")
        sys.exit(1)
    print(f"PASS: {len(checks)} checks + WAV ({frames} frames, peak {peak}, {crossings} zero crossings)")
    print("  (virtio-snd tone + xHCI USB HID keyboard driving the shell)")


if __name__ == "__main__":
    main()
