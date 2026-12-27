//! justOS aarch64 boot stub — milestone 2: exceptions + GIC + timer.
//! NOT the justOS kernel; a proof that Rust code boots on ARM64, takes
//! interrupts, and keeps time. See PLAN.md for what comes next.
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
    let _ = writeln!(uart, "justOS aarch64: hello from ARM64");
    let _ = writeln!(uart, "  milestone 2: exceptions + GIC + timer (QEMU virt)");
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
