//! ParsaOS kernel module: gic_timer (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// GICv2 on QEMU virt: distributor 0x08000000, CPU interface 0x08010000.
pub(crate) const GICD: usize = 0x0800_0000;
pub(crate) const GICC: usize = 0x0801_0000;

pub(crate) const GICD_CTLR: usize = GICD;
pub(crate) const GICD_ISENABLER0: usize = GICD + 0x100;
pub(crate) const GICD_IPRIORITYR: usize = GICD + 0x400;

pub(crate) const GICC_CTLR: usize = GICC;
pub(crate) const GICC_PMR: usize = GICC + 0x04;
pub(crate) const GICC_BPR: usize = GICC + 0x08;
pub(crate) const GICC_IAR: usize = GICC + 0x0C;
pub(crate) const GICC_EOIR: usize = GICC + 0x10;

/// Virtual timer PPI. Chosen over the physical timer (INTID 30) because
/// CNTV_* is what a guest kernel normally owns; the physical timer is
/// typically reserved for EL2/firmware. QEMU virt wires both, but CNTV
/// is the portable choice for EL1 code that may later run virtualized.
pub(crate) const TIMER_INTID: u32 = 27;
/// SGI 0: a task raises it on itself to yield cooperatively (m9).
pub(crate) const YIELD_INTID: u32 = 0;
pub(crate) const SPURIOUS_INTID: u32 = 1023;
/// GICD_SGIR: writing it raises a software-generated interrupt.
pub(crate) const GICD_SGIR: usize = GICD + 0xf00;

pub(crate) unsafe fn mmio_write(addr: usize, val: u32) {
    write_volatile(addr as *mut u32, val);
}

pub(crate) unsafe fn mmio_read(addr: usize) -> u32 {
    read_volatile(addr as *const u32)
}

pub(crate) fn gic_init() {
    unsafe {
        // Distributor off while configuring.
        mmio_write(GICD_CTLR, 0);
        // Priority for the timer PPI (byte-addressed register).
        write_volatile((GICD_IPRIORITYR + TIMER_INTID as usize) as *mut u8, 0x80);
        // Priority for SGI 0, the scheduler yield interrupt (m9).
        write_volatile((GICD_IPRIORITYR + YIELD_INTID as usize) as *mut u8, 0x80);
        // Enable PPI 27 + SGI 0 (ISENABLER0 covers INTIDs 0..31).
        mmio_write(GICD_ISENABLER0, (1 << TIMER_INTID) | (1 << YIELD_INTID));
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
// ARM generic (virtual) timer. Milestone 9 raises it to a 100 Hz
// scheduler tick (10 ms); the familiar 1-second "tick N" is derived
// from it (every 100 scheduler ticks) so the status bar and serial
// log keep their old cadence while the scheduler gets a 100 ms
// quantum (10 scheduler ticks, see QUANTUM_TICKS below).
pub(crate) const TIMER_HZ: u64 = 100;
pub(crate) static TICK_COUNT: AtomicU64 = AtomicU64::new(0); // whole seconds
pub(crate) static SCHED_TICKS: AtomicU64 = AtomicU64::new(0); // 100 Hz ticks
pub(crate) static TIMER_FREQ: AtomicU64 = AtomicU64::new(0);

pub(crate) fn timer_init() -> u64 {
    let freq: u64;
    unsafe {
        asm!("mrs {}, CNTFRQ_EL0", out(reg) freq);
        // Arm first tick 10ms out, then enable (bit0), unmask (bit1=0).
        asm!("msr CNTV_TVAL_EL0, {}", in(reg) freq / TIMER_HZ);
        asm!("msr CNTV_CTL_EL0, {}", in(reg) 1u64);
    }
    TIMER_FREQ.store(freq, Ordering::Relaxed);
    freq
}

pub(crate) fn timer_rearm() {
    let freq = TIMER_FREQ.load(Ordering::Relaxed);
    unsafe {
        asm!("msr CNTV_TVAL_EL0, {}", in(reg) freq / TIMER_HZ);
    }
}

/// Current virtual counter value (for task busy-work deadlines).
pub(crate) fn cntvct() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, CNTVCT_EL0", out(reg) v) };
    v
}


