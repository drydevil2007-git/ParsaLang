#!/bin/sh
# Build a bootable GRUB multiboot ISO for the x86_64 kernel (M29).
# Needs: grub-mkrescue (Debian/Ubuntu: grub-pc-bin grub-common),
# xorriso and mtools. The GRUB multiboot loader honors the kernel's
# multiboot video-mode request and hands over a 1280x720x32 (or
# taller 1280-wide) linear framebuffer in the multiboot info struct.
# Works for both BIOS (VBE) and UEFI (GOP) firmware: `insmod all_video`
# loads efi_gop/video_bochs before the multiboot command picks a mode.
set -eu
cd "$(dirname "$0")/.."
KERNEL="${1:-kernel/arch/x86_64/target/x86_64-unknown-none/release/parsaos-x86_64}"
OUT="${2:-kernel/arch/x86_64/target/parsaos.iso}"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
mkdir -p "$STAGE/boot/grub"
cp "$KERNEL" "$STAGE/boot/parsaos-x86_64"
cat > "$STAGE/boot/grub/grub.cfg" <<'CFG'
set timeout=0
set default=0
insmod all_video
insmod multiboot
set gfxmode=1280x720x32,1280x720,1920x1080x32,1600x900x32,1366x768x32,1280x768x32,1280x800x32,1280x1024x32,1024x768x32,auto
set gfxpayload=1280x720x32,1920x1080x32,1600x900x32,1366x768x32,1280x768x32,1280x800x32,1280x1024x32,1024x768x32
menuentry "ParsaOS x86_64" {
    multiboot /boot/parsaos-x86_64
    boot
}
CFG
grub-mkrescue -o "$OUT" "$STAGE" >/dev/null 2>&1
echo "ISO: $OUT"
