#!/usr/bin/env python3
"""List removable USB drives and write a ParsaOS image (ISO or BIOS
disk image) to one of them.

The x86_64 GRUB ISO from `make -C kernel/arch/x86_64 iso` is isohybrid:
writing the raw bytes to a USB stick boots on both BIOS/CSM and UEFI
firmware (disable Secure Boot for the unsigned GRUB image). The raw
BIOS image `target/parsaos-boot.img` also works for legacy BIOS boot.

Usage:
  python3 tools/write_usb.py --list
  python3 tools/write_usb.py --image kernel/arch/x86_64/target/parsaos.iso \
      --device /dev/sdX            # Linux (as root)
  python3 tools/write_usb.py --image ... --disk 2   # Windows (as admin)

The writer refuses non-removable disks unless --force is given, asks
for an explicit confirmation (type the device name), and verifies the
first 64 KiB after writing.
"""
import argparse
import ctypes
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
DEFAULT_ISO = os.path.join(ROOT, "kernel/arch/x86_64/target/parsaos.iso")
DEFAULT_IMG = os.path.join(ROOT, "kernel/arch/x86_64/target/parsaos-boot.img")


def human(n):
    for unit in ("B", "KiB", "MiB", "GiB", "TiB"):
        if n < 1024 or unit == "TiB":
            return f"{n:.1f} {unit}" if unit != "B" else f"{n} B"
        n /= 1024


def is_windows():
    return os.name == "nt"


def list_linux():
    disks = []
    base = "/sys/block"
    if not os.path.isdir(base):
        return disks
    for name in sorted(os.listdir(base)):
        if not name.startswith("sd") and not name.startswith("mmcblk"):
            continue
        path = os.path.join(base, name)
        try:
            removable = open(os.path.join(path, "removable")).read().strip()
            size = int(open(os.path.join(path, "size")).read().strip()) * 512
        except OSError:
            continue
        model = ""
        try:
            model = open(os.path.join(path, "device/model")).read().strip()
        except OSError:
            pass
        if removable == "1" or name.startswith("mmcblk"):
            disks.append({"device": "/dev/" + name, "size": size, "model": model, "removable": True})
    return disks


def list_windows():
    script = (
        "Get-CimInstance Win32_DiskDrive | ForEach-Object { "
        "'{0}|{1}|{2}|{3}' -f $_.Index,$_.InterfaceType,$_.Size,$_.Model }"
    )
    out = subprocess.run(
        ["powershell.exe", "-NoProfile", "-Command", script],
        capture_output=True, text=True, timeout=60,
    )
    disks = []
    for line in out.stdout.splitlines():
        parts = line.strip().split("|", 3)
        if len(parts) != 4:
            continue
        try:
            idx, iface, size, model = int(parts[0]), parts[1], int(parts[2]), parts[3]
        except ValueError:
            continue
        removable = iface.upper() == "USB" or "removable" in model.lower()
        disks.append({
            "disk": idx,
            "device": f"\\\\.\\PhysicalDrive{idx}",
            "size": size,
            "model": model,
            "removable": removable,
            "interface": iface,
        })
    return disks


def print_disks(disks, show_all=False):
    shown = [d for d in disks if show_all or d["removable"]]
    if not shown:
        print("No removable USB disks found." + ("" if show_all else " (use --all to list internal disks)"))
        return
    for d in shown:
        tag = "USB/removable" if d["removable"] else "INTERNAL (--force required)"
        key = d.get("disk", d["device"])
        print(f"  {key}: {human(d['size']):>10}  {tag:<28} {d['model']}")


def confirm(prompt, expected):
    if not sys.stdin.isatty():
        print("Refusing to write without an interactive confirmation (or pass --yes).")
        return False
    print(prompt)
    answer = input(f"Type {expected!r} to erase and write: ")
    return answer.strip() == expected


def write_linux(device, image, yes=False, force=False):
    disks = list_linux()
    match = next((d for d in disks if d["device"] == device), None)
    if match is None:
        print(f"{device} is not a removable sd*/mmcblk device known to this script.")
        if not force:
            return 1
        match = {"size": os.path.getsize(device) if os.path.exists(device) else 0, "removable": False}
    if not match["removable"] and not force:
        print(f"{device} is not marked removable; refusing without --force.")
        return 1
    if os.geteuid() != 0:
        print("Writing a block device requires root (sudo).")
        return 1
    size = os.path.getsize(image)
    if match["size"] and size > match["size"]:
        print(f"Image ({human(size)}) is larger than the target ({human(match['size'])}).")
        return 1
    if not yes and not confirm(
        f"About to ERASE {device} ({human(match['size'])}) and write {image} ({human(size)}).",
        device,
    ):
        print("Aborted.")
        return 1
    with open(image, "rb") as src, open(device, "wb", buffering=0) as dst:
        while True:
            chunk = src.read(1024 * 1024)
            if not chunk:
                break
            dst.write(chunk)
        os.fsync(dst.fileno())
    verify(device, image)
    print(f"Done. Reboot and select the USB device in the firmware boot menu.")
    return 0


def write_windows(disk, image, yes=False, force=False):
    disks = list_windows()
    match = next((d for d in disks if d["disk"] == disk), None)
    if match is None:
        print(f"Disk {disk} not found.")
        return 1
    if not match["removable"] and not force:
        print(f"Disk {disk} ({match['model']}) is not a USB/removable disk; refusing without --force.")
        return 1
    size = os.path.getsize(image)
    if match["size"] and size > match["size"]:
        print(f"Image ({human(size)}) is larger than the target ({human(match['size'])}).")
        return 1
    try:
        admin = bool(ctypes.windll.shell32.IsUserAnAdmin())
    except Exception:
        admin = False
    if not admin:
        print("Writing a physical disk requires an Administrator terminal.")
        return 1
    if not yes and not confirm(
        f"About to ERASE disk {disk} ({match['model']}, {human(match['size'])}) and write {image} ({human(size)}).",
        str(disk),
    ):
        print("Aborted.")
        return 1
    # diskpart clean removes mounted volumes so the raw device is writable.
    script = os.path.join(os.environ.get("TEMP", "."), "parsaos_usb_diskpart.txt")
    with open(script, "w", encoding="ascii") as f:
        f.write(f"select disk {disk}\nclean\n")
    r = subprocess.run(["diskpart", "/s", script], capture_output=True, text=True, timeout=120)
    if r.returncode != 0:
        print("diskpart clean failed:\n" + (r.stdout or "") + (r.stderr or ""))
        return 1
    path = match["device"]
    with open(image, "rb") as src, open(path, "r+b", buffering=0) as dst:
        while True:
            chunk = src.read(1024 * 1024)
            if not chunk:
                break
            dst.write(chunk)
        dst.flush()
        os.fsync(dst.fileno())
    verify(path, image)
    print("Done. Reboot, open the firmware boot menu (F8/F11/Esc) and pick the USB device.")
    return 0


def verify(target, image):
    n = min(64 * 1024, os.path.getsize(image))
    with open(image, "rb") as f:
        want = f.read(n)
    with open(target, "rb") as f:
        got = f.read(n)
    if got != want:
        raise SystemExit("Verification failed: first 64 KiB on the target do not match the image.")
    print(f"Verified first {human(n)} on the target.")


def main():
    ap = argparse.ArgumentParser(description="List removable USB disks and write a ParsaOS image.")
    ap.add_argument("--list", action="store_true", help="list disks and exit")
    ap.add_argument("--all", action="store_true", help="include internal disks in --list")
    ap.add_argument("--image", default=None, help="image to write (default: parsaos.iso, else parsaos-boot.img)")
    ap.add_argument("--device", default=None, help="Linux block device, e.g. /dev/sdb")
    ap.add_argument("--disk", type=int, default=None, help="Windows disk number (see --list)")
    ap.add_argument("--yes", action="store_true", help="skip the interactive confirmation")
    ap.add_argument("--force", action="store_true", help="allow a non-removable target (dangerous)")
    args = ap.parse_args()

    if args.list:
        print_disks(list_linux() if not is_windows() else list_windows(), args.all)
        return 0
    image = args.image
    if image is None:
        image = DEFAULT_ISO if os.path.exists(DEFAULT_ISO) else DEFAULT_IMG
    if not os.path.exists(image):
        print(f"Image not found: {image}")
        print("Build it first: make -C kernel/arch/x86_64 iso   (or test-bios for the BIOS image)")
        return 1
    if is_windows():
        if args.disk is None:
            print("Pass --disk N (see --list).")
            return 1
        return write_windows(args.disk, image, args.yes, args.force)
    if args.device is None:
        print("Pass --device /dev/sdX (see --list).")
        return 1
    return write_linux(args.device, image, args.yes, args.force)


if __name__ == "__main__":
    sys.exit(main())
