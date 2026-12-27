//! ParsaOS aarch64 kernel bring-up — milestone 3: MMU/paging.
//! Milestones 1-2: boot, exception vectors, GICv2, generic timer.
//! Milestone 3 adds EL1 MMU (identity map + one high-VA test page)
//! and a physical frame allocator with a boot self-test.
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
    let _ = writeln!(uart, "  milestone 3: MMU + frame allocator (QEMU virt)");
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
