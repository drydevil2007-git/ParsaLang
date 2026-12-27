//! ParsaOS aarch64 kernel bring-up — milestone 6: keyboard input.
//! Milestones 1-4: boot, exception vectors, GICv2, generic timer,
//! EL1 MMU (identity map + high-VA page), frame allocator, ramfb
//! framebuffer with a bitmap font (Latin + Persian «پارسا»).
//! Milestone 5 added a global heap allocator (`alloc`: Box/Vec/String)
//! and runs the vendored RTL shaping logic in-kernel. Milestone 6
//! adds a virtio-mmio keyboard: evdev events decoded through Latin
//! and Persian ISIRI 9147 layouts, Alt+Shift toggles, echo to UART
//! and the framebuffer.
#![no_std]
#![no_main]

extern crate alloc;

/// Persian/Arabic RTL shaping + bidi, vendored from justOS (GPL, see
/// NOTICE.md). Pure logic over `alloc::vec::Vec`; now that the kernel
/// has a heap it runs in-kernel, not only in host tests.
#[path = "../../../text/rtl.rs"]
mod rtl;

/// Persian ISIRI 9147 keymap data, vendored from justOS (GPL).
#[path = "../../../input/keymap_fa.rs"]
mod keymap_fa;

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
        'h' => ["#.......", "#.......", "#.####..", "##....#.", "#.....#.", "#.....#.", "#.....#.", "#.....#."],
        'd' => ["......#.", "......#.", ".#####.#", "#....##.", "#.....#.", "#.....#.", "#....##.", ".###.#.."],
        'j' => ["......#.", "........", ".....##.", "......#.", "......#.", "......#.", "#.....#.", ".#####.."],
        'p' => ["........", "........", "#.####..", "##....#.", "#.....#.", "#######.", "#.......", "#......."],
        'q' => ["........", "........", ".#####..", "#....##.", "#.....#.", ".######.", "......#.", "......#."],
        'w' => ["........", "........", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#...", ".#.#...."],
        'z' => ["........", "........", "########", ".....#..", "....#...", "...#....", "..#.....", "########"],
        'E' => ["########", "#.......", "#.......", "######..", "#.......", "#.......", "#.......", "########"],
        'F' => ["########", "#.......", "#.......", "######..", "#.......", "#.......", "#.......", "#......."],
        'H' => ["#......#", "#......#", "#......#", "########", "#......#", "#......#", "#......#", "#......#"],
        'I' => [".#####..", "...#....", "...#....", "...#....", "...#....", "...#....", "...#....", ".#####.."],
        'K' => ["#......#", "#.....#.", "#....#..", "#.##....", "#...#...", "#....#..", "#.....#.", "#......#"],
        'L' => ["#.......", "#.......", "#.......", "#.......", "#.......", "#.......", "#.......", "########"],
        'N' => ["#......#", "##.....#", "#.#....#", "#..#...#", "#...#..#", "#....#.#", "#.....##", "#......#"],
        'T' => ["########", "...#....", "...#....", "...#....", "...#....", "...#....", "...#....", "...#...."],
        'V' => ["#......#", "#......#", "#......#", "#......#", "#......#", ".#....#.", "..#..#..", "...##..."],
        'W' => ["#......#", "#......#", "#......#", "#......#", "#..##..#", "#.#..#.#", "##....##", "#......#"],
        'Y' => ["#......#", "#......#", ".#....#.", "..#..#..", "...##...", "...#....", "...#....", "...#...."],
        '+' => ["........", "...#....", "...#....", ".#####..", "...#....", "...#....", "........", "........"],
        '<' => ["....#...", "...#....", "..#.....", ".#......", "..#.....", "...#....", "....#...", "........"],
        '>' => ["...#....", "....#...", ".....#..", "......#.", ".....#..", "....#...", "...#....", "........"],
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
// Kernel heap — milestone 5.
//
// A first-fit free-list allocator over a contiguous run of frames
// (4 MiB), registered as #[global_allocator] so `alloc` works:
// Box, Vec, String, BTreeMap, and the vendored RTL shaping module.
//
// Block layout: every block (free or used) starts with its total size.
// Free blocks also store the next free block address (address-ordered
// list, so freeing coalesces with neighbours). An allocation places a
// 16-byte header (block_start, block_size) immediately before the
// payload, which may be aligned up inside the block; dealloc recovers
// the block from that header, so any Layout alignment works.
//
// Locking: a spinlock with IRQs masked while held (single core; this
// makes alloc-from-IRQ safe against interrupting a held lock).

use core::alloc::{GlobalAlloc, Layout};
use core::sync::atomic::AtomicBool;

const HEAP_FRAMES: usize = 1024; // 1024 * 4K = 4 MiB
const HEAP_MIN_BLOCK: usize = 32;

struct Heap {
    lock: AtomicBool,
    free_head: AtomicU64, // address of first free block, 0 = none
    base: AtomicU64,
    size: AtomicU64,
}

#[global_allocator]
static HEAP: Heap = Heap {
    lock: AtomicBool::new(false),
    free_head: AtomicU64::new(0),
    base: AtomicU64::new(0),
    size: AtomicU64::new(0),
};

struct HeapGuard {
    daif: u64,
}

impl Heap {
    fn lock(&self) -> HeapGuard {
        let daif: u64;
        unsafe {
            asm!("mrs {}, DAIF", out(reg) daif);
            asm!("msr DAIFSet, #2"); // mask IRQs while holding the lock
        }
        while self
            .lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            core::hint::spin_loop();
        }
        HeapGuard { daif }
    }
}

impl Drop for HeapGuard {
    fn drop(&mut self) {
        HEAP.lock.store(false, Ordering::Release);
        unsafe { asm!("msr DAIF, {}", in(reg) self.daif) };
    }
}

fn align_up(v: usize, a: usize) -> usize {
    (v + a - 1) & !(a - 1)
}

/// Reserve contiguous frames and seed the free list with one big block.
/// Must run after frame_alloc_init (and after the framebuffer, so its
/// contiguous run is not fragmented). Returns (base, size) or None.
fn heap_init() -> Option<(usize, usize)> {
    let mut base = 0usize;
    for i in 0..HEAP_FRAMES {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    base = pa;
                } else if pa != base + i * PAGE_SIZE {
                    return None; // not contiguous (should not happen yet)
                }
            }
            None => return None,
        }
    }
    let size = HEAP_FRAMES * PAGE_SIZE;
    unsafe {
        write_volatile(base as *mut u64, size as u64); // block size
        write_volatile((base + 8) as *mut u64, 0); // next = null
    }
    HEAP.base.store(base as u64, Ordering::Relaxed);
    HEAP.size.store(size as u64, Ordering::Relaxed);
    HEAP.free_head.store(base as u64, Ordering::Relaxed);
    Some((base, size))
}

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let _guard = self.lock();
        let align = layout.align().max(16);
        let mut prev: usize = 0;
        let mut cur = self.free_head.load(Ordering::Relaxed) as usize;
        while cur != 0 {
            let block_size = read_volatile(cur as *const u64) as usize;
            let next = read_volatile((cur + 8) as *const u64) as usize;
            // Payload starts after a 16-byte header, aligned up.
            let payload = align_up(cur + 16, align);
            let need_end = payload + align_up(layout.size().max(1), 16);
            if need_end <= cur + block_size {
                // Carve [cur, used_end) out of this free block.
                let mut used_end = need_end;
                if cur + block_size - used_end >= HEAP_MIN_BLOCK {
                    // Split: remainder stays a free block.
                    let rem = used_end;
                    let rem_size = cur + block_size - rem;
                    write_volatile(rem as *mut u64, rem_size as u64);
                    write_volatile((rem + 8) as *mut u64, next as u64);
                    if prev == 0 {
                        self.free_head.store(rem as u64, Ordering::Relaxed);
                    } else {
                        write_volatile((prev + 8) as *mut u64, rem as u64);
                    }
                } else {
                    // Take the whole block.
                    used_end = cur + block_size;
                    if prev == 0 {
                        self.free_head.store(next as u64, Ordering::Relaxed);
                    } else {
                        write_volatile((prev + 8) as *mut u64, next as u64);
                    }
                }
                // Header immediately before payload: block start + size.
                write_volatile((payload - 16) as *mut u64, cur as u64);
                write_volatile((payload - 8) as *mut u64, (used_end - cur) as u64);
                return payload as *mut u8;
            }
            prev = cur;
            cur = next;
        }
        core::ptr::null_mut() // OOM: alloc error handler / caller decides
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let _guard = self.lock();
        let payload = ptr as usize;
        let block = read_volatile((payload - 16) as *const u64) as usize;
        let block_size = read_volatile((payload - 8) as *const u64) as usize;
        // Insert address-ordered, coalescing with neighbours.
        let mut prev: usize = 0;
        let mut cur = self.free_head.load(Ordering::Relaxed) as usize;
        while cur != 0 && cur < block {
            prev = cur;
            cur = read_volatile((cur + 8) as *const u64) as usize;
        }
        let mut start = block;
        let mut size = block_size;
        // Merge with following block if adjacent.
        if cur != 0 && block + block_size == cur {
            size += read_volatile(cur as *const u64) as usize;
            cur = read_volatile((cur + 8) as *const u64) as usize;
        }
        // Merge with preceding block if adjacent.
        if prev != 0 {
            let prev_size = read_volatile(prev as *const u64) as usize;
            if prev + prev_size == block {
                start = prev;
                size += prev_size;
                write_volatile(start as *mut u64, size as u64);
                write_volatile((start + 8) as *mut u64, cur as u64);
                return;
            }
        }
        write_volatile(start as *mut u64, size as u64);
        write_volatile((start + 8) as *mut u64, cur as u64);
        if prev == 0 {
            self.free_head.store(start as u64, Ordering::Relaxed);
        } else {
            write_volatile((prev + 8) as *mut u64, start as u64);
        }
    }
}

/// Largest free block / total free bytes, for the self-test report.
fn heap_free_stats() -> (usize, usize) {
    let _guard = HEAP.lock();
    let mut total = 0usize;
    let mut largest = 0usize;
    let mut cur = HEAP.free_head.load(Ordering::Relaxed) as usize;
    while cur != 0 {
        let size = unsafe { read_volatile(cur as *const u64) as usize };
        total += size;
        largest = largest.max(size);
        cur = unsafe { read_volatile((cur + 8) as *const u64) as usize };
    }
    (total, largest)
}

/// Heap self-test: Box, Vec growth (realloc path), String formatting,
/// BTreeMap, alignment, free/coalesce recovery, and the vendored RTL
/// shaping module running in-kernel on «سلام دنیا».
fn heap_self_test(uart: &mut Uart) -> bool {
    use alloc::boxed::Box;
    use alloc::collections::BTreeMap;
    use alloc::format;
    use alloc::string::String;
    use alloc::vec::Vec;

    let mut ok = true;

    let b = Box::new(0x5041_5253_414F_5305u64);
    if *b != 0x5041_5253_414F_5305 {
        ok = false;
    }

    let mut v: Vec<u64> = Vec::new();
    for i in 0..10_000u64 {
        v.push(i * i);
    }
    let sum: u64 = v.iter().sum();
    let expect: u64 = (0..10_000u64).map(|i| i * i).sum();
    if sum != expect || v.len() != 10_000 {
        let _ = writeln!(uart, "  heap Vec test mismatch");
        ok = false;
    }

    let mut s = String::from("Parsa");
    s.push_str("OS");
    let formatted = format!("{} heap {} MiB", s, HEAP.size.load(Ordering::Relaxed) / (1024 * 1024));
    if formatted != "ParsaOS heap 4 MiB" {
        let _ = writeln!(uart, "  heap String test mismatch: {}", formatted);
        ok = false;
    }

    let mut map: BTreeMap<u32, String> = BTreeMap::new();
    for i in 0..100u32 {
        map.insert(i, format!("v{}", i));
    }
    if map.get(&42).map(|x| x.as_str()) != Some("v42") || map.len() != 100 {
        let _ = writeln!(uart, "  heap BTreeMap test mismatch");
        ok = false;
    }

    // Alignment: a 256-byte-aligned allocation must honour it.
    #[repr(align(256))]
    struct Aligned([u8; 64]);
    let a = Box::new(Aligned([7; 64]));
    if (&*a as *const Aligned as usize) % 256 != 0 || a.0[63] != 7 {
        let _ = writeln!(uart, "  heap alignment test mismatch");
        ok = false;
    }
    drop(a);
    drop(map);
    drop(v);
    drop(b);

    // After freeing everything, coalescing should restore ~the whole
    // heap as one free block.
    let (total_free, largest) = heap_free_stats();
    let heap_size = HEAP.size.load(Ordering::Relaxed) as usize;
    let _ = writeln!(
        uart,
        "  heap: {} MiB, free after tests {} bytes (largest block {})",
        heap_size / (1024 * 1024),
        total_free,
        largest
    );
    if largest < heap_size - 64 * 1024 {
        let _ = writeln!(uart, "  heap coalescing looks broken");
        ok = false;
    }

    // Vendored RTL shaping in-kernel (needs alloc::vec::Vec).
    let seen = rtl::line("سلام دنیا");
    let mut cps = String::new();
    for (i, s) in seen.iter().enumerate() {
        if i > 0 {
            cps.push(' ');
        }
        cps.push_str(&format!("U+{:04X}", s.ch as u32));
    }
    let _ = writeln!(uart, "  rtl in-kernel «سلام دنیا» visual order: {}", cps);
    // Visual order must be a permutation ending (leftmost) with the
    // final form of alef of دنیا... simply: non-empty, all RTL, and the
    // lam-alef ligature of سلام present (U+FEFB..U+FEFC range).
    if seen.is_empty()
        || !seen.iter().all(|s| s.rtl || s.ch == ' ')
        || !seen.iter().any(|s| ('\u{FEFB}'..='\u{FEFC}').contains(&s.ch))
    {
        let _ = writeln!(uart, "  rtl in-kernel test mismatch");
        ok = false;
    }

    ok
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
// Keyboard input via virtio-mmio — milestone 6.
//
// QEMU virt exposes 32 virtio-mmio transports at 0x0a000000, 0x200
// apart; INTID = 48 + transport index (SPI 16 + index). We scan for
// device ID 18 (input), initialise the modern (version 2) interface,
// set up the event virtqueue (queue 0) with 64 event buffers, and
// process evdev events from the IRQ handler, with a poll on every
// main-loop wakeup as a safety net (documented hybrid: IRQ is the
// fast path, polling guarantees no event is ever stuck).
//
// Decoding: evdev code -> USB HID usage -> character via Latin layout
// or the vendored Persian ISIRI 9147 tables (kernel/input/keymap_fa.rs).
// Alt+Shift toggles Fa/En, like justOS. Typed text echoes to UART and
// to a text line on the framebuffer (Latin glyphs; Persian input is
// shown as layout indicator + codepoint until a presentation-form
// font renderer lands).

const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_COUNT: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_DEV_INPUT: u32 = 18;

// virtio-mmio register offsets (modern, version 2)
const VMMIO_MAGIC: usize = 0x00;
const VMMIO_VERSION: usize = 0x04;
const VMMIO_DEVICE_ID: usize = 0x08;
const VMMIO_DEVICE_FEATURES: usize = 0x10;
const VMMIO_DEVICE_FEATURES_SEL: usize = 0x14;
const VMMIO_DRIVER_FEATURES: usize = 0x20;
const VMMIO_DRIVER_FEATURES_SEL: usize = 0x24;
const VMMIO_QUEUE_SEL: usize = 0x30;
const VMMIO_QUEUE_NUM_MAX: usize = 0x34;
const VMMIO_QUEUE_NUM: usize = 0x38;
const VMMIO_QUEUE_READY: usize = 0x44;
const VMMIO_QUEUE_NOTIFY: usize = 0x50;
const VMMIO_INTERRUPT_STATUS: usize = 0x60;
const VMMIO_INTERRUPT_ACK: usize = 0x64;
const VMMIO_STATUS: usize = 0x70;
const VMMIO_QUEUE_DESC_LOW: usize = 0x80;
const VMMIO_QUEUE_DESC_HIGH: usize = 0x84;
const VMMIO_QUEUE_DRIVER_LOW: usize = 0x90;
const VMMIO_QUEUE_DRIVER_HIGH: usize = 0x94;
const VMMIO_QUEUE_DEVICE_LOW: usize = 0xa0;
const VMMIO_QUEUE_DEVICE_HIGH: usize = 0xa4;

const VIRTIO_STATUS_ACKNOWLEDGE: u32 = 1;
const VIRTIO_STATUS_DRIVER: u32 = 2;
const VIRTIO_STATUS_DRIVER_OK: u32 = 4;
const VIRTIO_STATUS_FEATURES_OK: u32 = 8;

const VQ_SIZE: usize = 64;
const EV_BUF_SIZE: usize = 8; // virtio_input_event {u16 type, u16 code, u32 value}

static KBD_BASE: AtomicU64 = AtomicU64::new(0);
static KBD_INTID: AtomicU64 = AtomicU64::new(0);
static VQ_DESC: AtomicU64 = AtomicU64::new(0);
static VQ_AVAIL: AtomicU64 = AtomicU64::new(0);
static VQ_USED: AtomicU64 = AtomicU64::new(0);
static VQ_BUFFERS: AtomicU64 = AtomicU64::new(0);
static VQ_LAST_USED: AtomicU64 = AtomicU64::new(0);
static VQ_AVAIL_IDX: AtomicU64 = AtomicU64::new(0);

fn vmmio_read(base: usize, off: usize) -> u32 {
    unsafe { mmio_read(base + off) }
}
fn vmmio_write(base: usize, off: usize, val: u32) {
    unsafe { mmio_write(base + off, val) }
}

/// Offer all event buffers to the device (avail ring) and notify.
fn kbd_offer_buffers() {
    let base = KBD_BASE.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    let desc = VQ_DESC.load(Ordering::Relaxed) as usize;
    let avail = VQ_AVAIL.load(Ordering::Relaxed) as usize;
    let buffers = VQ_BUFFERS.load(Ordering::Relaxed) as usize;
    for i in 0..VQ_SIZE {
        let d = desc + i * 16;
        unsafe {
            write_volatile(d as *mut u64, (buffers + i * EV_BUF_SIZE) as u64);
            write_volatile((d + 8) as *mut u32, EV_BUF_SIZE as u32);
            write_volatile((d + 12) as *mut u16, 2); // VIRTQ_DESC_F_WRITE
            write_volatile((d + 14) as *mut u16, 0);
            // avail ring: flags(2) idx(2) ring[VQ_SIZE]
            write_volatile((avail + 4 + i * 2) as *mut u16, i as u16);
        }
    }
    let idx = VQ_AVAIL_IDX.load(Ordering::Relaxed) + VQ_SIZE as u64;
    VQ_AVAIL_IDX.store(idx, Ordering::Relaxed);
    unsafe { write_volatile((avail + 2) as *mut u16, idx as u16) };
    cache_clean(desc, VQ_SIZE * 16);
    cache_clean(avail, 4 + VQ_SIZE * 2);
    unsafe { asm!("dsb sy") };
    vmmio_write(base, VMMIO_QUEUE_NOTIFY, 0);
}

/// Re-offer one consumed buffer to the device.
fn kbd_requeue(id: usize) {
    let base = KBD_BASE.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    let avail = VQ_AVAIL.load(Ordering::Relaxed) as usize;
    let idx = VQ_AVAIL_IDX.load(Ordering::Relaxed);
    unsafe {
        write_volatile((avail + 4 + (idx as usize % VQ_SIZE) * 2) as *mut u16, id as u16);
    }
    VQ_AVAIL_IDX.store(idx + 1, Ordering::Relaxed);
    unsafe { write_volatile((avail + 2) as *mut u16, (idx + 1) as u16) };
    cache_clean(avail, 4 + VQ_SIZE * 2);
    unsafe { asm!("dsb sy") };
    vmmio_write(base, VMMIO_QUEUE_NOTIFY, 0);
}

/// Scan transports, initialise the first input device. Returns INTID.
fn keyboard_init(uart: &mut Uart) -> Option<u32> {
    for i in 0..VIRTIO_MMIO_COUNT {
        let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
        if vmmio_read(base, VMMIO_MAGIC) != VIRTIO_MAGIC {
            continue;
        }
        let version = vmmio_read(base, VMMIO_VERSION);
        let device_id = vmmio_read(base, VMMIO_DEVICE_ID);
        if device_id != VIRTIO_DEV_INPUT {
            continue;
        }
        // Reset, then ACKNOWLEDGE | DRIVER.
        vmmio_write(base, VMMIO_STATUS, 0);
        vmmio_write(base, VMMIO_STATUS, VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER);
        let (desc, avail, used, buffers, qnum);
        if version == 2 {
            // Modern: accept VIRTIO_F_VERSION_1 (bit 32) if offered.
            vmmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 1);
            let feat_hi = vmmio_read(base, VMMIO_DEVICE_FEATURES);
            vmmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 0);
            vmmio_write(base, VMMIO_DRIVER_FEATURES, 0);
            vmmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 1);
            vmmio_write(base, VMMIO_DRIVER_FEATURES, feat_hi & 1);
            vmmio_write(
                base,
                VMMIO_STATUS,
                VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_FEATURES_OK,
            );
            if vmmio_read(base, VMMIO_STATUS) & VIRTIO_STATUS_FEATURES_OK == 0 {
                let _ = writeln!(uart, "  keyboard: FEATURES_OK rejected by device");
                return None;
            }
            vmmio_write(base, VMMIO_QUEUE_SEL, 0);
            let num_max = vmmio_read(base, VMMIO_QUEUE_NUM_MAX);
            if num_max == 0 {
                let _ = writeln!(uart, "  keyboard: event queue unavailable");
                return None;
            }
            qnum = core::cmp::min(VQ_SIZE as u32, num_max);
            vmmio_write(base, VMMIO_QUEUE_NUM, qnum);
            desc = frame_alloc()?;
            avail = frame_alloc()?;
            used = frame_alloc()?;
            buffers = frame_alloc()?;
            for page in [desc, avail, used, buffers] {
                unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
            }
            vmmio_write(base, VMMIO_QUEUE_DESC_LOW, desc as u32);
            vmmio_write(base, VMMIO_QUEUE_DESC_HIGH, (desc >> 32) as u32);
            vmmio_write(base, VMMIO_QUEUE_DRIVER_LOW, avail as u32);
            vmmio_write(base, VMMIO_QUEUE_DRIVER_HIGH, (avail >> 32) as u32);
            vmmio_write(base, VMMIO_QUEUE_DEVICE_LOW, used as u32);
            vmmio_write(base, VMMIO_QUEUE_DEVICE_HIGH, (used >> 32) as u32);
            vmmio_write(base, VMMIO_QUEUE_READY, 1);
        } else if version == 1 {
            // Legacy (QEMU virt default): 32-bit features, queue laid
            // out as desc table + avail ring, used ring page-aligned
            // after, addressed by QueuePFN. GuestPageSize/QueueAlign
            // registers only exist in this interface.
            const VMMIO_GUEST_PAGE_SIZE: usize = 0x28;
            const VMMIO_QUEUE_ALIGN: usize = 0x3c;
            const VMMIO_QUEUE_PFN: usize = 0x40;
            vmmio_write(base, VMMIO_DRIVER_FEATURES, 0);
            vmmio_write(base, VMMIO_GUEST_PAGE_SIZE, PAGE_SIZE as u32);
            vmmio_write(base, VMMIO_QUEUE_SEL, 0);
            let num_max = vmmio_read(base, VMMIO_QUEUE_NUM_MAX);
            if num_max == 0 {
                let _ = writeln!(uart, "  keyboard: event queue unavailable");
                return None;
            }
            qnum = core::cmp::min(VQ_SIZE as u32, num_max);
            vmmio_write(base, VMMIO_QUEUE_NUM, qnum);
            // Two contiguous frames: [desc|avail][used], plus buffers.
            desc = frame_alloc()?;
            let second = frame_alloc()?;
            if second != desc + PAGE_SIZE {
                let _ = writeln!(uart, "  keyboard: queue frames not contiguous");
                return None;
            }
            avail = desc + qnum as usize * 16;
            used = second;
            buffers = frame_alloc()?;
            for page in [desc, second, buffers] {
                unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
            }
            vmmio_write(base, VMMIO_QUEUE_ALIGN, PAGE_SIZE as u32);
            vmmio_write(base, VMMIO_QUEUE_PFN, (desc >> 12) as u32);
        } else {
            let _ = writeln!(uart, "  keyboard: virtio-mmio v{} not supported", version);
            return None;
        }

        KBD_BASE.store(base as u64, Ordering::Relaxed);
        VQ_DESC.store(desc as u64, Ordering::Relaxed);
        VQ_AVAIL.store(avail as u64, Ordering::Relaxed);
        VQ_USED.store(used as u64, Ordering::Relaxed);
        VQ_BUFFERS.store(buffers as u64, Ordering::Relaxed);
        VQ_LAST_USED.store(0, Ordering::Relaxed);
        VQ_AVAIL_IDX.store(0, Ordering::Relaxed);

        kbd_offer_buffers();
        let status = if version == 2 {
            VIRTIO_STATUS_ACKNOWLEDGE
                | VIRTIO_STATUS_DRIVER
                | VIRTIO_STATUS_FEATURES_OK
                | VIRTIO_STATUS_DRIVER_OK
        } else {
            VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_DRIVER_OK
        };
        vmmio_write(base, VMMIO_STATUS, status);
        let intid = 48 + i as u32;
        KBD_INTID.store(intid as u64, Ordering::Relaxed);
        let _ = writeln!(
            uart,
            "  keyboard: virtio-input at {:#x} (transport {}, INTID {}, queue {})",
            base, i, intid, qnum
        );
        return Some(intid);
    }
    let _ = writeln!(uart, "  keyboard: no virtio-input device (run QEMU with -device virtio-keyboard-device)");
    None
}

/// Enable one SPI in the GIC distributor (priority + target CPU0).
fn gic_enable_spi(intid: u32) {
    unsafe {
        // Priority byte.
        write_volatile((GICD_IPRIORITYR + intid as usize) as *mut u8, 0x80);
        // Target: ITARGETSR at GICD+0x800, byte per INTID, CPU0 = 0x01.
        write_volatile((GICD + 0x800 + intid as usize) as *mut u8, 0x01);
        // Enable: ISENABLERn at GICD+0x100 + 4*(intid/32).
        mmio_write(GICD + 0x100 + 4 * (intid as usize / 32), 1 << (intid % 32));
    }
}

// --- Key decoding ---------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
enum KbdLayout {
    En,
    Fa,
}

static mut KBD_LAYOUT: KbdLayout = KbdLayout::En;
static mut KBD_SHIFT: bool = false;
static mut KBD_ALT: bool = false;
static mut KBD_ALTGR: bool = false;
static mut KBD_CAPS: bool = false;
static mut KBD_LINE: alloc::string::String = alloc::string::String::new();

/// evdev code -> USB HID usage (0 = unmapped / modifier handled apart).
fn evdev_to_hid(code: u16) -> u8 {
    match code {
        // Letters (evdev positions -> HID alphabetical usages 0x04..0x1D)
        30 => 0x04, // A
        48 => 0x05, // B
        46 => 0x06, // C
        32 => 0x07, // D
        18 => 0x08, // E
        33 => 0x09, // F
        34 => 0x0A, // G
        35 => 0x0B, // H
        23 => 0x0C, // I
        36 => 0x0D, // J
        37 => 0x0E, // K
        38 => 0x0F, // L
        50 => 0x10, // M
        49 => 0x11, // N
        24 => 0x12, // O
        25 => 0x13, // P
        16 => 0x14, // Q
        19 => 0x15, // R
        31 => 0x16, // S
        20 => 0x17, // T
        22 => 0x18, // U
        47 => 0x19, // V
        17 => 0x1A, // W
        45 => 0x1B, // X
        21 => 0x1C, // Y
        44 => 0x1D, // Z
        // Number row
        2..=10 => 0x1E + (code - 2) as u8, // 1..9
        11 => 0x27,                        // 0
        12 => 0x2D,                        // minus
        13 => 0x2E,                        // equal
        26 => 0x2F,                        // [
        27 => 0x30,                        // ]
        43 => 0x31,                        // backslash
        39 => 0x33,                        // ;
        40 => 0x34,                        // '
        41 => 0x35,                        // `
        51 => 0x36,                        // ,
        52 => 0x37,                        // .
        53 => 0x38,                        // /
        57 => 0x2C,                        // space
        _ => 0,
    }
}

fn latin_char(hid: u8, shift: bool, caps: bool) -> Option<char> {
    let upper = shift ^ caps;
    let c = match hid {
        0x04..=0x1D => {
            let base = if upper { b'A' } else { b'a' };
            (base + (hid - 0x04)) as char
        }
        0x1E..=0x27 => {
            let digits = b"1234567890";
            let shifted = b"!@#$%^&*()";
            if shift { shifted[(hid - 0x1E) as usize] as char } else { digits[(hid - 0x1E) as usize] as char }
        }
        0x2C => ' ',
        0x2D => if shift { '_' } else { '-' },
        0x2E => if shift { '+' } else { '=' },
        0x2F => if shift { '{' } else { '[' },
        0x30 => if shift { '}' } else { ']' },
        0x31 => if shift { '|' } else { '\\' },
        0x33 => if shift { ':' } else { ';' },
        0x34 => if shift { '"' } else { '\'' },
        0x35 => if shift { '~' } else { '`' },
        0x36 => if shift { '<' } else { ',' },
        0x37 => if shift { '>' } else { '.' },
        0x38 => if shift { '?' } else { '/' },
        _ => return None,
    };
    Some(c)
}

fn fa_char(hid: u8, shift: bool, altgr: bool) -> Option<char> {
    let pick = |e: keymap_fa::Entry| {
        let c = if altgr { e.3 } else if shift { e.2 } else { e.1 };
        if c == keymap_fa::N { None } else { Some(c) }
    };
    if (0x04..=0x1D).contains(&hid) {
        let (n, s, a) = keymap_fa::FA_LETTERS[(hid - 0x04) as usize];
        return pick((hid, n, s, a));
    }
    for &e in keymap_fa::FA.iter().chain(keymap_fa::COMMON.iter()) {
        if e.0 == hid {
            return pick(e);
        }
    }
    None
}

/// Redraw the typed-text line + layout indicator on the framebuffer.
/// Latin text renders as glyphs; non-Latin chars show as U+XXXX so the
/// echo is still visible until a presentation-form font renderer.
fn fb_draw_input() {
    if FB_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    let (line, layout) = unsafe { (KBD_LINE.clone(), KBD_LAYOUT) };
    // Input panel below the info lines.
    fb_rect(80, 540, FB_WIDTH - 160, 110, 0x0E2A47);
    fb_rect(80, 540, FB_WIDTH - 160, 4, 0xFFD166);
    fb_text(104, 556, 3, 0xFFD166, if layout == KbdLayout::Fa { "FA" } else { "EN" });
    fb_text(104, 592, 3, 0x7FD4FF, "type:");
    let mut shown = alloc::string::String::new();
    for c in line.chars() {
        if c.is_ascii() && !c.is_control() {
            shown.push(c);
        } else {
            shown.push_str(&alloc::format!("<U+{:04X}>", c as u32));
        }
        if shown.len() > 52 {
            break;
        }
    }
    fb_text(220, 592, 3, 0xFFFFFF, &shown);
    let base = FB_ADDR.load(Ordering::Relaxed) as usize;
    cache_clean(base + 540 * FB_STRIDE, 110 * FB_STRIDE);
}

/// Handle one evdev event (type/code/value from virtio-input).
fn kbd_handle_event(ev_type: u16, code: u16, value: u32) {
    const EV_KEY: u16 = 1;
    if ev_type != EV_KEY {
        return;
    }
    let pressed = value == 1;
    let repeated = value == 2;
    let mut uart = Uart;
    unsafe {
        match code {
            42 | 54 => {
                // Shift L/R. Alt+Shift (completing the pair) toggles layout.
                if pressed && KBD_ALT {
                    KBD_LAYOUT = if KBD_LAYOUT == KbdLayout::En { KbdLayout::Fa } else { KbdLayout::En };
                    let _ = writeln!(uart, "\n[layout: {}]", if KBD_LAYOUT == KbdLayout::Fa { "FA" } else { "EN" });
                    fb_draw_input();
                }
                KBD_SHIFT = pressed || repeated;
                return;
            }
            56 => {
                // Left Alt. Shift+Alt completing the pair also toggles.
                if pressed && KBD_SHIFT {
                    KBD_LAYOUT = if KBD_LAYOUT == KbdLayout::En { KbdLayout::Fa } else { KbdLayout::En };
                    let _ = writeln!(uart, "\n[layout: {}]", if KBD_LAYOUT == KbdLayout::Fa { "FA" } else { "EN" });
                    fb_draw_input();
                }
                KBD_ALT = pressed || repeated;
                return;
            }
            100 => {
                KBD_ALTGR = pressed || repeated; // Right Alt = AltGr
                return;
            }
            58 => {
                if pressed {
                    KBD_CAPS = !KBD_CAPS;
                }
                return;
            }
            14 => {
                // Backspace
                if pressed || repeated {
                    KBD_LINE.pop();
                    let _ = write!(uart, "\u{8} \u{8}");
                    fb_draw_input();
                }
                return;
            }
            28 => {
                // Enter
                if pressed {
                    let _ = writeln!(uart, "\n[line: {}]", KBD_LINE);
                    KBD_LINE.clear();
                    fb_draw_input();
                }
                return;
            }
            _ => {}
        }
        if !pressed && !repeated {
            return;
        }
        let hid = evdev_to_hid(code);
        if hid == 0 {
            return;
        }
        let c = match KBD_LAYOUT {
            KbdLayout::En => latin_char(hid, KBD_SHIFT, KBD_CAPS),
            KbdLayout::Fa => fa_char(hid, KBD_SHIFT, KBD_ALTGR),
        };
        if let Some(c) = c {
            KBD_LINE.push(c);
            let _ = write!(uart, "{}", c);
            fb_draw_input();
        }
    }
}

/// Drain completed event buffers from the used ring, re-offer them.
fn kbd_poll() {
    let base = KBD_BASE.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    let used = VQ_USED.load(Ordering::Relaxed) as usize;
    let buffers = VQ_BUFFERS.load(Ordering::Relaxed) as usize;
    // Acknowledge device interrupt if pending (also in IRQ path).
    let istatus = vmmio_read(base, VMMIO_INTERRUPT_STATUS);
    if istatus != 0 {
        vmmio_write(base, VMMIO_INTERRUPT_ACK, istatus);
    }
    cache_clean_invalidate(used, PAGE_SIZE);
    cache_clean_invalidate(buffers, PAGE_SIZE);
    let used_idx = unsafe { read_volatile((used + 2) as *const u16) } as u64;
    let mut last = VQ_LAST_USED.load(Ordering::Relaxed);
    let mut processed = 0usize;
    while last != used_idx {
        let slot = (last as usize) % VQ_SIZE;
        // used ring entry: id u32, len u32 at used+4+slot*8
        let id = unsafe { read_volatile((used + 4 + slot * 8) as *const u32) } as usize;
        if id < VQ_SIZE {
            let buf = buffers + id * EV_BUF_SIZE;
            let ev_type = unsafe { read_volatile(buf as *const u16) };
            let code = unsafe { read_volatile((buf + 2) as *const u16) };
            let value = unsafe { read_volatile((buf + 4) as *const u32) };
            kbd_handle_event(ev_type, code, value);
            kbd_requeue(id);
        }
        last = last.wrapping_add(1);
        processed += 1;
        if processed > VQ_SIZE * 4 {
            break; // safety: never spin forever on a corrupt ring
        }
    }
    if processed > 0 {
        VQ_LAST_USED.store(last, Ordering::Relaxed);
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
    } else if intid as u64 == KBD_INTID.load(Ordering::Relaxed) && intid != 0 {
        kbd_poll();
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
    let _ = writeln!(uart, "  milestone 6: virtio keyboard, EN/FA Alt+Shift (QEMU virt)");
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

    match heap_init() {
        Some((base, size)) => {
            let _ = writeln!(uart, "  heap: {} MiB at {:#x}", size / (1024 * 1024), base);
            if heap_self_test(&mut uart) {
                let _ = writeln!(uart, "  heap self-test: PASS");
            } else {
                let _ = writeln!(uart, "  heap self-test: FAIL");
            }
        }
        None => {
            let _ = writeln!(uart, "  heap: FAILED to reserve contiguous frames");
        }
    }

    gic_init();
    if let Some(intid) = keyboard_init(&mut uart) {
        gic_enable_spi(intid);
        fb_draw_input();
    }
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
    let _ = writeln!(uart, "  IRQs unmasked, waiting for ticks + keys (wfi)");

    loop {
        // IRQ is the fast path; poll after every wakeup (tick or key)
        // so no keyboard event can ever sit stuck in the used ring.
        kbd_poll();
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
