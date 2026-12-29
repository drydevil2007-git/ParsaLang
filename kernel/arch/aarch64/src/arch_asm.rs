//! ParsaOS kernel module: arch_asm — the small AArch64 assembly
//! primitives that have no Rust equivalent.
//!
//! Why assembly here at all: PSTATE (DAIF), system registers
//! (SP_EL0, TTBR0_EL1, VBAR_EL1, ESR/FAR/ELR_EL1), TLB maintenance
//! and the wait/barrier hints are only reachable with `mrs`/`msr`/
//! `tlbi`/`wfi`/`wfe`/`dsb`/`isb` instructions; `core::arch::asm!`
//! is the way to emit them. Everything else in the kernel is Rust.
//! The big assembly pieces live elsewhere and are deliberately NOT
//! duplicated here: boot (`_start` in main.rs), the exception
//! vector table + SAVE_REGS/RESTORE_REGS context-switch frames
//! (exceptions.rs), and the embedded EL0 user program (user.rs).
//!
//! This module exists so each scattered one-instruction `asm!` gets
//! one documented home: what it does, its register/ABI contract and
//! its clobbers, instead of the same bare `asm!("msr DAIFSet, #2")`
//! repeated at every call site. (Named `arch_asm`, not `asm`, so it
//! cannot shadow the `asm!` macro imported at the crate root.)
//!
//! Clobber contract for every wrapper below: no general-purpose
//! register is clobbered except an explicit `out(reg)` result, NZCV
//! is preserved (`preserves_flags` — none of these instructions
//! touch the condition flags; DAIF is a separate PSTATE field), and
//! the stack is untouched (`nostack`). `nomem` is deliberately NOT
//! claimed: barriers and system-register writes must stay ordered
//! against surrounding memory accesses, so the compiler treats each
//! block as potentially touching memory, exactly as the previous
//! inline `asm!` at the call sites did. All wrappers are
//! `#[inline(always)]`, so call sites compile to the same single
//! instruction(s) as before — no behavior change.

use core::arch::asm;

// ---------------------------------------------------------------------
// Interrupt masking (PSTATE.DAIF, bit I = IRQ mask).

/// Mask IRQs (DAIF.I = 1), returning the previous DAIF value so the
/// caller can restore it exactly with [`irq_restore`]. Prefer this
/// save/restore pair over an unconditional unmask: it nests safely
/// inside an already-masked section.
///
/// Assembly: `mrs` reads DAIF, `msr DAIFSet, #2` sets only the I
/// bit (D/A/F untouched). One `asm!` block so the compiler cannot
/// split the pair. Clobbers: only the output register.
///
/// # Safety
/// Masking IRQs stalls preemption, the timer tick and input until
/// restored; the caller must restore promptly and must not block
/// (e.g. `wfi` expecting a tick) while masked unless a wakeup IRQ
/// is already pending.
#[inline(always)]
pub(crate) unsafe fn irq_mask_save() -> u64 {
    let daif: u64;
    asm!(
        "mrs {}, DAIF",
        "msr DAIFSet, #2",
        out(reg) daif,
        options(nostack, preserves_flags)
    );
    daif
}

/// Restore DAIF to a value previously returned by
/// [`irq_mask_save`] (`msr DAIF, {}`). Clobbers: none.
///
/// # Safety
/// `daif` must come from `irq_mask_save` on this CPU; restoring an
/// arbitrary value could unmask IRQs inside a critical section or
/// mask FIQ/SError/debug exceptions the kernel does not expect.
#[inline(always)]
pub(crate) unsafe fn irq_restore(daif: u64) {
    asm!("msr DAIF, {}", in(reg) daif, options(nostack, preserves_flags));
}

/// Unmask IRQs (`msr DAIFClr, #2`, clears only the I bit).
/// Clobbers: none.
///
/// # Safety
/// Only call once exception vectors, GIC and scheduler state are
/// ready to take an IRQ on the current stack, and not inside a
/// section that relies on IRQs staying masked (use
/// [`irq_restore`] there instead).
#[inline(always)]
pub(crate) unsafe fn irq_unmask() {
    asm!("msr DAIFClr, #2", options(nostack, preserves_flags));
}

// ---------------------------------------------------------------------
// Wait hints. Both are hints, not sleeps with a guarantee: either
// may return spuriously, so callers always loop and re-check their
// condition. Clobbers: none. Safe: worst case they return at once.

/// `wfi` — wait for interrupt: idle the core until an IRQ (taken or
/// merely pending-and-masked) wakes it. Used by the idle task and
/// parked tasks; the wakeup itself is handled by the IRQ path.
#[inline(always)]
pub(crate) fn wfi() {
    unsafe { asm!("wfi", options(nostack, preserves_flags)) };
}

/// `wfe` — wait for event: low-power spin for halt paths (panic,
/// unexpected exception, stack-guard corruption) where no IRQ will
/// ever be serviced again.
#[inline(always)]
pub(crate) fn wfe() {
    unsafe { asm!("wfe", options(nostack, preserves_flags)) };
}

// ---------------------------------------------------------------------
// Per-task EL0 context + address-space switch (scheduler, m10).

/// Read SP_EL0 (`mrs {}, SP_EL0`): the current task's user stack
/// pointer, saved into its TCB on a switch. Clobbers: only the
/// output register.
///
/// # Safety
/// EL1 only (it would trap at EL0); the value is only meaningful
/// for the task currently installed.
#[inline(always)]
pub(crate) unsafe fn read_sp_el0() -> u64 {
    let sp_el0: u64;
    asm!("mrs {}, SP_EL0", out(reg) sp_el0, options(nostack, preserves_flags));
    sp_el0
}

/// Write SP_EL0 (`msr SP_EL0, {}`): install the incoming task's
/// user stack pointer before `eret` to EL0. Clobbers: none.
///
/// # Safety
/// EL1 only; `sp_el0` must be the incoming task's saved user stack
/// (0 for kernel tasks, which never run at EL0).
#[inline(always)]
pub(crate) unsafe fn write_sp_el0(sp_el0: u64) {
    asm!("msr SP_EL0, {}", in(reg) sp_el0, options(nostack, preserves_flags));
}

/// Read TPIDR_EL0 (`mrs {}, TPIDR_EL0`): the current task's user
/// thread pointer (m25 TLS). EL0 code reads it directly for
/// __thread variables, so it is per-task state saved/restored on
/// every switch exactly like SP_EL0. Clobbers: only the output.
///
/// # Safety
/// EL1 only in this kernel's use; value meaningful for the
/// currently installed task.
#[inline(always)]
pub(crate) unsafe fn read_tpidr_el0() -> u64 {
    let tp: u64;
    asm!("mrs {}, TPIDR_EL0", out(reg) tp, options(nostack, preserves_flags));
    tp
}

/// Write TPIDR_EL0 (`msr TPIDR_EL0, {}`): install the incoming
/// task's thread pointer before `eret` to EL0 (0 for kernel tasks
/// and native processes, which do not use TLS). Clobbers: none.
///
/// # Safety
/// EL1 only; `tp` must be the incoming task's saved TPIDR_EL0.
#[inline(always)]
pub(crate) unsafe fn write_tpidr_el0(tp: u64) {
    asm!("msr TPIDR_EL0, {}", in(reg) tp, options(nostack, preserves_flags));
}

/// Install a new TTBR0_EL1 page-table root and flush the TLB:
/// `msr TTBR0_EL1` + `dsb sy` + `tlbi vmalle1is` + `dsb sy` +
/// `isb`, in one `asm!` block so the architecturally required
/// ordering (table write visible, TLB invalidated everywhere,
/// pipeline refetched) cannot be split or reordered. There are no
/// ASIDs yet, so the flush is whole-TLB. Clobbers: none.
///
/// # Safety
/// EL1 only, IRQs masked. `ttbr0` must point at a valid table that
/// keeps the currently executing kernel code and stack mapped (both
/// the kernel and per-process tables identity-map the kernel), or
/// the next instruction fetch faults.
#[inline(always)]
pub(crate) unsafe fn switch_ttbr0(ttbr0: u64) {
    asm!(
        "msr TTBR0_EL1, {}",
        "dsb sy",
        "tlbi vmalle1is",
        "dsb sy",
        "isb",
        in(reg) ttbr0,
        options(nostack, preserves_flags)
    );
}

// ---------------------------------------------------------------------
// Exception setup + syndrome registers.

/// Install the exception vector table: `msr VBAR_EL1, {}` + `isb`
/// (the `isb` makes the new VBAR visible to subsequent exception
/// entry). One block, ordered. Clobbers: none.
///
/// # Safety
/// EL1 only; `vbar` must be the 0x800-aligned address of a complete
/// 16-entry vector table (exceptions.rs) that stays mapped.
#[inline(always)]
pub(crate) unsafe fn install_vbar_el1(vbar: u64) {
    asm!(
        "msr VBAR_EL1, {}",
        "isb",
        in(reg) vbar,
        options(nostack, preserves_flags)
    );
}

/// Read ESR_EL1 (`mrs {}, ESR_EL1`): exception class + syndrome for
/// the synchronous exception being handled. Clobbers: only the
/// output register.
///
/// # Safety
/// EL1 only; only meaningful inside the sync handler, before any
/// nested synchronous exception overwrites it.
#[inline(always)]
pub(crate) unsafe fn read_esr_el1() -> u64 {
    let esr: u64;
    asm!("mrs {}, ESR_EL1", out(reg) esr, options(nostack, preserves_flags));
    esr
}

/// Read FAR_EL1 (`mrs {}, FAR_EL1`): faulting address for a data/
/// instruction abort. Clobbers: only the output register.
///
/// # Safety
/// Same contract as [`read_esr_el1`].
#[inline(always)]
pub(crate) unsafe fn read_far_el1() -> u64 {
    let far: u64;
    asm!("mrs {}, FAR_EL1", out(reg) far, options(nostack, preserves_flags));
    far
}

/// Read ELR_EL1 (`mrs {}, ELR_EL1`): return address of the
/// interrupted context. (The entry stub also saves it in the
/// exception frame; this read is for diagnostics.)
/// Clobbers: only the output register.
///
/// # Safety
/// Same contract as [`read_esr_el1`].
#[inline(always)]
pub(crate) unsafe fn read_elr_el1() -> u64 {
    let elr: u64;
    asm!("mrs {}, ELR_EL1", out(reg) elr, options(nostack, preserves_flags));
    elr
}
