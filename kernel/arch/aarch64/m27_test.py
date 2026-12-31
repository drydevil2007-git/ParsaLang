#!/usr/bin/env python3
"""Milestone 27 QEMU test: native SQL database, PDF printing and the
signed license dongle.

Boot 1 (fresh 1 MiB virtio-blk disk):
  - `db run /sql/demo.sql`: CREATE/INSERT Persian+English rows,
    SELECT with ORDER BY and WHERE, printed in the terminal/serial
  - interactive SQL: INSERT, SELECT COUNT(*), UPDATE, DELETE
  - `dongle`: RSA-1024/SHA-256 signed license accepted (vendor,
    licensee, app, seats, expiry, capability granted)
  - `dongle verify /etc/parsa-dongle-bad.lic`: tampered signature rejected
  - `sync`: ramfs + /var/lib/parsadb/customers.db written to ParsaFS
Boot 2 (same disk):
  - boot log shows `[db] loaded 1 table(s) from /var/lib/parsadb`
  - `db` lists the persisted table; SELECT returns the Persian rows
  - `print /notes/fa.txt /out.pdf`: renders a 612x792 PDF with
    shaped Persian text; `file /out.pdf` detects the PDF
Saves docs/screenshot-m27.png from boot 2.
"""
import os
import subprocess
import sys
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KERNEL = os.path.join(HERE, "target/aarch64-unknown-none/release/parsaos-aarch64")
IMG = os.path.join(HERE, "target/m27-test.img")
OUT = sys.argv[1] if len(sys.argv) > 1 else os.path.join(HERE, "../../../docs/screenshot-m27.png")
PPM = "/tmp/parsaos-screen-m27.ppm"
DONGLE_IMG = os.path.join(HERE, "target/m27-dongle.img")

sys.path.insert(0, HERE)
from screenshot import ppm_to_png  # noqa: E402
from gui_test import Qmp  # noqa: E402

KEYMAP = {
    " ": "spc", "/": "slash", ".": "dot", "-": "minus", "\n": "ret",
    "*": "shift-8", "'": "apostrophe", "=": "equal", "(": "shift-9",
    ")": "shift-0", ",": "comma", ";": "semicolon", "_": "shift-minus",
}


def run_boot(tag, commands, screenshot=False):
    sock = f"/tmp/parsaos-qmp-m27-{tag}.sock"
    log = os.path.join(HERE, f"qemu-m27-{tag}.log")
    for p in (sock, PPM if screenshot else sock):
        if os.path.exists(p):
            os.unlink(p)
    proc = subprocess.Popen([
        "qemu-system-aarch64", "-machine", "virt", "-cpu", "cortex-a72",
        "-m", "512M", "-device", "ramfb",
        "-device", "virtio-tablet-device,id=tablet0",
        "-device", "virtio-keyboard-device",
        "-device", "virtio-blk-device,drive=hd0",
        "-drive", f"if=none,file={IMG},format=raw,id=hd0",
        "-device", "qemu-xhci",
        "-drive", f"if=none,file={DONGLE_IMG},format=raw,id=dongle",
        "-device", "usb-storage,drive=dongle",
        "-display", "none",
        "-serial", f"file:{log}", "-qmp", f"unix:{sock},server,nowait",
        "-kernel", KERNEL,
    ])
    try:
        time.sleep(2.8)
        q = Qmp(sock)
        for text, wait in commands:
            for ch in text + "\n":
                q.sendkey(KEYMAP.get(ch, ch))
            time.sleep(wait)
        if screenshot:
            time.sleep(0.7)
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
    os.makedirs(os.path.dirname(IMG), exist_ok=True)
    with open(IMG, "wb") as f:
        f.truncate(1024 * 1024)
    lic_path = os.path.join(HERE, "../../../apps/licenses/parsa-dongle.lic")
    with open(lic_path, "rb") as f:
        lic = f.read()
    with open(DONGLE_IMG, "wb") as f:
        f.write(lic)
        f.truncate(1024 * 1024)

    log1 = run_boot("boot1", [
        ("db run /sql/demo.sql", 2.2),
        ("db insert into customers values (4, 'reza', 'mashhad')", 1.0),
        ("db select count(*) from customers", 1.0),
        ("db update customers set city = 'tehran' where id = 2", 1.0),
        ("db select name from customers where city = 'tehran' order by id", 1.2),
        ("db delete from customers where id = 4", 1.0),
        ("dongle", 1.2),
        ("dongle usb", 1.2),
        ("dongle verify /etc/parsa-dongle-bad.lic", 1.2),
        ("sync", 1.5),
    ])
    with open(IMG, "rb") as f:
        magic = f.read(8)

    log2 = run_boot("boot2", [
        ("db", 1.0),
        ("db select name, city from customers order by id", 1.2),
        ("print /notes/fa.txt /out.pdf", 2.5),
        ("file /out.pdf", 1.2),
    ], screenshot=True)
    w, h, _ = ppm_to_png(PPM, OUT)
    print(f"screenshot: {OUT} ({w}x{h})")
    print("=== boot 1 serial ===")
    print(log1, end="")
    print("=== boot 2 serial ===")
    print(log2, end="")

    checks1 = [
        "ramfs: 35 files seeded",
        "[shell] [db] ok: table customers created",
        "[shell] [db] ok: 3 rows inserted into customers",
        "[shell] [db] id | name | city",
        "[shell] [db] 1 | علی رضایی | تهران",
        "[shell] [db] 2 | Sara Ahmadi | Shiraz",
        "[shell] [db] 3 | مریم کریمی | تهران",
        "[shell] [db] (3 rows)",
        "[shell] [db] name",
        "[shell] [db] علی رضایی",
        "[shell] [db] مریم کریمی",
        "[shell] [db] (2 rows)",
        "[shell] [db] ok: 1 row inserted into customers",
        "[shell] [db] count",
        "[shell] [db] 4",
        "[shell] [db] (1 row)",
        "[shell] [db] ok: 1 row updated in customers",
        "[shell] [db] Sara Ahmadi",
        "[shell] [db] (1 row)",
        "[shell] [db] ok: 1 row deleted from customers",
        "[shell] dongle: license VALID (RSA-1024/SHA-256 signature verified)",
        "[shell]   vendor: ParsaSoft",
        "[shell]   licensee: شرکت نمونه حسابداری",
        "[shell]   app: parsa-accounting",
        "[shell]   seats: 5",
        "[shell]   expires: 2027-12-31",
        "[shell]   capability: granted to parsa-accounting",
        "[dongle] valid license for parsa-accounting (ParsaSoft)",
        "usb: dongle token ready (391 bytes from USB mass-storage LBA 0)",
        "[shell] [dongle] USB token: license VALID (RSA-1024/SHA-256 signature verified)",
        "[dongle] valid USB token license for parsa-accounting (ParsaSoft)",
        "[shell] dongle: INVALID license (signature verification failed): dongle missing or tampered",
        "[dongle] rejected /etc/parsa-dongle-bad.lic: signature verification failed",
        "[shell] synced 36 files (",
    ]
    checks2 = [
        "pfs: loaded 36 files (",
        "[db] loaded 1 table(s) from /var/lib/parsadb",
        "[shell] table customers (3 columns, 3 rows)",
        "[shell] [db] name | city",
        "[shell] [db] علی رضایی | تهران",
        "[shell] [db] Sara Ahmadi | tehran",
        "[shell] [db] مریم کریمی | تهران",
        "[shell] [db] (3 rows)",
        "[shell] [print] wrote /out.pdf (",
        "1 page, 4 lines, 3 Persian RTL)",
        "[shell] [print] PDF 1.4 with embedded 612x792 RGB page image (render-to-PDF) + 1 selectable Latin text line(s)",
        "[shell] /out.pdf (",
        "[shell]   PDF document (ParsaOS print output)",
        "[shell]   profile: native Parsa",
        "tick ",
    ]
    failed = []
    for label, log, checks in (("boot1", log1, checks1), ("boot2", log2, checks2)):
        for c in checks:
            ok = c in log
            print(f"{'ok  ' if ok else 'FAIL'} [{label}] {c}")
            if not ok:
                failed.append((label, c))
    if magic != b"PARSAFS1":
        print(f"FAIL disk magic = {magic!r}")
        failed.append(("disk", "magic"))
    else:
        print("ok   [disk] superblock magic PARSAFS1")
    if failed or (w, h) != (1280, 720):
        print(f"m27 test: FAIL ({len(failed)} checks, screenshot {w}x{h})")
        sys.exit(1)
    print("m27 test: PASS")


if __name__ == "__main__":
    main()
