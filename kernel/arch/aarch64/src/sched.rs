//! ParsaOS kernel module: sched (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Scheduler — milestone 9: timer-driven preemptive round-robin.
//
// Design:
// - Kernel tasks only, all at EL1h on SP_EL1, single core. The boot
//   context becomes task 0 ("idle"): kernel_main's wfi/poll loop.
//   Three worker tasks A/B/C are spawned before IRQs are unmasked.
// - Preemption: the 100 Hz timer IRQ expires a 100 ms quantum
//   (QUANTUM_TICKS). irq_handler then asks schedule() for the next
//   task; the IRQ stub resumes from the returned exception frame.
//   A task's whole context is that frame (x0-x30, ELR, SPSR,
//   q0-q31, FPCR/FPSR) sitting on its own stack — saving a task is
//   remembering its frame pointer, restoring is eret-ing from it.
//   Callee-saved registers, x30, sp (frame base + 800) and the
//   interrupted PC/flags (ELR/SPSR) are therefore all preserved.
//   That frame save/restore IS the context switch, and it is
//   assembly (SAVE_REGS/RESTORE_REGS in exceptions.rs) because only
//   asm can build the frame, swap sp and `eret`. There is
//   deliberately no separate callee-saved-only `context_switch()`
//   function: preemption can strike at any instruction, so a
//   cooperative-style switch saving just x19-x28/x30/sp would not
//   preserve the interrupted task. The remaining per-switch asm
//   (SP_EL0/TTBR0 swap) lives in arch_asm.rs.
// - Cooperative yield on top: sched_yield() raises SGI 0 on this CPU;
//   the IRQ handler treats it as an immediate reschedule. Task C
//   yields every 5th iteration; A and B never yield, so their
//   interleaving is purely timer preemption.
// - Stacks: 64 KiB per worker task from the frame allocator
//   (16 frames, contiguous, verified at spawn), plus one guard frame
//   below each stack filled with a magic pattern. Honest limitation:
//   the MMU still identity-maps RAM in 1 GiB blocks, so the guard
//   frame is mapped writable — it is a canary checked on every
//   switch (plus a canary word at the stack bottom), not a hardware
//   guard page. A stack overflow that reaches it is detected and
//   halts with a message instead of silently corrupting the next
//   allocation; real guard pages need page-granular kernel mapping.
//   64 KiB is sized for the IRQ handlers that run on the interrupted
//   task's stack: input handling draws the framebuffer and runs RTL
//   shaping (allocating) from IRQ context.
// - Locking / no-deadlock argument (single core): every shared
//   resource is only ever touched with IRQs masked, so a holder can
//   never be preempted while holding it and no other task or IRQ
//   handler can contend: heap lock (m5, masks IRQs), UART line
//   printing (kprintln!, masks IRQs), framebuffer/GUI state (IRQ
//   mouse handling, shell batch and compositor all mask IRQs),
//   scheduler tables (only touched in IRQ handler / before unmask),
//   input rings (IRQ handler + idle poll with IRQs masked). The
//   price: a quantum can be delayed by the longest IRQ-masked
//   section (a framebuffer redraw), never lost — the timer IRQ
//   stays pending and is taken on unmask.
// - Idle stays in the round-robin (no blocking/sleep states yet):
//   it wakes on any IRQ, polls input as a safety net, and wfi's.
//   Input IRQs are handled immediately on whichever task was
//   interrupted, so keyboard/mouse latency does not wait for idle.

pub(crate) const MAX_TASKS: usize = 9; // idle + A + B + C + shell (m11) + user pid1/pid2 (m10) + Linux ELF (m18) + spare
/// Syscall profile of an EL0 task (m18): native Parsa ABI vs the
/// Linux compatibility profile (elf.rs). Kernel tasks: native.
pub(crate) const PROFILE_NATIVE: u8 = 0;
pub(crate) const PROFILE_LINUX: u8 = 1;
pub(crate) const QUANTUM_TICKS: u64 = 10; // 10 x 10ms = 100ms quantum
pub(crate) const TASK_STACK_FRAMES: usize = 16; // 64 KiB per worker task
pub(crate) const EXCEPTION_FRAME_SIZE: usize = 800; // must match SAVE_REGS asm
pub(crate) const STACK_GUARD_MAGIC: u64 = 0x5041_5253_415f_4755; // "PARSA_GU"

#[derive(Clone, Copy)]
pub(crate) struct Task {
    pub(crate) name: &'static str,
    pub(crate) used: bool,
    /// Saved exception-frame pointer; 0 until first preempted (idle)
    /// or fabricated at spawn (workers).
    pub(crate) saved_sp: u64,
    pub(crate) stack_base: usize, // 0 for idle (boot stack)
    #[allow(dead_code)] // kept for diagnostics; frame is derived at spawn
    pub(crate) stack_top: usize,
    pub(crate) guard_base: usize, // frame below the stack, 0 for idle
    pub(crate) runs: u64,         // times this task was switched in
    pub(crate) pid: u64,          // 0 = kernel task, >0 = EL0 user process (m10)
    pub(crate) sp_el0: u64,       // saved user stack pointer (m10; 0 for kernel)
    pub(crate) ttbr0: u64,        // page-table root for this task (m10)
    pub(crate) profile: u8,       // PROFILE_NATIVE / PROFILE_LINUX (m18)
    pub(crate) tpidr_el0: u64,    // saved TPIDR_EL0 thread pointer (m25 TLS; 0 = none)
}

impl Task {
    const EMPTY: Task = Task {
        name: "",
        used: false,
        saved_sp: 0,
        stack_base: 0,
        stack_top: 0,
        guard_base: 0,
        runs: 0,
        pid: 0,
        sp_el0: 0,
        ttbr0: 0,
        profile: PROFILE_NATIVE,
        tpidr_el0: 0,
    };
}

pub(crate) static mut TASKS: [Task; MAX_TASKS] = [Task::EMPTY; MAX_TASKS];
pub(crate) static mut SCHED_CURRENT: usize = 0;
pub(crate) static mut SCHED_ENABLED: bool = false;
pub(crate) static SCHED_SWITCHES: AtomicU64 = AtomicU64::new(0);
/// Per-worker iteration counters, written by the tasks, read by the
/// tick handler and task C's status-bar draw.
pub(crate) static TASK_COUNTERS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Where a worker task lands if its entry function ever returns
/// (x30 in the fabricated frame). Entries are `fn() -> !`, so this
/// is belt-and-braces: report, then yield forever instead of
/// returning into garbage.
extern "C" fn task_exit() -> ! {
    kprintln!("[sched] task returned from its entry, parking it");
    loop {
        sched_yield();
        arch_asm::wfi();
    }
}

/// Spawn one worker task with a fresh stack and a fabricated
/// exception frame: ELR = entry, SPSR = EL1h with DAIF unmasked
/// (M=0b0101), x30 = task_exit, everything else zero. The first
/// switch to it RESTOREs that frame and erets into the entry with
/// sp = stack_top (16-byte aligned, as AAPCS requires).
pub(crate) fn sched_spawn(name: &'static str, entry: fn() -> !, uart: &mut Uart) -> bool {
    sched_spawn_inner(name, entry as usize as u64, 0b0101, 0, 0, 0, kernel_ttbr0(), PROFILE_NATIVE, 0, uart)
}

/// Shared spawn path. Kernel workers enter at EL1h; user processes
/// (m10) enter at EL0t (SPSR M=0b0000, DAIF unmasked so the timer can
/// preempt them) with x0 = mode argument, SP_EL0 = user stack top,
/// and their own TTBR0. The fabricated frame still lives on a private
/// 64 KiB *kernel* stack: exceptions from EL0 land on SP_EL1, which
/// the eret to EL0 leaves pointing at this stack top, so IRQ/svc/
/// fault frames never touch the user stack.
#[allow(clippy::too_many_arguments)]
pub(crate) fn sched_spawn_inner(
    name: &'static str,
    elr: u64,
    spsr: u64,
    x0_arg: u64,
    pid: u64,
    sp_el0: u64,
    ttbr0: u64,
    profile: u8,
    tpidr_el0: u64,
    uart: &mut Uart,
) -> bool {
    let _ = reap_dead_tasks();
    // Guard frame + stack frames, must come out contiguous.
    let mut guard = 0usize;
    for i in 0..=TASK_STACK_FRAMES {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    guard = pa;
                } else if pa != guard + i * PAGE_SIZE {
                    unsafe {
                        free_stack_frames(guard, i);
                        frame_free(pa);
                    }
                    let _ = writeln!(uart, "  sched: stack frames for {} not contiguous", name);
                    return false;
                }
            }
            None => {
                if guard != 0 {
                    unsafe { free_stack_frames(guard, i) };
                }
                let _ = writeln!(uart, "  sched: out of frames spawning {}", name);
                return false;
            }
        }
    }
    let stack_base = guard + PAGE_SIZE;
    let stack_top = stack_base + TASK_STACK_FRAMES * PAGE_SIZE;
    unsafe {
        // Fill the guard frame and plant the stack-bottom canary.
        for off in (0..PAGE_SIZE).step_by(8) {
            write_volatile((guard + off) as *mut u64, STACK_GUARD_MAGIC);
        }
        write_volatile(stack_base as *mut u64, STACK_GUARD_MAGIC);
        // Fabricate the exception frame at the top of the stack.
        let frame = stack_top - EXCEPTION_FRAME_SIZE;
        for off in (0..EXCEPTION_FRAME_SIZE).step_by(8) {
            write_volatile((frame + off) as *mut u64, 0);
        }
        write_volatile((frame + 0) as *mut u64, x0_arg); // x0 argument
        write_volatile((frame + 240) as *mut u64, task_exit as *const () as usize as u64); // x30
        write_volatile((frame + 248) as *mut u64, elr); // ELR_EL1
        write_volatile((frame + 256) as *mut u64, spsr); // SPSR_EL1

        let tasks = &raw mut TASKS;
        for slot in (*tasks).iter_mut() {
            if !slot.used {
                *slot = Task {
                    name,
                    used: true,
                    saved_sp: frame as u64,
                    stack_base,
                    stack_top,
                    guard_base: guard,
                    runs: 0,
                    pid,
                    sp_el0,
                    ttbr0,
                    profile,
                    tpidr_el0,
                };
                let _ = writeln!(
                    uart,
                    "  sched: task {} stack {:#x}..{:#x} ({} KiB, guard frame {:#x})",
                    name,
                    stack_base,
                    stack_top,
                    TASK_STACK_FRAMES * PAGE_SIZE / 1024,
                    guard
                );
                return true;
            }
        }
    }
    unsafe { free_stack_frames(guard, TASK_STACK_FRAMES + 1) };
    let _ = writeln!(uart, "  sched: task table full spawning {}", name);
    false
}

/// Free the guard + stack frames of a dead task. Call only from a
/// context that is not running on that stack (shell/reap path).
unsafe fn free_stack_frames(guard_base: usize, count: usize) {
    for i in 0..count {
        frame_free(guard_base + i * PAGE_SIZE);
    }
}

/// Reclaim task stacks of terminated tasks. sched_terminate_current
/// and sched_kill_pid only clear `used` (the dying task is still on
/// its own stack at that moment); the shell's reap path or the next
/// spawn calls this to return those 17 frames to the allocator so
/// repeated Linux ELF runs don't leak kernel stacks or fragment the
/// physical frame bitmap.
pub(crate) fn reap_dead_tasks() -> usize {
    unsafe {
        let tasks = &raw mut TASKS;
        let cur = SCHED_CURRENT;
        let mut n = 0;
        for i in 0..MAX_TASKS {
            if i == cur {
                continue;
            }
            let t = &mut (*tasks)[i];
            if !t.used && t.guard_base != 0 {
                free_stack_frames(t.guard_base, TASK_STACK_FRAMES + 1);
                *t = Task::EMPTY;
                n += 1;
            }
        }
        n
    }
}

/// Register the boot context as the idle task and spawn A/B/C.
/// Called with IRQs still masked, after heap + input + timer init.
pub(crate) fn sched_init(uart: &mut Uart) {
    unsafe {
        let tasks = &raw mut TASKS;
        (*tasks)[0] = Task {
            name: "idle",
            used: true,
            saved_sp: 0, // filled in at its first preemption
            stack_base: 0,
            stack_top: 0,
            guard_base: 0,
            runs: 1,
            pid: 0,
            sp_el0: 0,
            ttbr0: kernel_ttbr0(),
            profile: PROFILE_NATIVE,
            tpidr_el0: 0,
        };
        SCHED_CURRENT = 0;
    }
    let ok = sched_spawn("A", task_a, uart)
        & sched_spawn("B", task_b, uart)
        & sched_spawn("C", task_c, uart)
        & sched_spawn("shell", shell_task, uart);
    unsafe { SCHED_ENABLED = ok };
    let _ = writeln!(
        uart,
        "  sched: preemptive round-robin, {} kernel tasks (+2 user, m10), {}ms quantum ({}Hz timer), yield via SGI {}",
        5,
        QUANTUM_TICKS * 1000 / TIMER_HZ,
        TIMER_HZ,
        YIELD_INTID
    );
}

/// Pick the next task round-robin and return its saved frame.
/// Runs only in IRQ context (IRQs masked), so the tables need no
/// lock. `frame_sp` is the interrupted task's frame; it is stored
/// in its TCB before switching away.
pub(crate) fn schedule(frame_sp: u64) -> u64 {
    unsafe {
        if !SCHED_ENABLED {
            return frame_sp;
        }
        let tasks = &raw mut TASKS;
        // Stack canaries: guard frame edges + stack-bottom word.
        for t in (*tasks).iter() {
            if t.used && t.guard_base != 0 {
                let intact = read_volatile(t.guard_base as *const u64) == STACK_GUARD_MAGIC
                    && read_volatile((t.guard_base + PAGE_SIZE - 8) as *const u64)
                        == STACK_GUARD_MAGIC
                    && read_volatile(t.stack_base as *const u64) == STACK_GUARD_MAGIC;
                if !intact {
                    let mut uart = Uart;
                    let _ = writeln!(
                        uart,
                        "[sched] stack guard corrupted for task {}, halting",
                        t.name
                    );
                    loop {
                        arch_asm::wfe();
                    }
                }
            }
        }
        let cur = SCHED_CURRENT;
        let mut next = cur;
        for i in 1..=MAX_TASKS {
            let idx = (cur + i) % MAX_TASKS;
            if (*tasks)[idx].used {
                next = idx;
                break;
            }
        }
        if next == cur {
            return frame_sp;
        }
        (*tasks)[cur].saved_sp = frame_sp;
        switch_el0_context(cur, next);
        (*tasks)[next].runs += 1;
        SCHED_CURRENT = next;
        SCHED_SWITCHES.fetch_add(1, Ordering::Relaxed);
        (*tasks)[next].saved_sp
    }
}

/// Swap the per-task EL0 context on a switch (m10): save the outgoing
/// task's SP_EL0, install the incoming task's SP_EL0 and TTBR0.
/// Kernel tasks have sp_el0=0 and the kernel table, so switching
/// user->kernel also drops the user mappings before kernel code runs
/// in task context; switching kernel->user installs that process's
/// table before the eret to EL0. No ASIDs yet, so a TTBR0 change
/// flushes the whole TLB. Safe at this point because both tables
/// identity-map the kernel (AP=00 blocks): the IRQ/sync handler code
/// and stacks stay mapped across the swap. IRQs are masked here.
pub(crate) unsafe fn switch_el0_context(cur: usize, next: usize) {
    // The register/TLB instructions themselves (and why they must
    // stay in that order) are documented in arch_asm.rs.
    let tasks = &raw mut TASKS;
    (*tasks)[cur].sp_el0 = arch_asm::read_sp_el0();
    arch_asm::write_sp_el0((*tasks)[next].sp_el0);
    // TPIDR_EL0 is EL0-visible thread state (m25 TLS): swap it with
    // SP_EL0 so a Linux process keeps its thread pointer across
    // preemption and never leaks it into another task.
    (*tasks)[cur].tpidr_el0 = arch_asm::read_tpidr_el0();
    arch_asm::write_tpidr_el0((*tasks)[next].tpidr_el0);
    if (*tasks)[next].ttbr0 != (*tasks)[cur].ttbr0 {
        arch_asm::switch_ttbr0((*tasks)[next].ttbr0);
    }
}

/// Terminate the current task (user exit syscall or EL0 fault, m10)
/// and return the next task's frame to resume. The dead slot is
/// marked unused so round-robin skips it forever; its frames/tables
/// are leaked for now (no reaping yet — two processes, documented).
/// Idle is always used, so there is always a next task.
pub(crate) fn sched_terminate_current() -> u64 {
    unsafe {
        let tasks = &raw mut TASKS;
        let cur = SCHED_CURRENT;
        (*tasks)[cur].used = false;
        let mut next = 0usize; // idle fallback
        for i in 1..=MAX_TASKS {
            let idx = (cur + i) % MAX_TASKS;
            if (*tasks)[idx].used {
                next = idx;
                break;
            }
        }
        switch_el0_context(cur, next);
        (*tasks)[next].runs += 1;
        SCHED_CURRENT = next;
        SCHED_SWITCHES.fetch_add(1, Ordering::Relaxed);
        (*tasks)[next].saved_sp
    }
}

/// Cooperative yield: raise SGI 0 on this CPU; the IRQ handler
/// reschedules immediately. Call with IRQs unmasked (with them
/// masked the SGI simply stays pending until unmask).
pub(crate) fn sched_yield() {
    // SGIR: TargetListFilter=0 (use list), CPUTargetList=1 (CPU0),
    // SGIINTID=YIELD_INTID.
    unsafe { mmio_write(GICD_SGIR, (1 << 16) | YIELD_INTID) };
}

pub(crate) fn sched_current_name() -> &'static str {
    unsafe {
        let tasks = &raw const TASKS;
        (*tasks)[SCHED_CURRENT].name
    }
}

/// Worker body shared by A/B/C. `counter`, `checksum` and `work` are
/// locals on the task's own stack: their monotonic growth across
/// interleaved lines is the visible proof that each task's stack and
/// registers survive preemption. The busy loop runs to a wall-clock
/// deadline longer than one quantum and never yields (except C,
/// every 5th round), so A/B can only interleave if the timer really
/// preempts them mid-loop.
pub(crate) fn task_body(id: usize, name: &str, busy_ms: u64) -> ! {
    let mut counter: u64 = 0;
    let mut checksum: u64 = 0x9e37_79b9_7f4a_7c15 ^ (id as u64 + 1);
    let mut work: u64 = 0;
    loop {
        counter += 1;
        TASK_COUNTERS[id].store(counter, Ordering::Relaxed);
        if id == 2 {
            // Repaint the desktop if tick/mouse/shell marked it
            // dirty (the topbar carries the sched counters that
            // the old status-bar readout showed).
            gui::render_if_dirty();
        }
        kprintln!(
            "[task {}] counter={} work={} checksum={:#018x} sched_tick={}",
            name,
            counter,
            work,
            checksum,
            SCHED_TICKS.load(Ordering::Relaxed)
        );
        let freq = TIMER_FREQ.load(Ordering::Relaxed);
        let deadline = cntvct() + freq * busy_ms / 1000;
        while cntvct() < deadline {
            checksum = checksum
                .wrapping_mul(6364136223846793005)
                .wrapping_add(counter ^ work);
            work += 1;
            core::hint::black_box(checksum);
        }
        if id == 2 && counter % 5 == 0 {
            kprintln!("[task C] yielding cooperatively (counter={})", counter);
            sched_yield();
        }
    }
}

pub(crate) fn task_a() -> ! {
    task_body(0, "A", 170)
}

pub(crate) fn task_b() -> ! {
    task_body(1, "B", 210)
}

pub(crate) fn task_c() -> ! {
    task_body(2, "C", 250)
}


/// Syscall profile of the current task (m18 dispatch in user.rs).
pub(crate) fn current_profile() -> u8 {
    unsafe {
        let tasks = &raw const TASKS;
        (*tasks)[SCHED_CURRENT].profile
    }
}

/// Retire a non-current task by pid (m18 shell timeout kill). The
/// caller runs with IRQs masked, so the victim cannot be running;
/// its slot is simply skipped by round-robin from now on.
pub(crate) fn sched_kill_pid(pid: u64) -> bool {
    unsafe {
        let tasks = &raw mut TASKS;
        for (i, t) in (*tasks).iter_mut().enumerate() {
            if t.used && t.pid == pid && i != SCHED_CURRENT {
                t.used = false;
                return true;
            }
        }
        false
    }
}
