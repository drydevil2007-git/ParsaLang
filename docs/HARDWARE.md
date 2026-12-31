# Real-hardware test matrix and USB boot guide

> **خلاصه فارسی:** این سند وضعیت تست روی سخت‌افزار واقعی را ثبت می‌کند. مسیرهای
> صدا (Intel HDA)، کیبورد USB (xHCI) و بوت PC (BIOS/MBR، GRUB ISO و UEFI/OVMF)
> در QEMU تأیید شده‌اند؛ برای تست روی PC واقعی از `tools/write_usb.py` استفاده
> کنید تا ISO روی فلش نوشته شود، در BIOS حالت Secure Boot را خاموش و USB را از
> منوی بوت انتخاب کنید. اگر پورت سریال (COM1، 38400 8n1) دارید لاگ کامل را ذخیره
> کنید؛ وگرنه از صفحه عکس بگیرید و خروجی `tools/hw_report.ps1` را ضمیمه کنید.

ParsaOS x86_64 has three hardware paths intended for physical PCs:

| Path | Driver | QEMU verification | Physical PC |
| --- | --- | --- | --- |
| Audio | `kernel/arch/x86_64/src/hda.rs` (Intel HDA, Realtek/generic codec walk) | `make -C kernel/arch/x86_64 test-hda` (WAV: 44.1 kHz stereo S16, 440 Hz, peak 12000) | pending |
| USB keyboard | `kernel/arch/x86_64/src/usb.rs` (xHCI, BIOS handoff, HID boot keyboard) | `make -C kernel/arch/x86_64 test-usb` (`qemu-xhci` + `usb-kbd` typing into Win32 window) | pending |
| Boot | own BIOS MBR + stage2 (`tools/build_boot_image.py`), GRUB BIOS/UEFI ISO (`tools/make_iso.sh`) | `test-bios`, `test-iso`, `test-iso-uefi` (OVMF) | pending |

## Test machine prepared for the first physical run

Inspected with `tools/hw_report.ps1` (Windows 11, 2026-12-31):

- **Board / firmware**: ASUSTeK PRIME H610M-K D4, AMI BIOS 4004 (UEFI).
- **CPU**: 12th Gen Intel Core i3-12100F (4C/8T, no integrated GPU).
- **GPU**: Radeon RX 580 Series (PCI 1002:67df, 4 GB) — the boot framebuffer
  comes from the GPU's UEFI GOP or VBE; GRUB requests
  `1280x720x32, 1920x1080x32, 1600x900x32, 1366x768x32, ..., 1024x768x32`
  and the kernel accepts any 32bpp linear framebuffer at least 1024x768
  (1280x720 preferred; the desktop logical size adapts to 1024x768).
- **Audio**: Realtek ALC897 analog codec (`HDAUDIO\FUNC_01&VEN_10EC&DEV_0897`)
  on the Intel PCH HDA controller, plus an AMD HDMI audio function on the GPU
  and a USB audio device. The driver now ranks Intel/AMD chipset HDA
  controllers above GPU HDMI/DP audio functions, prefers Realtek codecs and
  line-out pins, and unmutes both DAC and pin amps.
- **USB**: Intel USB 3.20 xHCI controller `8086:7ae0` (class 0C:03:30). The
  driver claims OS ownership through the xHCI `USBLEGSUP` extended capability
  if the BIOS still owns the controller, scans every root port, skips
  non-keyboard devices until it finds a HID boot keyboard, and polls root
  ports every 500 ms for hotplug if no keyboard was attached at boot.
- **Storage**: 5 internal disks, no USB stick attached at inspection time.

### Boot checklist for this PC

1. Build the ISO (or BIOS image):

   ```sh
   make -C kernel/arch/x86_64 iso          # target/parsaos.iso (BIOS + UEFI)
   make -C kernel/arch/x86_64 test-bios    # target/parsaos-boot.img (BIOS only)
   ```

2. Write it to a USB stick (erases the stick):

   ```sh
   python3 tools/write_usb.py --list
   python3 tools/write_usb.py --image kernel/arch/x86_64/target/parsaos.iso --device /dev/sdX
   # Windows (Administrator terminal):
   python tools/write_usb.py --list
   python tools/write_usb.py --image kernel\arch\x86_64\target\parsaos.iso --disk N
   ```

   The ISO is isohybrid: the same stick boots legacy BIOS/CSM and UEFI.

3. Firmware settings on the PRIME H610M-K D4:
   - **Disable Secure Boot** (the GRUB image is unsigned; Secure Boot would
     reject it). `Advanced > Secure Boot > Secure Boot Control = Disabled`.
   - Keep UEFI boot enabled; for the legacy BIOS path enable CSM/Legacy
     (if you want to test the raw BIOS image, write `parsaos-boot.img` to a
     separate stick or the same one).
   - Set the USB stick first in the boot order or use the F8 boot menu.
4. Connect a **USB keyboard directly to a rear USB 2.0/3.x port** (hubs are
   still not supported; a keyboard plugged in after boot is picked up by
   root-port hotplug polling) and speakers/headphones to the rear green
   analog jack.
5. Optional serial capture: connect a USB-to-serial adapter to the board's
   COM1 header at 38400 8n1; the kernel logs every boot step to COM1. Without
   serial, take a photo of the desktop and the audio/USB evidence.
6. Expected serial lines:

   ```text
   ParsaOS x86_64: hello from x86_64
     boot: multiboot framebuffer 1280x720x32 at ... (or the Bochs VBE fallback)
   [desktop] x86_64 glass desktop ready 1280x720 ...
   [usb] pci 00:...: ... using firmware BAR ... (or assigned)
   [usb] xHCI running ...
   [usb] port N: reset ok, enabled, speed ...
   [usb] HID keyboard ready: EP0x81 IN ...
   [usb] hotplug: keyboard attached and ready   (if plugged in after boot)
   [hda] pci 00:1f.3 ... using firmware BAR ...
   [hda] codec cad 0 ... vendor 10ec:0897
   [hda] DAC nid ..., pin nid ...
   [hda] played 22050 frames ... 440 Hz ... 500 ms
   ```

   The HDA boot self-test plays a 500 ms 440 Hz tone once at startup; typing
   `hi` + Enter on the USB keyboard should appear in the Win32 demo window
   (`winapp.exe` -> `wingui.exe`) and exit cleanly.

## Known physical-hardware limits

- No USB hub support: a keyboard behind a hub is skipped; plug it directly
  into a root port. Root-port hotplug polling is supported (attach a keyboard
  after boot), but disconnect/replug handling is best-effort.
- A single HID boot keyboard is supported on x86_64 (no mice, mass storage,
  or interrupt-driven xHCI/HDA). On aarch64, a USB mass-storage device can
  also be used as a signed license token for `dongle usb` (raw LBA 0, BOT +
  SCSI READ(10)).
- The x86_64 GUI text is Latin-only (Persian shaping is on aarch64).
- Secure Boot must be disabled; the image is not signed.
- A 1024x768x32 fallback is supported (GRUB/BIOS stage2 pick >=1024 wide,
  >=720 tall; 1280x720 is preferred). If firmware gives no framebuffer at
  least 1024x768x32 and the machine is not Bochs-VBE compatible, the desktop
  still cannot start.
- No AHCI/NVMe storage driver yet: the kernel boots from the USB image and
  keeps ramfs in memory.

## QEMU-only evidence (already in CI)

- `test-hda`: QEMU `intel-hda` + `hda-duplex` + WAV audiodev, 440 Hz tone
  checked for frame count/peak/zero crossings.
- `test-usb`: QEMU `qemu-xhci` boots without a keyboard, hot-attaches
  `usb-kbd` via QMP, then types through the HID boot keyboard into the Win32
  window.
- `test-bios`: own MBR + stage2 loader, VBE 1280x720x32, desktop, PE apps.
- `test-iso`: GRUB multiboot BIOS ISO.
- `test-iso-uefi`: GRUB multiboot ISO under OVMF/q35, screenshot
  `docs/screenshot-m29-uefi.png`.
