#!/usr/bin/env python3
"""Build a BIOS-bootable disk image for the x86_64 kernel (M29).

Real-PC boot path: the image has a 512-byte MBR boot sector (stage 1)
that loads a second-stage loader (stage 2) from LBA 1; stage 2 asks
the BIOS VBE interface (int 10h 4F00/4F01/4F02) for a 1280x720x32 (or
wider/taller, e.g. 1024x768x32 fallback) linear framebuffer, builds a Multiboot1 info structure with
the framebuffer description at 0x9000, switches to unreal mode to copy
the kernel from disk to its ELF physical addresses (0x100000+), and
enters 32-bit protected mode, jumping to the ELF entry point with
EAX=0x2BADB002 and EBX=0x9000 — the same contract GRUB provides for
the multiboot ISO (`tools/make_iso.sh`).

Usage:
    python3 tools/build_boot_image.py <kernel.elf> <out.img>

The machine code was assembled once with keystone-engine (Intel syntax)
and is embedded below as hex, so this script has no build-time
dependencies beyond python3 (like tools/build_win_fixtures.py).
The ELF loader parses PT_LOAD program headers itself; no objcopy.
"""
import os
import struct
import sys

# --- stage 1 (16-bit real mode, loaded by the BIOS at 0x7C00) -----------
#   cli; zero segments; sp=0x7C00; sti; save dl (drive)
#   int 13h AH=42: read 16 sectors from LBA 1 to 0x8000
#   on error: print message via int 10h teletype; else far jmp 0:0x8000
STAGE1 = bytes.fromhex(
    "fa31c08ed88ec08ed0bc007cfb678815427c0000be437cb442678a15427c0000"
    "cd13720c678a15427c0000ea00800000be537cac08c07406b40ecd10ebf5faf4ebfc"
    "0010001000000000080100000000000000"
    "50617273614f5320626f6f743a20737461676531206469736b2072656164206661696c656400")

# --- stage 2 (16-bit, loaded at 0x8000; plus a 32-bit trampoline) ------
#   1. fast A20 (port 0x92)
#   2. VBE: controller info at 0x2000, scan the mode list for a
#      supported graphics mode with linear framebuffer, >=1024 wide,
#      >=720 tall, 32bpp, direct colour (1280x720 preferred, 1024x768
#      fallback); set it with 4F02|0x4000
#   3. build the multiboot info at 0x9000: flags 0x1201 (mem +
#      boot_loader_name + framebuffer), framebuffer addr/pitch/size/
#      bpp/type=1 + 8:8:8 RGB field info, loader name at 0x9200
#   4. enter unreal mode (FS = 4 GB data segment), return to real mode
#   5. zero the kernel image region, then read the kernel from disk in
#      64-sector chunks (int 13h AH=42 into ES=0x1000:0) and copy it
#      to its physical address through FS
#   6. enter protected mode and far-jump (32-bit offset, selector 0x08)
#      to the 32-bit trampoline, which loads flat data segments and
#      jumps to the ELF entry point with eax=0x2BADB002, ebx=0x9000
#
# Patch markers (replaced by this script):
#   0x1A2B3C4D -> kernel physical base (0x100000)
#   0x2B3C4D5E -> kernel image size in dwords (zero + copy length)
#   0x3C4D5E6F -> kernel start LBA (32)
#   0x4D5E6F70 -> kernel sector count
#   90 90 90 EA 00 00 08 00 -> 66 EA <trampoline offset32> 08 00
STAGE2_16 = bytes.fromhex(
    "fa31c08ed88ec08ed0bc007cfb67881567830000e4920c0224fee692b8004fbf002031dbcd1083f84f660f8515010000"
    "66813e002056455341660f8505010000a11020a3758367c70571830000ffff67c70573830000ffff8b360e2031c08ec0"
    "a175838ec0268b0c83c60231c08ec083f9ff74685651b8014fbf0022cd10595e83f84f75dba100222591003d910075d0"
    "813e1222000472c8a114223dd00272c0803e19222075b9803e1b22047407803e1b220675ab66833e28220074a367833d"
    "71830000ff7409673b0573830000739067890d71830000a37383eb8467833d71830000ff745f678b0d71830000b8014f"
    "bf0022cd1083f84f754b66a1282266a36983a11422a36f83b80014a36d83a102203d00037210a131223d001472083d00"
    "407703a36d83678b1d7183000081cb0040b8024fcd1083f84f750a67c6056883000001eb0867c605688300000031c08e"
    "d88ec0bf009031c0b98000f3ab66c70600900112000066c70604907f02000066c706089000fc000066c7064090009200"
    "0067803d6883000001755c66a1698366a3589066c7065c900000000067660fb7056d83000066a3609066c70664900005"
    "000067660fb7056f83000066a36890c6066c9020c6066d9001c6066e9010c6066f9008c606709008c606719008c60672"
    "9000c606739008be9783bf0092acaa08c075fafa670f0115618300000f20c06683c8010f22c0ea0b821800b810008ed8"
    "8ec08ee08ee88ed00f20c06683e0fe0f22c0ea2782000031c08ed88ec08ed0bc007cfbb800108ec066bf4d3c2b1a66b9"
    "5e4d3c2b6631c064676689076683c704664975f36766c705778300006f5e4d3c6766c7057b830000706f5e4d6766c705"
    "7f8300004d3c2b1a66a17b836685c0660f84800000006683f840760666b84000000066a38383a3898366a1778366a38f"
    "836766c7059383000000000000be8783678a1567830000b442cd13726467668b0d8383000066c1e1096631f667668b3d"
    "7f83000026678a066467880766466647664975f06766893d7f83000066a183836766010577830000676629057b830000"
    "66e972fffffffa670f0115618300000f20c06683c8010f22c0909090ea0000080031c08ed88ec0beaf83ac08c07406b4"
    "0ecd10ebf5faf4ebfc0000000000000000ffff0000009acf00ff0000000092cf00ffff0000009a8f00ff00000000928f"
    "0027003983000000000000000000000000ffffffff000000000000000000000000000000000000100040000000001000"
    "0000000000000050617273614f532042494f5320626f6f746c6f616465720050617273614f5320626f6f743a20646973"
    "6b2072656164206661696c65640050617273614f5320626f6f743a206e6f20564245203130323478373638783332206d"
    "6f64652c20636f6e74696e75696e672073657269616c2d6f6e6c7900"
)

# --- 32-bit trampoline (assembled with keystone KS_MODE_32) ------------
#   mov ax,0x10; load ds/es/fs/gs/ss; esp=0x7C00
#   mov edx, <ELF entry>; mov eax,0x2BADB002; mov ebx,0x9000; jmp edx
STAGE2_32 = bytes.fromhex(
    "66b81000668ed8668ec0668ee0668ee8668ed0bc007c0000ba5a5a5a5ab802b0ad2bbb00900000ffe2")

KERNEL_LBA = 32
STAGE2_SECTORS = 16
MARK_BASE = 0x1A2B3C4D
MARK_DWORDS = 0x2B3C4D5E
MARK_LBA = 0x3C4D5E6F
MARK_SECTORS = 0x4D5E6F70
MARK_ENTRY = 0x5A5A5A5A
FARJUMP_PLACEHOLDER = bytes([0x90, 0x90, 0x90, 0xEA, 0x00, 0x00, 0x08, 0x00])


def parse_elf(kernel_path):
    data = open(kernel_path, "rb").read()
    if data[:4] != b"\x7fELF" or data[4] != 2:
        raise SystemExit(f"{kernel_path}: not an ELF64 file")
    entry = struct.unpack_from("<Q", data, 24)[0]
    phoff = struct.unpack_from("<Q", data, 32)[0]
    phentsize, phnum = struct.unpack_from("<HH", data, 54)
    segs = []
    for i in range(phnum):
        off = phoff + i * phentsize
        p_type, _flags, p_offset, _vaddr, p_paddr, p_filesz, p_memsz, _align = (
            struct.unpack_from("<IIQQQQQQ", data, off))
        if p_type == 1:
            segs.append((p_paddr, data[p_offset:p_offset + p_filesz], p_memsz))
    if not segs:
        raise SystemExit(f"{kernel_path}: no PT_LOAD segments")
    base = min(s[0] for s in segs)
    end = max(s[0] + s[2] for s in segs)
    flat = bytearray(end - base)
    for paddr, content, _memsz in segs:
        flat[paddr - base:paddr - base + len(content)] = content
    return entry, base, bytes(flat)


def patch_marker(buf, marker, value):
    pat = struct.pack("<I", marker)
    i = buf.find(pat)
    if i < 0:
        raise SystemExit(f"boot loader marker {marker:#x} not found")
    while i >= 0:
        buf[i:i + 4] = struct.pack("<I", value)
        i = buf.find(pat, i + 4)


def build(kernel_path, out_path):
    entry, base, flat = parse_elf(kernel_path)
    sectors = (len(flat) + 511) // 512
    pm32_off = (len(STAGE2_16) + 15) & ~15
    pm32_lin = 0x8000 + pm32_off
    stage2 = bytearray(STAGE2_16) + b"\x90" * (pm32_off - len(STAGE2_16)) + STAGE2_32
    idx = stage2.find(FARJUMP_PLACEHOLDER)
    if idx < 0:
        raise SystemExit("pm32 far-jump placeholder not found")
    stage2[idx:idx + 8] = bytes([0x66, 0xEA]) + struct.pack("<I", pm32_lin) + struct.pack("<H", 0x08)
    patch_marker(stage2, MARK_BASE, base)
    patch_marker(stage2, MARK_DWORDS, (len(flat) + 3) // 4)
    patch_marker(stage2, MARK_LBA, KERNEL_LBA)
    patch_marker(stage2, MARK_SECTORS, sectors)
    patch_marker(stage2, MARK_ENTRY, entry)
    if len(stage2) > STAGE2_SECTORS * 512:
        raise SystemExit(f"stage2 too large: {len(stage2)} bytes")
    if len(STAGE1) > 440:
        raise SystemExit(f"stage1 too large for MBR: {len(STAGE1)} bytes")
    total = KERNEL_LBA + sectors
    img = bytearray(total * 512)
    img[0:len(STAGE1)] = STAGE1
    # MBR partition table: one active Linux partition from LBA 1 to the end.
    pe = 446
    img[pe] = 0x80
    img[pe + 1:pe + 4] = bytes([0x00, 0x02, 0x00])
    img[pe + 4] = 0x83
    img[pe + 5:pe + 8] = bytes([0xFE, 0xFF, 0xFF])
    struct.pack_into("<II", img, pe + 8, 1, total - 1)
    img[510] = 0x55
    img[511] = 0xAA
    img[512:512 + len(stage2)] = stage2
    img[KERNEL_LBA * 512:KERNEL_LBA * 512 + len(flat)] = flat
    if len(img) < 1024 * 1024:
        img.extend(b"\x00" * (1024 * 1024 - len(img)))
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(img)
    print(f"boot image {out_path}: ELF entry {entry:#x}, kernel base {base:#x}, "
          f"{len(flat)} bytes ({sectors} sectors), stage2 {len(stage2)} bytes")


def main():
    if len(sys.argv) != 3:
        print(__doc__)
        raise SystemExit("usage: build_boot_image.py <kernel.elf> <out.img>")
    build(sys.argv[1], sys.argv[2])


if __name__ == "__main__":
    main()
