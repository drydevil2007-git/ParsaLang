#!/usr/bin/env python3
"""Milestone 28 QEMU test: virtio-net, IPv4 stack and the browser.

Boots with `-netdev user,id=n0 -device virtio-net-device,netdev=n0`
and a local HTTP server on the host (reachable as 10.0.2.2 from the
guest through QEMU user networking), then drives the shell:

  - `ifconfig`: virtio-net device, MAC, static 10.0.2.15/24 config
  - `ping 10.0.2.2`: ARP resolution + 3 ICMP echoes
  - `wget http://10.0.2.2:PORT/data.txt /downloads/data.txt`:
    TCP handshake + HTTP/1.0 GET of a 3000-byte body, saved in ramfs
  - `cat /downloads/data.txt`: downloaded bytes readable
  - `browse http://10.0.2.2:PORT/`: fetch + parse a Persian/English
    HTML page and render it in the browser window (screenshot)
  - `scroll 12`: scroll the page down

Asserts serial evidence and saves docs/screenshot-m28.png.
"""
import os
import socket
import subprocess
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m28.png")
PPM = "/tmp/parsaos-screen-m28.ppm"

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp  # noqa: E402

KEYMAP = {
    " ": "spc", "/": "slash", ".": "dot", "-": "minus", "\n": "ret",
    ":": "shift-semicolon", "_": "shift-minus",
}

PORT = 18080

HTML = """<!doctype html>
<html><head><title>ParsaOS Browser Demo</title>
<style>body { font-family: sans-serif; }</style>
</head><body>
<h1>سلام از ParsaOS — مرورگر بومی</h1>
<p>Welcome to the native <b>ParsaOS</b> browser. This page was fetched
over TCP from the host HTTP server through virtio-net and QEMU user
networking, parsed by the kernel HTML subset parser, and laid out with
the shaped Persian glyph metrics of the compositor.</p>
<h2>ویژگی‌ها</h2>
<ul>
<li>virtio-net driver with ARP, IPv4, ICMP, UDP and TCP</li>
<li>DNS resolver and HTTP/1.0 client</li>
<li>HTML subset: headings, paragraphs, lists, code, links, rules</li>
<li>رابط کاربری فارسی با چیدمان راست‌به‌چپ</li>
</ul>
<h2>Persian paragraph</h2>
<p>این یک پاراگراف فارسی است که برای آزمودن شکل‌دهی حروف، اتصال
کلمات و چیدمان راست‌به‌چپ در پنجرهٔ مرورگر نمایش داده می‌شود. متن
فارسی باید به‌درستی شکل بگیرد و از سمت راست تراز شود.</p>
<h2>Code sample</h2>
<pre>fn main() {
    let url = "http://10.0.2.2:18080/";
    browse(url);
}</pre>
<h2>Links</h2>
<p>Read more on the <a href="/about.html">about page</a> or visit the
project page for details about the system.</p>
<hr>
<h2>More text</h2>
<p>Section one adds a few more lines so the page is taller than the
browser window and scrolling can be demonstrated with the scroll
command or the mouse wheel over the window.</p>
<p>Section two repeats the idea with different words: a compact
browser still needs wrapping, spacing, headings and a status bar to
stay readable on a desktop that fits in 1280 by 720 pixels.</p>
<p>Section three closes the demo with a final line of text that sits
below the first screenful of content.</p>
<h2>پایان</h2>
<p>پایان صفحهٔ آزمایشی مرورگر پارسااواس. متشکریم!</p>
</body></html>
"""

DATA_LINE = "ParsaOS download test line %02d: the quick brown fox jumps over the lazy dog.\n"
DATA = "".join(DATA_LINE % i for i in range(1, 41)).encode("ascii")  # 3000 bytes


REMOTE_CATALOG = (
    "# Remote ParsaOS store catalog served over HTTP\n"
    "hello-remote\tRemote Hello\t1.0\tDemos\t"
    f"http://10.0.2.2:{PORT}/hello-remote.deb\t"
    "App installed from a synced remote catalog and HTTP download\n"
).encode("utf-8")
REMOTE_DEB = open(
    os.path.join(HERE, "../../../apps/packages/hello-remote.deb"), "rb"
).read()


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.0"

    def do_GET(self):
        if self.path == "/":
            body, ctype = HTML.encode("utf-8"), "text/html; charset=utf-8"
        elif self.path == "/data.txt":
            body, ctype = DATA, "text/plain; charset=utf-8"
        elif self.path == "/catalog.tsv":
            body, ctype = REMOTE_CATALOG, "text/tab-separated-values; charset=utf-8"
        elif self.path == "/hello-remote.deb":
            body, ctype = REMOTE_DEB, "application/vnd.debian.binary-package"
        else:
            body, ctype = b"not found\n", "text/plain"
            self.send_response(404)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header("Content-Type", ctype)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, fmt, *args):
        sys.stderr.write("[http] " + (fmt % args) + "\n")


def start_server():
    srv = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv


def run_boot(commands):
    sock = "/tmp/parsaos-qmp-m28.sock"
    log = os.path.join(HERE, "qemu-m28.log")
    for p in (sock, PPM, log):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device",
        "-netdev", "user,id=n0",
        "-device", "virtio-net-device,netdev=n0",
        "-display", "none",
        "-serial", f"file:{log}", "-qmp", f"unix:{sock},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(3.0)
        q = Qmp(sock)
        for text, wait, shot in commands:
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch), delay=0.07)
            time.sleep(wait)
            if shot:
                q.execute("screendump", {"filename": PPM})
                time.sleep(0.5)
        q.execute("quit")
        time.sleep(0.5)
        proc.wait(timeout=10)
        q.sock.close()
    finally:
        if proc.poll() is None:
            proc.kill()
    with open(log, encoding="utf-8", errors="replace") as f:
        return f.read()


def main():
    srv = start_server()
    try:
        log = run_boot([
            ("ifconfig", 1.0, False),
            ("dhcp", 2.5, False),
            ("ifconfig", 1.0, False),
            ("netstat", 0.8, False),
            ("ping 10.0.2.2", 2.2, False),
            (f"wget http://10.0.2.2:{PORT}/data.txt /downloads/data.txt", 2.2, False),
            ("cat /downloads/data.txt", 1.2, False),
            (f"store sync http://10.0.2.2:{PORT}/catalog.tsv", 4.0, False),
            ("store", 1.2, False),
            ("store install hello-remote", 4.0, False),
            ("run /apps/hello-remote/usr/bin/hello", 3.0, False),
            (f"browse http://10.0.2.2:{PORT}/", 2.5, True),
            ("scroll 12", 1.0, False),
        ])
    finally:
        srv.shutdown()
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    print("=== serial ===")
    print(log, end="")

    checks = [
        "net: virtio-net at",
        "mac 52:54:00:",
        "[shell] [net] ip 10.0.2.15/24",
        "[shell] [net] gateway 10.0.2.2",
        "[shell] [net] dns 10.0.2.3",
        "[shell] [net] frames rx=",
        "[shell] [net] DHCP lease 10.0.2.15/24 gateway 10.0.2.2 dns 10.0.2.3",
        "[shell] [net] lease ",
        "[shell] [net] tcp connections: 0 active",
        "[shell] [net] ping 10.0.2.2: reply seq=1",
        "[shell] [net] ping 10.0.2.2: 3/3 replies",
        f"[net] GET http://10.0.2.2:{PORT}/data.txt",
        f"[shell] [net] GET http://10.0.2.2:{PORT}/data.txt -> HTTP 200 OK ({len(DATA)} bytes)",
        f"[shell] saved /downloads/data.txt ({len(DATA)} bytes)",
        "[shell] ParsaOS download test line 01:",
        "[shell] ParsaOS download test line 40:",
        "[shell] [store] synced 1 remote app(s) from http://10.0.2.2:18080/catalog.tsv",
        "[shell] hello-remote 1.0 [available] (Demos) - Remote Hello",
        "[store] downloaded http://10.0.2.2:18080/hello-remote.deb (",
        "[shell] [store] installed hello-remote 1.0 (2 packages, 3 files)",
        "[hello-elf] Hello from a Linux ELF on ParsaOS!",
        f"[browser] GET http://10.0.2.2:{PORT}/ -> HTTP 200 (",
        "[browser] title: ParsaOS Browser Demo | url:",
        "[gui] open browser (id",
        "[shell] [browser] ParsaOS Browser Demo - ",
        "[shell] [browser] scroll 12/",
    ]
    missing = [c for c in checks if c not in log]
    if missing:
        print("FAIL: missing evidence:")
        for m in missing:
            print("  -", m)
        sys.exit(1)
    print(f"PASS: {len(checks)} checks (virtio-net, dhcp, ping, wget, remote store, browse, scroll)")


if __name__ == "__main__":
    main()
