//! ParsaOS kernel module: handlers (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Rust exception handlers (called from the asm stubs above).

/// Synchronous exception handler. Returns the frame to resume.
/// - svc from EL0 (EC=0x15): dispatch the syscall ABI (m10); yield/
///   exit return another task's frame.
/// - EL0 data/instruction abort (EC=0x24/0x20): report ESR/FAR/ELR,
///   kill only that process, resume the next task — the kernel,
///   ticks and input keep running.
/// - Anything from EL1 (e.g. the sync-test BRK, EC=0x3c): a kernel
///   bug; print and halt, as before m10.
#[no_mangle]
pub extern "C" fn sync_handler(frame_sp: u64) -> u64 {
    // Syndrome registers, read via the arch_asm `mrs` wrappers
    // before anything can take a nested synchronous exception.
    let (esr, far, elr) = unsafe {
        (
            arch_asm::read_esr_el1(),
            arch_asm::read_far_el1(),
            arch_asm::read_elr_el1(),
        )
    };
    let ec = esr >> 26;
    if ec == 0x15 {
        // SVC instruction, AArch64 (from EL0; kernel never svcs).
        return handle_syscall(frame_sp);
    }
    if ec == 0x24 || ec == 0x20 {
        // Data / instruction abort from a lower EL (EL0 user code).
        let mut uart = Uart;
        let kind = if ec == 0x24 { "data" } else { "instruction" };
        let _ = writeln!(
            uart,
            "[user] pid {} EL0 {} abort: ESR_EL1={:#018x} (EC={:#x} FSC={:#x}) FAR_EL1={:#018x} ELR_EL1={:#018x}",
            current_pid(),
            kind,
            esr,
            ec,
            esr & 0x3f,
            far,
            elr
        );
        if current_profile() == PROFILE_LINUX {
            crate::elf::note_fault(); // shell wait loop reports + reaps (m18)
        }
        let _ = writeln!(
            uart,
            "[user] pid {} killed, kernel continues (sched_tick={})",
            current_pid(),
            SCHED_TICKS.load(Ordering::Relaxed)
        );
        return sched_terminate_current();
    }
    let mut uart = Uart;
    let _ = writeln!(uart, "synchronous exception:");
    let _ = writeln!(uart, "  ESR_EL1 = {:#018x} (EC = {:#x})", esr, ec);
    let _ = writeln!(uart, "  FAR_EL1 = {:#018x}", far);
    let _ = writeln!(uart, "  ELR_EL1 = {:#018x}", elr);
    let _ = writeln!(uart, "  halting");
    loop {
        arch_asm::wfe();
    }
}

#[no_mangle]
pub extern "C" fn unexpected_handler() -> ! {
    let mut uart = Uart;
    let _ = writeln!(uart, "unexpected exception (FIQ/SError), halting");
    loop {
        arch_asm::wfe();
    }
}

/// IRQ handler. `frame_sp` is the interrupted task's exception
/// frame; the return value is the frame the stub resumes from —
/// the same one normally, another task's when the scheduler
/// switches (timer quantum expiry or yield SGI). EOI is always
/// written before returning, so the resumed task never inherits an
/// active interrupt. Runs on the interrupted task's stack with IRQs
/// masked by exception entry (no nesting).
#[no_mangle]
pub extern "C" fn irq_handler(frame_sp: u64) -> u64 {
    let iar = unsafe { mmio_read(GICC_IAR) };
    let intid = iar & 0x3ff;
    if intid == SPURIOUS_INTID {
        return frame_sp; // spurious: no EOI
    }
    let mut resume = frame_sp;
    if intid == TIMER_INTID {
        // Rearm first so the period stays 10ms regardless of print time.
        timer_rearm();
        let ticks = SCHED_TICKS.fetch_add(1, Ordering::Relaxed) + 1;
        if ticks % TIMER_HZ == 0 {
            // Whole second: the pre-m9 1s tick, status bar + serial.
            let n = TICK_COUNT.fetch_add(1, Ordering::Relaxed) + 1;
            // Topbar tick readout: repaint from task/idle context,
            // never render in the IRQ handler (milestone 13).
            gui::mark_dirty();
            let mut uart = Uart;
            let _ = writeln!(
                uart,
                "tick {} (sched switches={}, current={}, A={} B={} C={})",
                n,
                SCHED_SWITCHES.load(Ordering::Relaxed),
                sched_current_name(),
                TASK_COUNTERS[0].load(Ordering::Relaxed),
                TASK_COUNTERS[1].load(Ordering::Relaxed),
                TASK_COUNTERS[2].load(Ordering::Relaxed)
            );
        }
        if ticks % QUANTUM_TICKS == 0 {
            resume = schedule(frame_sp);
        }
    } else if intid == YIELD_INTID {
        resume = schedule(frame_sp);
    } else if unsafe { (*(&raw const KBD_DEV)).as_ref().map_or(0, |d| d.intid) } == intid {
        input_poll(false);
    } else if unsafe { (*(&raw const MOUSE_DEV)).as_ref().map_or(0, |d| d.intid) } == intid {
        input_poll(true);
    } else {
        let mut uart = Uart;
        let _ = writeln!(uart, "unexpected IRQ {}", intid);
    }
    unsafe { mmio_write(GICC_EOIR, iar) };
    resume
}

