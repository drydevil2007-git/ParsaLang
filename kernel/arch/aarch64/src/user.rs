//! ParsaOS kernel module: user (split from main.rs; no behavior change).

use crate::*;

use alloc::vec::Vec;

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
        PROFILE_NATIVE,
        0, // no TLS thread pointer for native processes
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

/// One EL0-accessible page found by walking a process page table.
pub(crate) struct UserPage {
    pub(crate) pa: usize, // frame base (identity-mapped for EL1)
    pub(crate) writable: bool,
    pub(crate) executable: bool,
}

/// Translate `va` in the address space rooted at `ttbr0` (m18:
/// generalized from the m10 fixed code/data/stack pages so the ELF
/// loader's arbitrary segment/stack/brk/mmap pages validate the
/// same way). Kernel identity blocks have AP=00, so they translate
/// to None here — EL0 cannot reach them, and neither can a syscall
/// copy that goes through this walk.
pub(crate) fn user_translate(ttbr0: u64, va: u64) -> Option<UserPage> {
    if va >= (1u64 << 39) {
        return None; // T0SZ=25: 39-bit VA space
    }
    let desc_at = |table: u64, idx: u64| -> u64 {
        unsafe { read_volatile((table + idx * 8) as *const u64) }
    };
    let page_of = |desc: u64, offset_mask: u64| -> Option<UserPage> {
        let ap = (desc >> 6) & 0b11;
        if ap != 0b01 && ap != 0b11 {
            return None; // EL0 has no access (kernel blocks)
        }
        Some(UserPage {
            pa: ((desc & 0x0000_ffff_ffff_f000) | (va & offset_mask)) as usize
                & !(PAGE_SIZE - 1),
            writable: ap == 0b01,
            executable: desc & DESC_UXN == 0,
        })
    };
    let l1 = desc_at(ttbr0, (va >> 30) & 0x1ff);
    if l1 & DESC_VALID == 0 {
        return None;
    }
    if l1 & DESC_TABLE == 0 {
        return page_of(l1, 0x3fff_ffff); // 1 GiB block
    }
    let l2 = desc_at(l1 & 0x0000_ffff_ffff_f000, (va >> 21) & 0x1ff);
    if l2 & DESC_VALID == 0 {
        return None;
    }
    if l2 & DESC_TABLE == 0 {
        return page_of(l2, 0x1f_ffff); // 2 MiB block
    }
    let l3 = desc_at(l2 & 0x0000_ffff_ffff_f000, (va >> 12) & 0x1ff);
    if l3 & DESC_VALID == 0 {
        return None;
    }
    page_of(l3, 0xfff)
}

pub(crate) fn current_ttbr0() -> u64 {
    unsafe {
        let tasks = &raw const TASKS;
        (*tasks)[SCHED_CURRENT].ttbr0
    }
}

/// Copy from the current process's user memory. Every page is
/// validated by the walk first-class (chunked per page), then read
/// through the frame's identity PA — never through the user VA, so
/// a bad pointer can only produce `false`, never a kernel fault.
pub(crate) fn copy_from_user(dst: &mut [u8], va: u64) -> bool {
    let ttbr0 = current_ttbr0();
    let mut done = 0usize;
    while done < dst.len() {
        let cur = match va.checked_add(done as u64) {
            Some(v) => v,
            None => return false,
        };
        let page = match user_translate(ttbr0, cur) {
            Some(p) => p,
            None => return false,
        };
        let off = (cur as usize) & (PAGE_SIZE - 1);
        let n = core::cmp::min(PAGE_SIZE - off, dst.len() - done);
        unsafe {
            core::ptr::copy_nonoverlapping(
                (page.pa + off) as *const u8,
                dst.as_mut_ptr().add(done),
                n,
            );
        }
        done += n;
    }
    true
}

/// Copy to the current process's user memory (pages must be
/// EL0-writable; read-only code pages reject the copy).
pub(crate) fn copy_to_user(va: u64, src: &[u8]) -> bool {
    let ttbr0 = current_ttbr0();
    let mut done = 0usize;
    while done < src.len() {
        let cur = match va.checked_add(done as u64) {
            Some(v) => v,
            None => return false,
        };
        let page = match user_translate(ttbr0, cur) {
            Some(p) if p.writable => p,
            _ => return false,
        };
        let off = (cur as usize) & (PAGE_SIZE - 1);
        let n = core::cmp::min(PAGE_SIZE - off, src.len() - done);
        unsafe {
            core::ptr::copy_nonoverlapping(
                src.as_ptr().add(done),
                (page.pa + off) as *mut u8,
                n,
            );
        }
        done += n;
    }
    true
}

/// Is [ptr, ptr+len) entirely inside mapped EL0-readable pages of
/// the current process? (m10 fixed pages, m18 ELF pages alike.)
pub(crate) fn user_range_readable(ptr: u64, len: u64) -> bool {
    if len == 0 {
        return true;
    }
    let end = match ptr.checked_add(len) {
        Some(e) => e,
        None => return false,
    };
    let ttbr0 = current_ttbr0();
    let mut page = ptr & !(PAGE_SIZE as u64 - 1);
    while page < end {
        if user_translate(ttbr0, page).is_none() {
            return false;
        }
        page += PAGE_SIZE as u64;
    }
    true
}

/// Fresh process address space (m18, shared shape with m10): private
/// L1 with the kernel identity blocks copied in EL1-only. Allocated
/// frames are recorded in `frames` so the owner can reap them.
pub(crate) fn new_user_address_space(frames: &mut Vec<usize>) -> Option<usize> {
    let l1 = alloc_zeroed_frame()?;
    frames.push(l1);
    unsafe {
        let kernel_l1 = &raw const L1_TABLE.0;
        let t1 = l1 as *mut u64;
        write_volatile(t1.add(0), (*kernel_l1)[0]);
        write_volatile(t1.add(1), (*kernel_l1)[1]);
        asm!("dsb sy");
    }
    Some(l1)
}

/// Ensure a 4K EL0 page is mapped at `va` in the space rooted at
/// `l1`, allocating zeroed frames (tables + page, recorded in
/// `frames`) as needed. If the page already exists (ELF segments
/// sharing a page), permissions merge — except W^X always wins:
/// a page that becomes writable loses execute. Returns
/// (frame PA, newly_mapped).
pub(crate) fn ensure_user_page(
    l1: usize,
    va: u64,
    writable: bool,
    executable: bool,
    frames: &mut Vec<usize>,
) -> Option<(usize, bool)> {
    if va < USER_BASE as u64 || va >= (1u64 << 39) {
        return None; // below USER_BASE is the kernel identity map
    }
    unsafe {
        // Walk/create L2, then L3.
        let t1 = l1 as *mut u64;
        let i1 = ((va >> 30) & 0x1ff) as usize;
        let mut d1 = read_volatile(t1.add(i1));
        if d1 & DESC_VALID == 0 {
            let l2 = alloc_zeroed_frame()?;
            frames.push(l2);
            d1 = (l2 as u64) | DESC_VALID | DESC_TABLE;
            write_volatile(t1.add(i1), d1);
        }
        if d1 & DESC_TABLE == 0 {
            return None; // block mapping in the way (kernel region)
        }
        let t2 = (d1 & 0x0000_ffff_ffff_f000) as *mut u64;
        let i2 = ((va >> 21) & 0x1ff) as usize;
        let mut d2 = read_volatile(t2.add(i2));
        if d2 & DESC_VALID == 0 {
            let l3 = alloc_zeroed_frame()?;
            frames.push(l3);
            d2 = (l3 as u64) | DESC_VALID | DESC_TABLE;
            write_volatile(t2.add(i2), d2);
        }
        if d2 & DESC_TABLE == 0 {
            return None;
        }
        let t3 = (d2 & 0x0000_ffff_ffff_f000) as *mut u64;
        let i3 = ((va >> 12) & 0x1ff) as usize;
        let d3 = read_volatile(t3.add(i3));
        if d3 & DESC_VALID != 0 {
            let pa = (d3 & 0x0000_ffff_ffff_f000) as usize;
            let was_writable = (d3 >> 6) & 0b11 == 0b01;
            let was_exec = d3 & DESC_UXN == 0;
            let w = was_writable || writable;
            let x = (was_exec || executable) && !w;
            let ap = if w { DESC_AP_EL0_RW } else { DESC_AP_EL0_RO };
            write_volatile(t3.add(i3), user_page_desc(pa as u64, ap, x));
            asm!("dsb sy");
            return Some((pa, false));
        }
        let pa = alloc_zeroed_frame()?;
        frames.push(pa);
        let ap = if writable {
            DESC_AP_EL0_RW
        } else {
            DESC_AP_EL0_RO
        };
        let x = executable && !writable;
        write_volatile(t3.add(i3), user_page_desc(pa as u64, ap, x));
        asm!("dsb sy");
        Some((pa, true))
    }
}

/// Remove the 4K mapping at `va`; returns its frame PA (the caller
/// frees it / drops it from its frame list). TLB flush is the
/// caller's job (`flush_tlb`), once per batch.
pub(crate) fn unmap_user_page(l1: usize, va: u64) -> Option<usize> {
    if va < USER_BASE as u64 {
        return None;
    }
    unsafe {
        let d1 = read_volatile((l1 as *mut u64).add(((va >> 30) & 0x1ff) as usize));
        if d1 & DESC_VALID == 0 || d1 & DESC_TABLE == 0 {
            return None;
        }
        let t2 = (d1 & 0x0000_ffff_ffff_f000) as *mut u64;
        let d2 = read_volatile(t2.add(((va >> 21) & 0x1ff) as usize));
        if d2 & DESC_VALID == 0 || d2 & DESC_TABLE == 0 {
            return None;
        }
        let t3 = (d2 & 0x0000_ffff_ffff_f000) as *mut u64;
        let i3 = ((va >> 12) & 0x1ff) as usize;
        let d3 = read_volatile(t3.add(i3));
        if d3 & DESC_VALID == 0 {
            return None;
        }
        write_volatile(t3.add(i3), 0);
        asm!("dsb sy");
        Some((d3 & 0x0000_ffff_ffff_f000) as usize)
    }
}

/// Change permissions of an already-mapped user page (mprotect).
pub(crate) fn set_user_page_perms(l1: usize, va: u64, writable: bool, executable: bool) -> bool {
    match user_translate(l1 as u64, va) {
        Some(p) => {
            // Rewriting via ensure would merge (never drop write);
            // write the descriptor directly instead.
            unsafe {
                let d1 = read_volatile((l1 as *mut u64).add(((va >> 30) & 0x1ff) as usize));
                let t2 = (d1 & 0x0000_ffff_ffff_f000) as *mut u64;
                let d2 = read_volatile(t2.add(((va >> 21) & 0x1ff) as usize));
                if d2 & DESC_TABLE == 0 {
                    return false;
                }
                let t3 = (d2 & 0x0000_ffff_ffff_f000) as *mut u64;
                let ap = if writable {
                    DESC_AP_EL0_RW
                } else {
                    DESC_AP_EL0_RO
                };
                write_volatile(
                    t3.add(((va >> 12) & 0x1ff) as usize),
                    user_page_desc(p.pa as u64, ap, executable && !writable),
                );
                asm!("dsb sy");
            }
            true
        }
        None => false,
    }
}

pub(crate) fn flush_tlb() {
    unsafe {
        asm!("dsb sy");
        asm!("tlbi vmalle1is");
        asm!("dsb sy");
        asm!("isb");
    }
}

/// Clean D-cache / invalidate I-cache for one frame about to be
/// executed from EL0 (same dance as the m10 code page).
pub(crate) fn cache_clean_exec_page(pa: usize) {
    unsafe {
        let mut p = pa & !63;
        while p < pa + PAGE_SIZE {
            asm!("dc cvau, {}", in(reg) p);
            asm!("ic ivau, {}", in(reg) p);
            p += 64;
        }
        asm!("dsb sy");
        asm!("isb");
    }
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
    // Milestone 18: Linux-profile processes speak Linux syscall
    // numbers; everyone else speaks the native Parsa ABI below.
    if current_profile() == PROFILE_LINUX {
        return crate::elf::handle_linux_syscall(frame);
    }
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
                // Copy out through the page-table walk (m18), then
                // UART out. len <= 256 checked above.
                let mut buf = [0u8; 256];
                if !copy_from_user(&mut buf[..len as usize], ptr) {
                    set_ret((-14i64) as u64); // -EFAULT
                } else {
                    let uart = Uart;
                    for &b in &buf[..len as usize] {
                        if b == b'\n' {
                            uart.putc(b'\r');
                        }
                        uart.putc(b);
                    }
                    set_ret(len);
                }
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

