//! ParsaOS kernel module: exceptions (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Exception vector table (EL1) + entry stubs.
//
// 16 entries x 0x80 bytes, table 0x800-aligned for VBAR_EL1:
//   0x000 Current EL, SP_EL0 : sync / IRQ / FIQ / SError
//   0x200 Current EL, SP_ELx : sync / IRQ / FIQ / SError  <- we run here
//   0x400 Lower EL, AArch64  : sync / IRQ / FIQ / SError
//   0x600 Lower EL, AArch32  : sync / IRQ / FIQ / SError
// Every entry saves a full exception frame on the interrupted stack:
// x0-x30, ELR_EL1, SPSR_EL1, and the FP/SIMD registers q0-q31 +
// FPCR/FPSR (rustc emits NEON for memcpy/pattern code, so a task's
// live vector registers must survive an IRQ — milestone 9). Frame is
// 800 bytes: GPRs at 0..264, ELR 248, SPSR 256, q0-q31 at 272..784,
// FPCR 784, FPSR 792. The IRQ stub passes the frame pointer to the
// Rust handler and resumes from whatever frame pointer it returns,
// which is how the scheduler switches tasks: return another task's
// saved frame and RESTORE_REGS + eret lands in that task. The sync
// handler never returns (halts), but the stub is written so it could.
//
// Why assembly, and the exact contract (this is the context switch;
// there is no other one — see sched.rs):
// - Only asm can do this job: build the frame on the interrupted
//   stack before any Rust runs, swap sp to another task's frame,
//   and `eret` back to EL1h/EL0t with ELR/SPSR restored. Rust has
//   no access to sp/ELR/SPSR/eret.
// - Entry: hardware has already masked DAIF and put the return
//   PC/flags in ELR_EL1/SPSR_EL1; sp is SP_EL1 (the interrupted
//   kernel task's stack, or the user task's kernel stack from EL0).
//   SAVE_REGS pushes the 800-byte frame (sp -= 800, 16-byte aligned
//   as AAPCS requires for the `bl` into Rust). Its only scratch
//   registers are x9/x10, used for ELR/SPSR/FPCR/FPSR *after* the
//   original x9/x10 are already stored in the frame — so no
//   interrupted register is lost. RESTORE_REGS mirrors this: x9/x10
//   scratch first, real x9/x10 reloaded from the frame last.
// - Stub <-> Rust ABI (AAPCS64): x0 = frame pointer in, x0 = frame
//   pointer to resume out (sync_handler/irq_handler in handlers.rs;
//   syscalls read/write argument registers x0-x8 inside the frame).
//   The `bl` clobbers caller-saved registers as usual, which is
//   safe because the full interrupted state is in the frame, not in
//   registers. The stub then does `mov sp, x0`, RESTORE_REGS, eret.
// - Frame layout is a cross-file contract: 800 bytes must equal
//   EXCEPTION_FRAME_SIZE in sched.rs, and offsets x30=240, ELR=248,
//   SPSR=256 must match the fabricated frames in sched_spawn_inner.
//   Change one side and task spawn/switch breaks silently.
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
    sub sp, sp, #800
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
    stp q0,  q1,  [sp, #272]
    stp q2,  q3,  [sp, #304]
    stp q4,  q5,  [sp, #336]
    stp q6,  q7,  [sp, #368]
    stp q8,  q9,  [sp, #400]
    stp q10, q11, [sp, #432]
    stp q12, q13, [sp, #464]
    stp q14, q15, [sp, #496]
    stp q16, q17, [sp, #528]
    stp q18, q19, [sp, #560]
    stp q20, q21, [sp, #592]
    stp q22, q23, [sp, #624]
    stp q24, q25, [sp, #656]
    stp q26, q27, [sp, #688]
    stp q28, q29, [sp, #720]
    stp q30, q31, [sp, #752]
    mrs x9, fpcr
    mrs x10, fpsr
    str x9,  [sp, #784]
    str x10, [sp, #792]
    .endm

    .macro RESTORE_REGS
    ldr x9,  [sp, #248]
    ldr x10, [sp, #256]
    msr elr_el1, x9
    msr spsr_el1, x10
    ldp q0,  q1,  [sp, #272]
    ldp q2,  q3,  [sp, #304]
    ldp q4,  q5,  [sp, #336]
    ldp q6,  q7,  [sp, #368]
    ldp q8,  q9,  [sp, #400]
    ldp q10, q11, [sp, #432]
    ldp q12, q13, [sp, #464]
    ldp q14, q15, [sp, #496]
    ldp q16, q17, [sp, #528]
    ldp q18, q19, [sp, #560]
    ldp q20, q21, [sp, #592]
    ldp q22, q23, [sp, #624]
    ldp q24, q25, [sp, #656]
    ldp q26, q27, [sp, #688]
    ldp q28, q29, [sp, #720]
    ldp q30, q31, [sp, #752]
    ldr x9,  [sp, #784]
    ldr x10, [sp, #792]
    msr fpcr, x9
    msr fpsr, x10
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
    add sp, sp, #800
    .endm

sync_entry:
    SAVE_REGS
    mov x0, sp            // frame pointer (syscalls read/write x0-x8 in it)
    bl sync_handler       // returns frame to resume (yield/exit/fault switch)
    mov sp, x0
    RESTORE_REGS
    eret

irq_entry:
    SAVE_REGS
    mov x0, sp            // frame pointer of the interrupted task
    bl irq_handler        // returns frame to resume (may be another task)
    mov sp, x0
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
    pub(crate) static exception_vectors: u8;
}

