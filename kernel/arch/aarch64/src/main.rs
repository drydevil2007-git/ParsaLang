//! ParsaOS aarch64 kernel bring-up — milestone 4: framebuffer.
//! Milestones 1-3: boot, exception vectors, GICv2, generic timer,
//! EL1 MMU (identity map + high-VA page), frame allocator.
//! Milestone 4 adds a ramfb framebuffer (fw_cfg DMA) with a bitmap
//! font, Latin + Persian («پارسا», joined forms) rendering.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicU64, Ordering};

// Entry: set stack, zero BSS, call kernel_main. QEMU virt enters at EL1
// (EL1h, using SP_EL1).
global_asm!(
    r#"
    .section .text.boot
    .global _start
_start:
    // Enable FP/SIMD at EL1 (CPACR_EL1.FPEN=0b11): rustc may emit NEON
    // for memcpy/pattern code; without this it traps with EC=0x7.
    mov x0, #(0b11 << 20)
    msr cpacr_el1, x0
    isb
    ldr x0, =__stack_top
    mov sp, x0
    ldr x0, =__bss_start
    ldr x1, =__bss_end
1:  cmp x0, x1
    b.hs 2f
    str xzr, [x0], #8
    b 1b
2:  bl kernel_main
3:  wfe
    b 3b
"#
);

// ---------------------------------------------------------------------
// Exception vector table (EL1) + entry stubs.
//
// 16 entries x 0x80 bytes, table 0x800-aligned for VBAR_EL1:
//   0x000 Current EL, SP_EL0 : sync / IRQ / FIQ / SError
//   0x200 Current EL, SP_ELx : sync / IRQ / FIQ / SError  <- we run here
//   0x400 Lower EL, AArch64  : sync / IRQ / FIQ / SError
//   0x600 Lower EL, AArch32  : sync / IRQ / FIQ / SError
// Every entry saves x0-x30 + ELR_EL1 + SPSR_EL1, calls a Rust handler,
// restores, and erets. The sync handler never returns (halts), but the
// stub is written so it could.
global_asm!(
    r#"
    .section .text.vectors, "ax"
    .align 11
    .global exception_vectors
exception_vectors:
    .align 7
    b sync_entry          // Current EL SP0 sync
    .align 7
    b irq_entry           // Current EL SP0 IRQ
    .align 7
    b unexpected_entry    // Current EL SP0 FIQ
    .align 7
    b unexpected_entry    // Current EL SP0 SError
    .align 7
    b sync_entry          // Current EL SPx sync
    .align 7
    b irq_entry           // Current EL SPx IRQ
    .align 7
    b unexpected_entry    // Current EL SPx FIQ
    .align 7
    b unexpected_entry    // Current EL SPx SError
    .align 7
    b sync_entry          // Lower EL A64 sync
    .align 7
    b irq_entry           // Lower EL A64 IRQ
    .align 7
    b unexpected_entry    // Lower EL A64 FIQ
    .align 7
    b unexpected_entry    // Lower EL A64 SError
    .align 7
    b sync_entry          // Lower EL A32 sync
    .align 7
    b irq_entry           // Lower EL A32 IRQ
    .align 7
    b unexpected_entry    // Lower EL A32 FIQ
    .align 7
    b unexpected_entry    // Lower EL A32 SError

    .section .text
    .macro SAVE_REGS
    sub sp, sp, #272
    stp x0,  x1,  [sp, #0]
    stp x2,  x3,  [sp, #16]
    stp x4,  x5,  [sp, #32]
    stp x6,  x7,  [sp, #48]
    stp x8,  x9,  [sp, #64]
    stp x10, x11, [sp, #80]
    stp x12, x13, [sp, #96]
    stp x14, x15, [sp, #112]
    stp x16, x17, [sp, #128]
    stp x18, x19, [sp, #144]
    stp x20, x21, [sp, #160]
    stp x22, x23, [sp, #176]
    stp x24, x25, [sp, #192]
    stp x26, x27, [sp, #208]
    stp x28, x29, [sp, #224]
    str x30, [sp, #240]
    mrs x9, elr_el1
    mrs x10, spsr_el1
    str x9,  [sp, #248]
    str x10, [sp, #256]
    .endm

    .macro RESTORE_REGS
    ldr x9,  [sp, #248]
    ldr x10, [sp, #256]
    msr elr_el1, x9
    msr spsr_el1, x10
    ldp x0,  x1,  [sp, #0]
    ldp x2,  x3,  [sp, #16]
    ldp x4,  x5,  [sp, #32]
    ldp x6,  x7,  [sp, #48]
    ldp x8,  x9,  [sp, #64]
    ldp x10, x11, [sp, #80]
    ldp x12, x13, [sp, #96]
    ldp x14, x15, [sp, #112]
    ldp x16, x17, [sp, #128]
    ldp x18, x19, [sp, #144]
    ldp x20, x21, [sp, #160]
    ldp x22, x23, [sp, #176]
    ldp x24, x25, [sp, #192]
    ldp x26, x27, [sp, #208]
    ldp x28, x29, [sp, #224]
    ldr x30, [sp, #240]
    add sp, sp, #272
    .endm

sync_entry:
    SAVE_REGS
    bl sync_handler
    RESTORE_REGS
    eret

irq_entry:
    SAVE_REGS
    bl irq_handler
    RESTORE_REGS
    eret

unexpected_entry:
    SAVE_REGS
    bl unexpected_handler
    RESTORE_REGS
    eret
"#
);

extern "C" {
    static exception_vectors: u8;
}

// ---------------------------------------------------------------------
// PL011 UART on QEMU virt.
const UART0: usize = 0x0900_0000;
const UART_DR: usize = UART0;
const UART_FR: usize = UART0 + 0x18;
const UART_FR_TXFF: u32 = 1 << 5;

struct Uart;

impl Uart {
    fn putc(&self, c: u8) {
        unsafe {
            while read_volatile(UART_FR as *const u32) & UART_FR_TXFF != 0 {}
            write_volatile(UART_DR as *mut u32, c as u32);
        }
    }
}

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.putc(b'\r');
            }
            self.putc(b);
        }
        Ok(())
    }
}

fn current_el() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, CurrentEL", out(reg) v) };
    (v >> 2) & 0b11
}

fn mpidr() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, MPIDR_EL1", out(reg) v) };
    v
}

fn midr() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, MIDR_EL1", out(reg) v) };
    v
}

// ---------------------------------------------------------------------
// MMU (EL1, 4K granule) + physical frame allocator — milestone 3.
//
// Design choices (simplicity first, refine later):
// - T0SZ=25 => 39-bit VA, translation starts at level 1, so each L1
//   entry is a 1GB block. Two blocks identity-map everything we touch:
//     L1[0] 0x00000000..0x40000000  Device-nGnRE (GIC, UART, virtio...)
//     L1[1] 0x40000000..0x80000000  Normal WB cacheable (RAM, 512M fitted)
//   Identity mapping means enabling the MMU doesn't move the ground
//   under running code, stack, vectors or page tables themselves.
// - One extra L1 entry (index 64, VA 0x10_0000_0000) points to L2->L3
//   tables so we can map a single 4K page at a high VA as a proof that
//   real page-granular translation works, not just blocks.
// - MAIR: Attr0 = Device-nGnRE (0x04), Attr1 = Normal WB RA/WA (0xFF).
// - Kernel-only RW (AP=00), AF set (no access-flag faults), inner
//   shareable for RAM; device block PXN+UXN, RAM UXN (EL1 may execute).
// - TTBR1 walks disabled (EPD1); no ASIDs, no user space yet.

const PAGE_SIZE: usize = 4096;
const ATTR_DEVICE: u64 = 0; // MAIR index 0
const ATTR_NORMAL: u64 = 1; // MAIR index 1

const DESC_VALID: u64 = 1 << 0;
const DESC_TABLE: u64 = 1 << 1; // table (L1/L2) or page (L3); 0 = block
const DESC_AF: u64 = 1 << 10;
const DESC_SH_INNER: u64 = 0b11 << 8;
const DESC_PXN: u64 = 1 << 53;
const DESC_UXN: u64 = 1 << 54;

fn block_desc(pa: u64, attr: u64, device: bool) -> u64 {
    let mut d = pa | DESC_VALID | (attr << 2) | DESC_AF;
    if device {
        d |= DESC_PXN | DESC_UXN; // never execute from MMIO
    } else {
        d |= DESC_SH_INNER | DESC_UXN; // RAM: shareable, EL1-exec only
    }
    d
}

fn table_desc(table_pa: u64) -> u64 {
    table_pa | DESC_VALID | DESC_TABLE | DESC_AF
}

fn page_desc(pa: u64) -> u64 {
    pa | DESC_VALID | DESC_TABLE | (ATTR_NORMAL << 2) | DESC_AF | DESC_SH_INNER | DESC_UXN
}

#[repr(C, align(4096))]
struct PageTable([u64; 512]);

static mut L1_TABLE: PageTable = PageTable([0; 512]);
static mut L2_TABLE: PageTable = PageTable([0; 512]); // for high-VA test page
static mut L3_TABLE: PageTable = PageTable([0; 512]);

/// VA where the allocator self-test maps one frame (64GB, L1 index 64).
const TEST_VA: usize = 0x10_0000_0000;

fn mmu_init() {
    unsafe {
        let l1 = &raw mut L1_TABLE.0;
        let l2 = &raw mut L2_TABLE.0;
        let l3 = &raw mut L3_TABLE.0;
        (*l1)[0] = block_desc(0x0000_0000, ATTR_DEVICE, true);
        (*l1)[1] = block_desc(0x4000_0000, ATTR_NORMAL, false);
        (*l1)[TEST_VA >> 30] = table_desc(l2 as u64);
        (*l2)[0] = table_desc(l3 as u64);
        // L3[0] filled in later by map_test_page(), once a frame is allocated.

        // MAIR_EL1: Attr0 Device-nGnRE, Attr1 Normal WB RA/WA.
        asm!("msr MAIR_EL1, {}", in(reg) 0xFF04u64);
        // TCR_EL1: T0SZ=25 (39-bit VA), WB RA/WA walks, inner shareable,
        // 4K granule (TG0=0), EPD1=1 (no TTBR1), IPS=40-bit PA.
        let tcr: u64 = 25 | (1 << 8) | (1 << 10) | (0b11 << 12) | (1 << 23) | (0b010 << 32);
        asm!("msr TCR_EL1, {}", in(reg) tcr);
        asm!("msr TTBR0_EL1, {}", in(reg) l1 as u64);

        // Make table writes visible, drop stale TLB entries, then enable.
        asm!("dsb sy");
        asm!("tlbi vmalle1");
        asm!("dsb sy");
        asm!("isb");

        let mut sctlr: u64;
        asm!("mrs {}, SCTLR_EL1", out(reg) sctlr);
        sctlr |= (1 << 0) | (1 << 2) | (1 << 12); // M (MMU) | C (D-cache) | I (I-cache)
        asm!("msr SCTLR_EL1, {}", in(reg) sctlr);
        asm!("isb");
    }
}

/// Map `frame_pa` at TEST_VA (4K page, Normal WB) and flush the TLB.
fn map_test_page(frame_pa: usize) {
    unsafe {
        let l3 = &raw mut L3_TABLE.0;
        (*l3)[0] = page_desc(frame_pa as u64);
        asm!("dsb sy");
        asm!("tlbi vmalle1is");
        asm!("dsb sy");
        asm!("isb");
    }
}

// ---------------------------------------------------------------------
// Physical frame allocator: bitmap over RAM beyond the kernel image.
// Region starts at the first 4K boundary after __stack_top and covers
// FRAME_COUNT frames (32MiB) — well inside QEMU virt's 512MiB at
// 0x40000000. First-fit allocation; frames are identity-mapped, so a
// frame's physical address is also its kernel virtual address.

const FRAME_COUNT: usize = 8192; // 8192 * 4K = 32MiB
static mut FRAME_BITMAP: [u64; FRAME_COUNT / 64] = [0; FRAME_COUNT / 64];
static mut FRAME_BASE: usize = 0;

extern "C" {
    static __stack_top: u8;
}

fn frame_alloc_init() -> usize {
    let top = unsafe { &__stack_top as *const u8 as usize };
    let base = (top + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
    unsafe { FRAME_BASE = base };
    base
}

fn frame_alloc() -> Option<usize> {
    unsafe {
        let bitmap = &raw mut FRAME_BITMAP;
        for (i, word) in (*bitmap).iter_mut().enumerate() {
            if *word != u64::MAX {
                let bit = word.trailing_ones() as usize;
                *word |= 1 << bit;
                return Some(FRAME_BASE + (i * 64 + bit) * PAGE_SIZE);
            }
        }
        None
    }
}

fn frame_free(pa: usize) {
    unsafe {
        debug_assert!(pa >= FRAME_BASE && (pa - FRAME_BASE) % PAGE_SIZE == 0);
        let idx = (pa - FRAME_BASE) / PAGE_SIZE;
        debug_assert!(idx < FRAME_COUNT);
        let bitmap = &raw mut FRAME_BITMAP;
        (*bitmap)[idx / 64] &= !(1 << (idx % 64));
    }
}

fn frames_used() -> usize {
    unsafe {
        let bitmap = &raw const FRAME_BITMAP;
        (*bitmap).iter().map(|w| w.count_ones() as usize).sum()
    }
}

/// Boot self-test: alloc 4 frames, pattern write/read, free one,
/// realloc (first-fit must return the freed frame), map one frame at
/// TEST_VA and read/write it through the high virtual address.
/// Returns true only if every check passes.
fn allocator_self_test(uart: &mut Uart) -> bool {
    let mut ok = true;
    let mut frames = [0usize; 4];
    for (i, f) in frames.iter_mut().enumerate() {
        match frame_alloc() {
            Some(pa) => *f = pa,
            None => {
                let _ = writeln!(uart, "  frame alloc {} FAILED (out of frames)", i);
                return false;
            }
        }
    }
    // Distinct pattern per frame, first and last word.
    for (i, &pa) in frames.iter().enumerate() {
        let magic = 0xA5A5_0000_0000_0000u64 | (i as u64 + 1);
        unsafe {
            write_volatile(pa as *mut u64, magic);
            write_volatile((pa + PAGE_SIZE - 8) as *mut u64, magic ^ 0xFFFF_FFFF);
        }
    }
    for (i, &pa) in frames.iter().enumerate() {
        let magic = 0xA5A5_0000_0000_0000u64 | (i as u64 + 1);
        let (a, b) = unsafe {
            (
                read_volatile(pa as *const u64),
                read_volatile((pa + PAGE_SIZE - 8) as *const u64),
            )
        };
        if a != magic || b != magic ^ 0xFFFF_FFFF {
            let _ = writeln!(uart, "  frame {} pattern mismatch: {:#x} {:#x}", i, a, b);
            ok = false;
        }
    }
    // Free frame 1; first-fit realloc must hand the same frame back.
    frame_free(frames[1]);
    match frame_alloc() {
        Some(pa) if pa == frames[1] => {}
        other => {
            let _ = writeln!(uart, "  realloc mismatch: got {:?}, want {:#x}", other, frames[1]);
            ok = false;
        }
    }

    // High-VA mapping proof: map frame 0 at TEST_VA, write via VA,
    // read back via identity PA (and vice versa).
    map_test_page(frames[0]);
    let magic = 0x5041_5253_414F_5301u64; // "PARSAOS\x01"
    unsafe {
        write_volatile(TEST_VA as *mut u64, magic);
        let via_pa = read_volatile(frames[0] as *const u64);
        let via_va = read_volatile(TEST_VA as *const u64);
        if via_pa != magic || via_va != magic {
            let _ = writeln!(uart, "  high-VA test mismatch: pa={:#x} va={:#x}", via_pa, via_va);
            ok = false;
        } else {
            let _ = writeln!(
                uart,
                "  high-VA page {:#x} -> frame {:#x}: write/read OK",
                TEST_VA, frames[0]
            );
        }
    }

    for &pa in &frames {
        frame_free(pa);
    }
    if frames_used() != 0 {
        let _ = writeln!(uart, "  frames still used after free-all: {}", frames_used());
        ok = false;
    }
    ok
}

// ---------------------------------------------------------------------
// Framebuffer via ramfb + fw_cfg — milestone 4.
//
// QEMU virt exposes fw_cfg as MMIO at 0x09020000 (inside our Device
// identity block). We use the DMA interface: build a FWCfgDmaAccess
// descriptor (all fields big-endian), point the DMA address register
// at it, and QEMU performs the transfer synchronously, clearing the
// control field when done. Files are found through the file directory
// (selector 0x0019); the display is programmed by writing a 28-byte
// big-endian RAMFB config to the "etc/ramfb" file.
//
// The framebuffer itself is allocated as contiguous frames from the
// frame allocator, drawn into before ramfb is programmed (so the first
// visible frame is already complete), and cache-cleaned so the device
// sees our pixels.

const FW_CFG: usize = 0x0902_0000;
const FW_CFG_DMA_ADDR: usize = FW_CFG + 0x10;
const FW_CFG_FILE_DIR: u16 = 0x0019;

const FW_CFG_DMA_ERROR: u32 = 0x01;
const FW_CFG_DMA_READ: u32 = 0x02;
const FW_CFG_DMA_SELECT: u32 = 0x08;
const FW_CFG_DMA_WRITE: u32 = 0x10;

#[repr(C, align(8))]
struct FwCfgDmaAccess {
    control: u32, // big-endian: selector << 16 | flags
    length: u32,  // big-endian
    address: u64, // big-endian
}

static mut FW_DMA: FwCfgDmaAccess = FwCfgDmaAccess { control: 0, length: 0, address: 0 };
static mut FW_DIR_BUF: [u8; 8192] = [0; 8192];
static mut RAMFB_CFG: [u8; 28] = [0; 28];

/// Clean+invalidate cache lines covering [addr, addr+len) so DMA by the
/// device and our reads/writes agree. 64-byte lines (Cortex-A72 L1).
fn cache_clean_invalidate(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { asm!("dc civac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { asm!("dsb sy") };
}

fn cache_clean(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { asm!("dc cvac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { asm!("dsb sy") };
}

/// One fw_cfg DMA transfer. Returns false on device error.
fn fw_cfg_dma(selector: u16, flags: u32, buf: usize, len: usize) -> bool {
    unsafe {
        let dma = &raw mut FW_DMA;
        cache_clean_invalidate(buf, len);
        (*dma).control = (((selector as u32) << 16) | flags).to_be();
        (*dma).length = (len as u32).to_be();
        (*dma).address = (buf as u64).to_be();
        cache_clean_invalidate(dma as usize, core::mem::size_of::<FwCfgDmaAccess>());
        // DMA address register is big-endian 64-bit.
        write_volatile(FW_CFG_DMA_ADDR as *mut u64, (dma as u64).to_be());
        // QEMU completes synchronously and clears control; poll anyway.
        let mut spins = 0u32;
        loop {
            cache_clean_invalidate(dma as usize, 4);
            let control = u32::from_be(read_volatile(&raw const (*dma).control));
            if control == 0 {
                return true;
            }
            if control & FW_CFG_DMA_ERROR != 0 {
                return false;
            }
            spins += 1;
            if spins > 1_000_000 {
                return false;
            }
        }
    }
}

/// Find a fw_cfg file by name, returning its selector key.
fn fw_cfg_find_file(name: &str) -> Option<u16> {
    unsafe {
        let buf = (&raw mut FW_DIR_BUF) as usize;
        if !fw_cfg_dma(FW_CFG_FILE_DIR, FW_CFG_DMA_SELECT | FW_CFG_DMA_READ, buf, 8192) {
            return None;
        }
        cache_clean_invalidate(buf, 8192);
        let dir = &*(&raw const FW_DIR_BUF);
        let count = u32::from_be_bytes([dir[0], dir[1], dir[2], dir[3]]) as usize;
        for i in 0..count {
            let off = 4 + i * 64;
            if off + 64 > dir.len() {
                break;
            }
            let select = u16::from_be_bytes([dir[off + 4], dir[off + 5]]);
            let name_bytes = &dir[off + 8..off + 64];
            let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(56);
            if &name_bytes[..end] == name.as_bytes() {
                return Some(select);
            }
        }
        None
    }
}

const FB_WIDTH: usize = 1280;
const FB_HEIGHT: usize = 720;
const FB_STRIDE: usize = FB_WIDTH * 4;
static FB_ADDR: AtomicU64 = AtomicU64::new(0);

fn fb_pixel(x: usize, y: usize, rgb: u32) {
    let base = FB_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 || x >= FB_WIDTH || y >= FB_HEIGHT {
        return;
    }
    unsafe { write_volatile((base + y * FB_STRIDE + x * 4) as *mut u32, rgb) };
}

fn fb_rect(x: usize, y: usize, w: usize, h: usize, rgb: u32) {
    for yy in y..y + h {
        for xx in x..x + w {
            fb_pixel(xx, yy, rgb);
        }
    }
}

// 8x8 bitmap font, hand-drawn for the characters we render (fallback:
// hollow box). Each glyph is 8 rows of 8 pixels, '#' = set.
fn glyph(c: char) -> [&'static str; 8] {
    match c {
        ' ' => ["........"; 8],
        ':' => ["........", "...##...", "...##...", "........", "........", "...##...", "...##...", "........"],
        '-' => ["........", "........", "........", ".######.", "........", "........", "........", "........"],
        '.' => ["........", "........", "........", "........", "........", "........", "...##...", "...##..."],
        '0' => [".######.", "#......#", "#.....##", "#....#.#", "#...#..#", "##.....#", "#......#", ".######."],
        '1' => ["...#....", "..##....", ".#.#....", "...#....", "...#....", "...#....", "...#....", ".#####.."],
        '2' => [".######.", "#......#", ".......#", "......#.", ".....#..", "....#...", "...#....", "########"],
        '3' => [".######.", "#......#", ".......#", "...####.", ".......#", ".......#", "#......#", ".######."],
        '4' => ["....#...", "...##...", "..#.#...", ".#..#...", "########", "....#...", "....#...", "....#..."],
        '5' => ["########", "#.......", "#.......", "#######.", ".......#", ".......#", "#......#", ".######."],
        '6' => [".######.", "#......#", "#.......", "#######.", "#......#", "#......#", "#......#", ".######."],
        '7' => ["########", ".......#", "......#.", ".....#..", "....#...", "....#...", "....#...", "....#..."],
        '8' => [".######.", "#......#", "#......#", ".######.", "#......#", "#......#", "#......#", ".######."],
        '9' => [".######.", "#......#", "#......#", "#......#", ".#######", ".......#", "#......#", ".######."],
        'A' => ["...#....", "..#.#...", ".#...#..", "#.....#.", "########", "#......#", "#......#", "#......#"],
        'M' => ["#......#", "##....##", "#.#..#.#", "#..##..#", "#......#", "#......#", "#......#", "#......#"],
        'O' => [".######.", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#", ".######."],
        'P' => ["#######.", "#......#", "#......#", "#######.", "#.......", "#.......", "#.......", "#......."],
        'Q' => [".######.", "#......#", "#......#", "#......#", "#..#...#", "#...#..#", ".######.", ".....##."],
        'R' => ["#######.", "#......#", "#......#", "#######.", "#...#...", "#....#..", "#.....#.", "#......#"],
        'S' => [".#######", "#.......", "#.......", ".######.", ".......#", ".......#", ".......#", "#######."],
        'U' => ["#......#", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#", ".######."],
        'a' => ["........", "........", ".#####..", "......#.", ".######.", "#.....#.", "#....##.", ".###.#.."],
        'b' => ["#.......", "#.......", "#.####..", "##....#.", "#.....#.", "#.....#.", "##....#.", "#.####.."],
        'c' => ["........", "........", ".######.", "#.......", "#.......", "#.......", "#.......", ".######."],
        'e' => ["........", "........", ".#####..", "#.....#.", "########", "#.......", "#.......", ".######."],
        'f' => ["...####.", "..#.....", "..#.....", ".#####..", "..#.....", "..#.....", "..#.....", "..#....."],
        'g' => ["........", ".######.", "#.....#.", "#.....#.", ".######.", "......#.", "#.....#.", ".#####.."],
        'i' => ["...#....", "........", "..##....", "...#....", "...#....", "...#....", "...#....", ".#####.."],
        'k' => ["#.......", "#.......", "#....#..", "#...#...", "#.##....", "#...#...", "#....#..", "#.....#."],
        'l' => [".##.....", "..#.....", "..#.....", "..#.....", "..#.....", "..#.....", "..#.....", ".#####.."],
        'm' => ["........", "........", "##.##...", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#..."],
        'n' => ["........", "........", "#.####..", "##....#.", "#.....#.", "#.....#.", "#.....#.", "#.....#."],
        'o' => ["........", "........", ".######.", "#......#", "#......#", "#......#", "#......#", ".######."],
        'r' => ["........", "........", "#.####..", "##....#.", "#.......", "#.......", "#.......", "#......."],
        's' => ["........", "........", ".#######", "#.......", ".######.", ".......#", ".......#", "#######."],
        't' => ["..#.....", "..#.....", ".#####..", "..#.....", "..#.....", "..#.....", "..#..#..", "...##..."],
        'u' => ["........", "........", "#.....#.", "#.....#.", "#.....#.", "#.....#.", "#....##.", ".###.#.."],
        'v' => ["........", "........", "#......#", "#......#", "#......#", ".#....#.", "..#..#..", "...##..."],
        'x' => ["........", "........", "#.....#.", ".#...#..", "..#.#...", ".#...#..", "#.....#.", "........"],
        'y' => ["........", "........", "#.....#.", "#.....#.", "#.....#.", ".######.", "......#.", ".#####.."],
        _ => ["########", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#", "########"],
    }
}

fn fb_text(x: usize, y: usize, scale: usize, rgb: u32, s: &str) {
    let mut cx = x;
    for c in s.chars() {
        let g = glyph(c);
        for (row, line) in g.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == '#' {
                    fb_rect(cx + col * scale, y + row * scale, scale, scale, rgb);
                }
            }
        }
        cx += 9 * scale;
    }
}

// Persian «پارسا» in correct joined presentation forms, hand-drawn
// 16x16 glyphs placed right-to-left: پ initial, ا final, ر isolated
// (alef and re do not join forward, so the word breaks after each),
// س initial, ا final. This is a fixed word, not a shaping engine —
// general Arabic-script shaping/bidi is a later milestone.
const PE_INITIAL: [&str; 16] = [
    "                ", "                ", "                ", "                ",
    "                ", "         ##     ", "         ##     ", "         ##     ",
    "         ##     ", "         ##     ", "         ##     ", "  ############  ",
    "                ", "     ##  ##  ## ", "     ##  ##  ## ", "                ",
];
const ALEF_FINAL: [&str; 16] = [
    "                ", "       #        ", "       #        ", "       #        ",
    "       #        ", "       #        ", "       #        ", "       #        ",
    "       #        ", "       #        ", "       #        ", "       #########",
    "      ##        ", "                ", "                ", "                ",
];
const RE_ISOLATED: [&str; 16] = [
    "                ", "                ", "                ", "                ",
    "                ", "                ", "                ", "                ",
    "         ###### ", "        ##      ", "       ##       ", "      ##        ",
    "     ##         ", "    ##          ", "   ###          ", "                ",
];
const SEEN_INITIAL: [&str; 16] = [
    "                ", "                ", "                ", "                ",
    "                ", "  ##   ##   ##  ", "  ##   ##   ##  ", "  ##   ##   ##  ",
    "  ##   ##   ##  ", "  ##   ##   ##  ", "  ##   ##   ##  ", "################",
    "                ", "                ", "                ", "                ",
];
fn fb_persian_parsa(x_right: usize, y: usize, scale: usize, rgb: u32) {
    // Right-to-left: first letter is rightmost.
    let letters: [&[&str; 16]; 5] = [&PE_INITIAL, &ALEF_FINAL, &RE_ISOLATED, &SEEN_INITIAL, &ALEF_FINAL];
    let cell = 16 * scale;
    for (i, g) in letters.iter().enumerate() {
        let gx = x_right - (i + 1) * cell;
        for (row, line) in g.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == '#' {
                    fb_rect(gx + col * scale, y + row * scale, scale, scale, rgb);
                }
            }
        }
    }
}

/// Small tick counter in the status bar, updated from the IRQ handler.
fn fb_draw_tick(n: u64) {
    if FB_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    // Status bar is the bottom 44px; clear the counter area and redraw.
    fb_rect(24, FB_HEIGHT - 36, 260, 28, 0x0B1D33);
    let mut buf = [0u8; 24];
    let mut len = 0;
    for b in b"tick " {
        buf[len] = *b;
        len += 1;
    }
    // decimal n
    let mut digits = [0u8; 20];
    let mut d = 0;
    let mut v = n;
    if v == 0 {
        digits[d] = b'0';
        d += 1;
    }
    while v > 0 {
        digits[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
    }
    while d > 0 {
        d -= 1;
        buf[len] = digits[d];
        len += 1;
    }
    if let Ok(s) = core::str::from_utf8(&buf[..len]) {
        fb_text(28, FB_HEIGHT - 32, 3, 0x7FD4FF, s);
    }
    cache_clean(FB_ADDR.load(Ordering::Relaxed) as usize + (FB_HEIGHT - 44) * FB_STRIDE, 44 * FB_STRIDE);
}

/// Allocate + draw the framebuffer, then program ramfb. Returns false
/// (with UART reason) if fw_cfg/ramfb is unavailable (e.g. QEMU run
/// without -device ramfb); the kernel keeps running on UART alone.
fn framebuffer_init(uart: &mut Uart) -> bool {
    // Contiguous frames: allocate sequentially after the self-test freed
    // everything, first-fit gives a contiguous run; verify it.
    let frames_needed = (FB_STRIDE * FB_HEIGHT + PAGE_SIZE - 1) / PAGE_SIZE;
    let mut base = 0usize;
    for i in 0..frames_needed {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    base = pa;
                } else if pa != base + i * PAGE_SIZE {
                    let _ = writeln!(uart, "  framebuffer: frames not contiguous, giving up");
                    return false;
                }
            }
            None => {
                let _ = writeln!(uart, "  framebuffer: out of frames");
                return false;
            }
        }
    }
    FB_ADDR.store(base as u64, Ordering::Relaxed);

    // Background: vertical gradient, deep navy -> teal.
    for y in 0..FB_HEIGHT {
        let t = y as u32 * 255 / FB_HEIGHT as u32;
        let r = 0x06 + t * 0x0A / 255;
        let g = 0x12 + t * 0x3A / 255;
        let b = 0x2E + t * 0x3A / 255;
        let rgb = (r << 16) | (g << 8) | b;
        for x in 0..FB_WIDTH {
            fb_pixel(x, y, rgb);
        }
    }
    // Panel + accent bar.
    fb_rect(80, 90, FB_WIDTH - 160, 430, 0x0E2A47);
    fb_rect(80, 90, FB_WIDTH - 160, 8, 0x2EC4B6);
    fb_rect(80, 512, FB_WIDTH - 160, 4, 0x2EC4B6);
    // Title, subtitle, Persian word, info lines.
    fb_text(140, 150, 10, 0xFFFFFF, "ParsaOS");
    fb_text(144, 262, 4, 0x7FD4FF, "milestone 4: framebuffer");
    fb_persian_parsa(FB_WIDTH - 140, 330, 4, 0xFFD166);
    fb_text(144, 420, 3, 0xD7E8F5, "ARM64 - QEMU virt - 1280x720");
    fb_text(144, 456, 3, 0xD7E8F5, "boot ok - timer ticking");
    // Status bar.
    fb_rect(0, FB_HEIGHT - 44, FB_WIDTH, 44, 0x0B1D33);
    fb_rect(0, FB_HEIGHT - 44, FB_WIDTH, 3, 0x2EC4B6);
    fb_draw_tick(0);

    cache_clean(base, FB_STRIDE * FB_HEIGHT);

    let select = match fw_cfg_find_file("etc/ramfb") {
        Some(s) => s,
        None => {
            let _ = writeln!(uart, "  framebuffer: etc/ramfb not found (run QEMU with -device ramfb)");
            return false;
        }
    };
    // RAMFB config: addr, fourcc, flags, width, height, stride — all BE.
    // fourcc DRM_FORMAT_XRGB8888 = 'XR24' = 0x34325258.
    unsafe {
        let cfg = &raw mut RAMFB_CFG;
        (&mut (*cfg))[0..8].copy_from_slice(&(base as u64).to_be_bytes());
        (&mut (*cfg))[8..12].copy_from_slice(&0x3432_5258u32.to_be_bytes());
        (&mut (*cfg))[12..16].copy_from_slice(&0u32.to_be_bytes());
        (&mut (*cfg))[16..20].copy_from_slice(&(FB_WIDTH as u32).to_be_bytes());
        (&mut (*cfg))[20..24].copy_from_slice(&(FB_HEIGHT as u32).to_be_bytes());
        (&mut (*cfg))[24..28].copy_from_slice(&(FB_STRIDE as u32).to_be_bytes());
        if !fw_cfg_dma(select, FW_CFG_DMA_SELECT | FW_CFG_DMA_WRITE, cfg as usize, 28) {
            let _ = writeln!(uart, "  framebuffer: ramfb config write failed");
            return false;
        }
    }
    let _ = writeln!(
        uart,
        "  framebuffer: ramfb {}x{} XRGB8888 at {:#x} ({} frames)",
        FB_WIDTH, FB_HEIGHT, base, frames_needed
    );
    true
}

// ---------------------------------------------------------------------
// GICv2 on QEMU virt: distributor 0x08000000, CPU interface 0x08010000.
const GICD: usize = 0x0800_0000;
const GICC: usize = 0x0801_0000;

const GICD_CTLR: usize = GICD;
const GICD_ISENABLER0: usize = GICD + 0x100;
const GICD_IPRIORITYR: usize = GICD + 0x400;

const GICC_CTLR: usize = GICC;
const GICC_PMR: usize = GICC + 0x04;
const GICC_BPR: usize = GICC + 0x08;
const GICC_IAR: usize = GICC + 0x0C;
const GICC_EOIR: usize = GICC + 0x10;

/// Virtual timer PPI. Chosen over the physical timer (INTID 30) because
/// CNTV_* is what a guest kernel normally owns; the physical timer is
/// typically reserved for EL2/firmware. QEMU virt wires both, but CNTV
/// is the portable choice for EL1 code that may later run virtualized.
const TIMER_INTID: u32 = 27;
const SPURIOUS_INTID: u32 = 1023;

unsafe fn mmio_write(addr: usize, val: u32) {
    write_volatile(addr as *mut u32, val);
}

unsafe fn mmio_read(addr: usize) -> u32 {
    read_volatile(addr as *const u32)
}

fn gic_init() {
    unsafe {
        // Distributor off while configuring.
        mmio_write(GICD_CTLR, 0);
        // Priority for the timer PPI (byte-addressed register).
        write_volatile((GICD_IPRIORITYR + TIMER_INTID as usize) as *mut u8, 0x80);
        // Enable PPI 27 (ISENABLER0 covers INTIDs 0..31).
        mmio_write(GICD_ISENABLER0, 1 << TIMER_INTID);
        // Distributor on (Group 0; GICC FIQEn=0 below routes it as IRQ).
        mmio_write(GICD_CTLR, 1);

        // CPU interface: accept all priorities, no preemption grouping,
        // enable Group 0 signalling as IRQ.
        mmio_write(GICC_PMR, 0xff);
        mmio_write(GICC_BPR, 0);
        mmio_write(GICC_CTLR, 1);
    }
}

// ---------------------------------------------------------------------
// ARM generic (virtual) timer, 1-second periodic tick.
static TICK_COUNT: AtomicU64 = AtomicU64::new(0);
static TIMER_FREQ: AtomicU64 = AtomicU64::new(0);

fn timer_init() -> u64 {
    let freq: u64;
    unsafe {
        asm!("mrs {}, CNTFRQ_EL0", out(reg) freq);
        // Arm first tick 1s out, then enable (bit0), unmask (bit1=0).
        asm!("msr CNTV_TVAL_EL0, {}", in(reg) freq);
        asm!("msr CNTV_CTL_EL0, {}", in(reg) 1u64);
    }
    TIMER_FREQ.store(freq, Ordering::Relaxed);
    freq
}

fn timer_rearm() {
    let freq = TIMER_FREQ.load(Ordering::Relaxed);
    unsafe {
        asm!("msr CNTV_TVAL_EL0, {}", in(reg) freq);
    }
}

// ---------------------------------------------------------------------
// Rust exception handlers (called from the asm stubs above).

#[no_mangle]
pub extern "C" fn sync_handler() -> ! {
    let (esr, far, elr): (u64, u64, u64);
    unsafe {
        asm!("mrs {}, ESR_EL1", out(reg) esr);
        asm!("mrs {}, FAR_EL1", out(reg) far);
        asm!("mrs {}, ELR_EL1", out(reg) elr);
    }
    let mut uart = Uart;
    let _ = writeln!(uart, "synchronous exception:");
    let _ = writeln!(uart, "  ESR_EL1 = {:#018x} (EC = {:#x})", esr, esr >> 26);
    let _ = writeln!(uart, "  FAR_EL1 = {:#018x}", far);
    let _ = writeln!(uart, "  ELR_EL1 = {:#018x}", elr);
    let _ = writeln!(uart, "  halting");
    loop {
        unsafe { asm!("wfe") };
    }
}

#[no_mangle]
pub extern "C" fn unexpected_handler() -> ! {
    let mut uart = Uart;
    let _ = writeln!(uart, "unexpected exception (FIQ/SError), halting");
    loop {
        unsafe { asm!("wfe") };
    }
}

#[no_mangle]
pub extern "C" fn irq_handler() {
    let iar = unsafe { mmio_read(GICC_IAR) };
    let intid = iar & 0x3ff;
    if intid == SPURIOUS_INTID {
        return; // spurious: no EOI
    }
    if intid == TIMER_INTID {
        // Rearm first so the period stays 1s regardless of print time.
        timer_rearm();
        let n = TICK_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
        fb_draw_tick(n);
        let mut uart = Uart;
        let _ = writeln!(uart, "tick {}", n);
    } else {
        let mut uart = Uart;
        let _ = writeln!(uart, "unexpected IRQ {}", intid);
    }
    unsafe { mmio_write(GICC_EOIR, iar) };
}

// ---------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    let mut uart = Uart;
    let _ = writeln!(uart, "ParsaOS aarch64: hello from ARM64");
    let _ = writeln!(uart, "  milestone 4: framebuffer via ramfb (QEMU virt)");
    let _ = writeln!(uart, "  CurrentEL = EL{}", current_el());
    let _ = writeln!(uart, "  MPIDR_EL1 = {:#018x}", mpidr());
    let _ = writeln!(uart, "  MIDR_EL1  = {:#018x}", midr());

    // Install exception vectors before anything can fault/tick.
    unsafe {
        let vbar = &exception_vectors as *const u8 as u64;
        asm!("msr VBAR_EL1, {}", in(reg) vbar);
        asm!("isb");
    }
    let _ = writeln!(uart, "  VBAR_EL1 installed");

    // MMU on before touching GIC/timer, so device accesses below also
    // prove the Device-nGnRE identity block works.
    mmu_init();
    let _ = writeln!(uart, "  MMU enabled (identity map, caches on)");

    let base = frame_alloc_init();
    let _ = writeln!(
        uart,
        "  frame allocator: {} frames ({} MiB) from {:#x}",
        FRAME_COUNT,
        FRAME_COUNT * PAGE_SIZE / (1024 * 1024),
        base
    );
    if allocator_self_test(&mut uart) {
        let _ = writeln!(uart, "  frame allocator self-test: PASS");
    } else {
        let _ = writeln!(uart, "  frame allocator self-test: FAIL");
    }

    framebuffer_init(&mut uart);

    gic_init();
    let freq = timer_init();
    let _ = writeln!(
        uart,
        "  GICv2 up, virtual timer PPI {} armed, CNTFRQ = {} Hz (1s tick)",
        TIMER_INTID, freq
    );

    // Optional self-test: `cargo build --features sync-test` triggers a
    // synchronous exception (BRK) to verify the sync handler prints
    // ESR/FAR/ELR and halts. Not in the normal build.
    #[cfg(feature = "sync-test")]
    unsafe {
        asm!("brk #0x42");
    }

    // Unmask IRQs only now that vectors + GIC + timer are ready.
    unsafe { asm!("msr DAIFClr, #2") };
    let _ = writeln!(uart, "  IRQs unmasked, waiting for ticks (wfi)");

    loop {
        unsafe { asm!("wfi") };
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    let mut uart = Uart;
    let _ = writeln!(uart, "PANIC: {}", info);
    loop {
        unsafe { asm!("wfe") };
    }
}
