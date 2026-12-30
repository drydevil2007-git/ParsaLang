#!/usr/bin/env python3
"""x86_64 Intel HDA audio test: boots the kernel with QEMU's Intel HDA
controller (`intel-hda` + `hda-duplex`) backed by the WAV audiodev,
lets the boot self-test configure the codec and play a 440 Hz stereo
tone, then checks the serial evidence and the WAV file written by QEMU.

The driver discovers the controller over PCI config space (BIOS BAR or
self-assigned BAR when booted without firmware), walks the codec node
tree through immediate commands, routes a DAC to an output pin, unmutes
both amplifiers and runs output stream 0 with a one-entry BDL.
"""
import json
import os
import socket
import struct
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/parsaos-x86_64-qemu")
LOG = os.path.join(HERE, "qemu-hda.log")
WAV = os.path.join(HERE, "target/hda-audio.wav")
SOCK = "/tmp/parsaos-qmp-x86-hda.sock"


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
    assert want_frames - 4096 <= frames <= want_frames + 512, f"frames {frames} vs {want_frames}"
    assert 8000 <= peak <= 13000, f"peak {peak} out of range"
    assert abs(crossings - expected) < expected * 0.1, "wrong tone frequency"
    return frames, peak, crossings


def main():
    for p in (SOCK, LOG, WAV):
        if os.path.exists(p):
            os.unlink(p)
    os.makedirs(os.path.dirname(WAV), exist_ok=True)
    proc = subprocess.Popen([
        "qemu-system-x86_64", "-m", "512M", "-vga", "std",
        "-audiodev", f"wav,id=snd0,path={WAV}",
        "-device", "intel-hda",
        "-device", "hda-duplex,audiodev=snd0",
        "-display", "none",
        "-serial", f"file:{LOG}", "-qmp", f"unix:{SOCK},server,nowait",
        "-no-reboot", "-kernel", KERNEL,
    ], stderr=subprocess.DEVNULL)
    try:
        deadline = time.time() + 20.0
        while time.time() < deadline:
            if os.path.exists(LOG):
                with open(LOG, encoding="utf-8", errors="replace") as f:
                    text = f.read()
                if "[hda] played" in text and "glass desktop ready" in text:
                    break
            time.sleep(0.2)
        time.sleep(1.2)
        q = Qmp(SOCK)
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
        "[hda] pci 00:",
        "[hda] Intel HDA at 0x",
        "[hda] codec cad 0",
        "[hda] audio function group nid 1: widgets 2..5",
        "[hda] DAC nid 2",
        "pin nid 3",
        "[hda] played 22050 frames (88200 bytes, 440 Hz, stereo S16 44100 Hz, 500 ms,",
        "[desktop] x86_64 glass desktop ready 1280x720",
    ]
    missing = [c for c in checks if c not in log]
    for c in checks:
        print(f"{'ok  ' if c in log else 'FAIL'} {c}")
    if missing:
        print(f"x86 HDA audio test: FAIL ({len(missing)} missing checks)")
        sys.exit(1)
    try:
        frames, peak, crossings = check_tone()
    except Exception as e:
        print(f"x86 HDA audio test: FAIL (WAV check: {e})")
        sys.exit(1)
    print(f"x86 HDA audio test: PASS ({len(checks)} checks + WAV: {frames} frames, peak {peak}, {crossings} crossings)")


if __name__ == "__main__":
    main()
