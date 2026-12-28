//! ParsaOS kernel module: user (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Userspace — milestone 10: EL0 processes + svc syscalls.
//
// Design:
// - A user process is an ordinary scheduler task whose fabricated
//   exception frame erets to EL0t (SPSR M=0b0000, DAIF unmasked, so
//   the 100 Hz timer preempts it like any kernel task; IRQs from EL0
//   take the Lower-EL vector and land on the task's kernel stack via
//   SP_EL1). Per-task SP_EL0 + TTBR0 are swapped by the scheduler
//   (switch_el0_context), so pid 1 and pid 2 are fully separate.
// - Address space per process: a private L1 table. L1[0]/L1[1] copy
//   the kernel identity blocks verbatim (Device + RAM, AP=00 = EL1
//   only, UXN), so kernel code/stacks stay mapped while a syscall or
//   IRQ from EL0 is being handled, yet EL0 itself cannot read, write
//   or execute a single kernel/MMIO byte through them. The m3 high-VA
//   test page is deliberately NOT copied. L1[2] -> private L2 -> L3
//   maps the user region at USER_BASE (0x8000_0000) in 4K pages:
//     +0x0000 code   AP=11 (EL0 RO), UXN=0, PXN=1  (RX for EL0 only)
//     +0x1000 data   AP=01 (EL0 RW), UXN=1, PXN=1  (RW, never exec)
//     +0x2000        unmapped guard hole
//     +0x3000 stack  AP=01 (EL0 RW), UXN=1, PXN=1, SP_EL0 = +0x4000
//   W^X holds for EL0: no page is both writable and executable.
// - The EL0 program is hand-written AArch64 asm (below), embedded in
//   the kernel image, copied into the process's code frame at spawn
//   and cache-cleaned / icache-invalidated before first eret. It is
//   position-independent (adr for its strings), so the same blob runs
//   at USER_BASE in both processes; x0 selects the mode: 0 = clean
//   exit(42), 1 = attempt a store to a kernel address and fault.
// - Syscall ABI (svc #0, number in x8, args x0-x2, result in x0,
//   negative = -errno, Linux-aarch64-shaped):
//     0 write(fd, ptr, len)  fd must be 1 (UART); len <= 256; the
//                            whole range must lie in mapped readable
//                            user pages (code/data/stack) or -EFAULT
//     1 exit(code)           never returns; task slot retired
//     2 getpid()             -> pid
//     3 yield()              cooperative reschedule, returns 0
//   Unknown numbers return -ENOSYS (-38). EL0 data/instruction aborts
//   print ESR/FAR/ELR and kill only that process (sync_handler).
// - Limitations: no ASIDs (full TLB flush per TTBR0 switch), frames
//   and tables of dead processes are not reaped, PAN is left off (see
//   mmu_init), one code/data/stack page each, no ELF loader yet.

pub(crate) const USER_BASE: usize = 0x8000_0000;
pub(crate) const USER_CODE_VA: usize = USER_BASE;
pub(crate) const USER_DATA_VA: usize = USER_BASE + 0x1000;
pub(crate) const USER_STACK_VA: usize = USER_BASE + 0x3000;
pub(crate) const USER_STACK_TOP: usize = USER_BASE + 0x4000;

pub(crate) const SYS_WRITE: u64 = 0;
pub(crate) const SYS_EXIT: u64 = 1;
pub(crate) const SYS_GETPID: u64 = 2;
pub(crate) const SYS_YIELD: u64 = 3;

extern "C" {
    static user_prog_start: u8;
    static user_prog_end: u8;
}

// The embedded EL0 program. Runs at USER_BASE, x0 = mode (0 clean,
// 1 fault). Only svc + its own pages; no kernel addresses except the
// deliberate forbidden store in fault mode (and a forbidden write()
// pointer the kernel must reject with -EFAULT in both modes).
global_asm!(
    r#"
    .section .rodata.userprog, "a"
    .align 4
    .global user_prog_start
    .global user_prog_end
user_prog_start:
    mov x19, x0                       // mode survives syscalls (callee-saved by ABI convention)
    // write(1, hello, len)
    mov x8, #0
    mov x0, #1
    adr x1, uprog_hello
    mov x2, #(uprog_hello_end - uprog_hello)
    svc #0
    // getpid() -> print "pid=<digit>\n" via a stack buffer
    mov x8, #2
    svc #0
    mov x20, x0
    mov x8, #0
    mov x0, #1
    adr x1, uprog_pid
    mov x2, #(uprog_pid_end - uprog_pid)
    svc #0
    sub sp, sp, #16
    add w9, w20, #48                  // '0' + pid (pid < 10 by construction)
    strb w9, [sp]
    mov w9, #10                       // '\n'
    strb w9, [sp, #1]
    mov x8, #0
    mov x0, #1
    mov x1, sp
    mov x2, #2
    svc #0
    add sp, sp, #16
    // data page is RW: store pid there and read it back
    movz x9, #0x8000, lsl #16
    add x9, x9, #0x1000               // USER_DATA_VA
    str x20, [x9]
    ldr x9, [x9]
    cmp x9, x20
    b.ne uprog_unexpected
    // write(1, 0x40000000, 16): kernel pointer, must return -EFAULT
    mov x8, #0
    mov x0, #1
    movz x1, #0x4000, lsl #16
    mov x2, #16
    svc #0
    cmp x0, #0
    b.ge uprog_unexpected
    mov x8, #0
    mov x0, #1
    adr x1, uprog_rejected
    mov x2, #(uprog_rejected_end - uprog_rejected)
    svc #0
    // yield(), then prove we resumed
    mov x8, #3
    svc #0
    mov x8, #0
    mov x0, #1
    adr x1, uprog_resumed
    mov x2, #(uprog_resumed_end - uprog_resumed)
    svc #0
    cbnz x19, uprog_fault
    // clean path: exit(42)
    mov x8, #1
    mov x0, #42
    svc #0
    b .                               // unreachable
uprog_fault:
    mov x8, #0
    mov x0, #1
    adr x1, uprog_attempt
    mov x2, #(uprog_attempt_end - uprog_attempt)
    svc #0
    movz x9, #0x4000, lsl #16         // kernel identity address (AP=00)
    str xzr, [x9]                     // EL0 data abort: permission fault
    b uprog_unexpected                // only reached if isolation is broken
uprog_unexpected:
    mov x8, #0
    mov x0, #1
    adr x1, uprog_bad
    mov x2, #(uprog_bad_end - uprog_bad)
    svc #0
    mov x8, #1
    mov x0, #99
    svc #0
    b .
uprog_hello:    .ascii "[user] hello from EL0 via svc write\n"
uprog_hello_end:
uprog_pid:      .ascii "[user] pid="
uprog_pid_end:
uprog_rejected: .ascii "[user] kernel-pointer write rejected (-EFAULT) as expected\n"
uprog_rejected_end:
uprog_resumed:  .ascii "[user] resumed after yield\n"
uprog_resumed_end:
uprog_attempt:  .ascii "[user] attempting store to kernel address 0x40000000...\n"
uprog_attempt_end:
uprog_bad:      .ascii "[user] UNEXPECTED: isolation check failed\n"
uprog_bad_end:
    .align 4
user_prog_end:
"#
);

pub(crate) fn user_page_desc(pa: u64, ap: u64, executable: bool) -> u64 {
    // PXN always: the kernel never executes user pages.
    let mut d =
        pa | DESC_VALID | DESC_TABLE | (ATTR_NORMAL << 2) | DESC_AF | DESC_SH_INNER | ap | DESC_PXN;
    if !executable {
        d |= DESC_UXN; // data/stack: EL0 cannot execute either (W^X)
    }
    d
}

pub(crate) fn alloc_zeroed_frame() -> Option<usize> {
    let pa = frame_alloc()?;
    unsafe { core::ptr::write_bytes(pa as *mut u8, 0, PAGE_SIZE) };
    Some(pa)
}

/// Build one process address space and spawn it as a scheduler task.
/// Frames: L1+L2+L3 tables, code, data, stack (+ kernel stack inside
/// sched_spawn_inner). The code frame is filled through its identity
/// VA before the user mapping exists, then cleaned to the point of
/// unification so EL0 instruction fetch sees the program.
pub(crate) fn user_spawn(pid: u64, mode: u64, name: &'static str, uart: &mut Uart) -> bool {
    let (l1, l2, l3, code, data, stack) = match (
        alloc_zeroed_frame(),
        alloc_zeroed_frame(),
        alloc_zeroed_frame(),
        alloc_zeroed_frame(),
        alloc_zeroed_frame(),
        alloc_zeroed_frame(),
    ) {
        (Some(a), Some(b), Some(c), Some(d), Some(e), Some(f)) => (a, b, c, d, e, f),
        _ => {
            let _ = writeln!(uart, "  user: out of frames spawning pid {}", pid);
            return false;
        }
    };
    let prog_len = unsafe {
        &user_prog_end as *const u8 as usize - &user_prog_start as *const u8 as usize
    };
    if prog_len > PAGE_SIZE {
        let _ = writeln!(uart, "  user: program {} bytes exceeds one page", prog_len);
        return false;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(&user_prog_start as *const u8, code as *mut u8, prog_len);
        // Clean D-cache + invalidate I-cache for the code page.
        let mut p = code & !63;
        while p < code + PAGE_SIZE {
            asm!("dc cvau, {}", in(reg) p);
            asm!("ic ivau, {}", in(reg) p);
            p += 64;
        }
        asm!("dsb sy");
        asm!("isb");

        let kernel_l1 = &raw const L1_TABLE.0;
        let t1 = l1 as *mut u64;
        // Kernel identity blocks, verbatim: AP=00 keeps EL0 out.
        write_volatile(t1.add(0), (*kernel_l1)[0]);
        write_volatile(t1.add(1), (*kernel_l1)[1]);
        write_volatile(t1.add(USER_BASE >> 30), (l2 as u64) | DESC_VALID | DESC_TABLE);
        let t2 = l2 as *mut u64;
        write_volatile(t2.add(0), (l3 as u64) | DESC_VALID | DESC_TABLE);
        let t3 = l3 as *mut u64;
        write_volatile(t3.add(0), user_page_desc(code as u64, DESC_AP_EL0_RO, true));
        write_volatile(t3.add(1), user_page_desc(data as u64, DESC_AP_EL0_RW, false));
        // t3[2] left invalid: guard hole between data and stack.
        write_volatile(t3.add(3), user_page_desc(stack as u64, DESC_AP_EL0_RW, false));
        asm!("dsb sy");
    }
    let _ = writeln!(
        uart,
        "  user: pid {} mode={} ttbr0={:#x} code {:#x}->{:#x} RX-EL0, data {:#x}->{:#x} RW-NX, stack {:#x}..{:#x} RW-NX, guard hole {:#x}",
        pid, mode, l1, USER_CODE_VA, code, USER_DATA_VA, data, USER_STACK_VA, USER_STACK_TOP,
        USER_BASE + 0x2000
    );
    // SPSR EL0t (M=0b0000), DAIF unmasked: timer preempts EL0 too.
    sched_spawn_inner(
        name,
        USER_CODE_VA as u64,
        0,
        mode,
        pid,
        USER_STACK_TOP as u64,
        l1 as u64,
        uart,
    )
}

/// Spawn pid 1 (clean exit 42) and pid 2 (faults on a kernel store).
/// Called with IRQs masked, after sched_init.
pub(crate) fn user_init(uart: &mut Uart) {
    let _ = writeln!(
        uart,
        "  user: EL0 processes at {:#x}, svc ABI x8=nr (0=write 1=exit 2=getpid 3=yield)",
        USER_BASE
    );
    let ok = user_spawn(1, 0, "user1", uart) & user_spawn(2, 1, "user2", uart);
    if !ok {
        let _ = writeln!(uart, "  user: spawn FAILED");
    }
}

/// Is [ptr, ptr+len) entirely inside mapped readable user pages?
/// Checked page by page so a range spanning the guard hole (or any
/// kernel/MMIO address) is rejected before the kernel copies a byte.
pub(crate) fn user_range_readable(ptr: u64, len: u64) -> bool {
    if len == 0 {
        return true;
    }
    let end = match ptr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    let mut page = ptr & !(PAGE_SIZE as u64 - 1);
    while page < end {
        if page != USER_CODE_VA as u64
            && page != USER_DATA_VA as u64
            && page != USER_STACK_VA as u64
        {
            return false;
        }
        page += PAGE_SIZE as u64;
    }
    true
}

pub(crate) fn current_pid() -> u64 {
    unsafe {
        let tasks = &raw const TASKS;
        (*tasks)[SCHED_CURRENT].pid
    }
}

/// Handle an svc from EL0. `frame` is the saved exception frame on
/// the process's kernel stack (x0 at +0, x8 at +64); the return
/// value is the frame to resume — the same one with x0 = result, or
/// another task's after yield/exit.
pub(crate) fn handle_syscall(frame: u64) -> u64 {
    let arg = |i: u64| unsafe { read_volatile((frame + i * 8) as *const u64) };
    let set_ret = |v: u64| unsafe { write_volatile(frame as *mut u64, v) };
    let nr = arg(8);
    match nr {
        SYS_WRITE => {
            let (fd, ptr, len) = (arg(0), arg(1), arg(2));
            if fd != 1 {
                set_ret((-9i64) as u64); // -EBADF
            } else if len > 256 || !user_range_readable(ptr, len) {
                set_ret((-14i64) as u64); // -EFAULT
            } else {
                // Validated range in EL0 pages; AP lets EL1 read it
                // (PAN off, see mmu_init). Byte copy, UART out.
                let mut uart = Uart;
                for i in 0..len {
                    let b = unsafe { read_volatile((ptr + i) as *const u8) };
                    if b == b'\n' {
                        uart.putc(b'\r');
                    }
                    uart.putc(b);
                }
                set_ret(len);
            }
            frame
        }
        SYS_EXIT => {
            let code = arg(0);
            let mut uart = Uart;
            let _ = writeln!(
                uart,
                "[user] pid {} exit({}) via svc, kernel continues (sched_tick={})",
                current_pid(),
                code,
                SCHED_TICKS.load(Ordering::Relaxed)
            );
            sched_terminate_current()
        }
        SYS_GETPID => {
            set_ret(current_pid());
            frame
        }
        SYS_YIELD => {
            set_ret(0);
            schedule(frame)
        }
        _ => {
            set_ret((-38i64) as u64); // -ENOSYS
            frame
        }
    }
}

