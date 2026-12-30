//! Linux ELF loader + dynamic linker + syscall translation — the
//! Linux compatibility profile (docs/COMPAT.md roadmap step 2;
//! static loader milestone 18, dynamic linking milestone 25).
//!
//! Loader: ELF64 little-endian aarch64, ET_EXEC or ET_DYN
//! (PIE / static-pie / shared library). Program headers are parsed,
//! each PT_LOAD is mapped into a fresh EL0 address space (user.rs
//! page-table primitives) with per-segment permissions — RX code,
//! RO data, RW data/BSS (zero-filled tail), W^X always enforced.
//! ET_EXEC segments must live at/above USER_BASE (0x8000_0000):
//! below that is the kernel identity map (MMIO + RAM blocks,
//! AP=00), so a classic 0x400000-linked ET_EXEC cannot be mapped
//! without unmapping the kernel from the process; ET_DYN is loaded
//! at a bias instead (main program at USER_BASE, libraries in the
//! library region below).
//!
//! Dynamic linking (m25): the kernel acts as the dynamic linker —
//! there is no shipped ld-linux/musl/glibc interpreter, and the
//! PT_INTERP path is recorded but not executed. DT_NEEDED libraries
//! are found in ramfs (DT_RUNPATH/DT_RPATH with $ORIGIN, then the
//! program's directory, /lib, /usr/lib and the aarch64-linux-gnu
//! multiarch dirs), loaded transitively (breadth-first, deduplicated
//! by SONAME), each at its own bias. PT_DYNAMIC is parsed
//! (DT_SYMTAB/STRTAB, DT_HASH/DT_GNU_HASH for the symbol count,
//! DT_RELA + DT_JMPREL, DT_RELR), symbols resolve across the whole
//! loaded set in load order (main program first, so interposition
//! works), and relocations are applied eagerly (BIND_NOW semantics,
//! no lazy PLT): R_AARCH64_RELATIVE, ABS64, GLOB_DAT, JUMP_SLOT,
//! COPY, IRELATIVE and the TLS family TPREL64 / DTPREL64 /
//! DTPMOD64 / TLSDESC. PT_GNU_RELRO pages become read-only after
//! relocation. Constructors (DT_INIT / DT_INIT_ARRAY, plus the main
//! program's DT_PREINIT_ARRAY) and IFUNC resolvers run from a small
//! generated EL0 trampoline before the entry point; x0 at entry is
//! a no-op rtld_fini stub, as glibc's _start expects. A synthetic
//! __tls_get_addr and TLSDESC resolver live in a generated stub
//! page (AT_BASE points at it: it is our "interpreter"). What this
//! is not: a real ld.so — no symbol versioning checks, no lazy
//! binding, no dlopen, no TLS surplus for dlopen'd modules, no
//! audit/debug (r_debug) protocol beyond a zeroed DT_DEBUG slot,
//! and a program that needs libc still needs a libc shipped in
//! ramfs for its DT_NEEDED to resolve against.
//!
//! TLS: AArch64 variant I. TPIDR_EL0 (per-task, saved/restored by
//! the scheduler) points at a 16-byte TCB (first word = TP itself),
//! followed by each object's PT_TLS block in load order, aligned
//! per PT_TLS. That matches the local-exec offsets the linker
//! bakes into the main program (first TLS variable at TP+16).
//!
//! Address-space layout for a Linux process:
//!   0x8000_0000.. main image (PT_LOADs), then the brk heap (<=16 MiB)
//!   0x9000_0000.. shared libraries, TLS block, loader stub/trampoline
//!   0xA000_0000.. anonymous mmap arena (bump allocator)
//!   0xB000_0000   stack top, 16 pages down, guard hole below
//! The initial stack carries argc/argv/envp/auxv exactly as Linux
//! lays it out (AT_PHDR/AT_PHENT/AT_PHNUM/AT_PAGESZ/AT_BASE/
//! AT_ENTRY/AT_RANDOM/AT_EXECFN/...), so a libc _start would be
//! at home.
//!
//! Syscalls: svc with the Linux aarch64 number in x8, dispatched
//! here when the current task's profile is PROFILE_LINUX (sched.rs).
//! Implemented: read/write (stdout/stderr -> UART + terminal buffer,
//! stdin EOF, ramfs files, pipes), openat (ramfs read/write/create/
//! trunc/append/directory), close, fstat/newfstatat/faccessat,
//! lseek, getdents64, mkdirat/unlinkat/renameat, ftruncate, dup/dup3,
//! fcntl (F_DUPFD/F_GETFD/F_SETFD/F_GETFL/F_SETFL), pipe2, ioctl
//! (-ENOTTY), brk, mmap/munmap/mprotect (anonymous, W^X), madvise
//! (no-op), uname, getpid/gettid/getuid/..., sched_yield,
//! clock_gettime, nanosleep/clock_nanosleep, getrandom,
//! set_tid_address, rt_sigaction/rt_sigprocmask (accepted, no signals
//! yet), prlimit64, getcwd, readv/writev, exit/exit_group. Anything
//! else (fork/clone/execve/wait4 included) returns -ENOSYS and is
//! logged once per number, so the next syscall to implement is always
//! visible in the serial log.
//!
//! One Linux process at a time: the shell `run` command spawns it
//! and waits (draining its output into the terminal), so the
//! process state is a single global. That keeps fd/brk/mmap state
//! simple; concurrent Linux processes (and therefore fork/wait)
//! need per-task state, a later milestone. All entry points run
//! with IRQs masked (svc/fault context, or the shell's masked
//! batch), the kernel-wide serialization protocol.

use crate::*;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::dynlink::{
    apply_relocations, base_of, collect_init_array, dir_of, find_library, load_imm64,
    parse_object, ElfObject,
};

pub(crate) const LINUX_STACK_TOP: u64 = 0xb000_0000;
pub(crate) const LINUX_STACK_PAGES: u64 = 16; // 64 KiB
pub(crate) const LINUX_MMAP_BASE: u64 = 0xa000_0000;
pub(crate) const LINUX_MMAP_LIMIT: u64 = 0xa800_0000; // 128 MiB arena
pub(crate) const LINUX_LIB_BASE: u64 = 0x9000_0000;
pub(crate) const LINUX_LIB_LIMIT: u64 = 0x9800_0000; // 128 MiB: libs+TLS+stubs
pub(crate) const LINUX_BRK_MAX: u64 = 16 * 1024 * 1024;
pub(crate) const LINUX_OUTPUT_CAP: usize = 256 * 1024;
const MAX_OBJECTS: usize = 32; // main program + shared libraries
const TLS_TCB_SIZE: u64 = 16; // AArch64 variant I: TCB before TLS blocks

// Linux errno values (returned negated, as Linux does).
const EPERM: i64 = -1;
const ENOENT: i64 = -2;
const EBADF: i64 = -9;
const ENOMEM: i64 = -12;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const ENOTTY: i64 = -25;
const EMFILE: i64 = -24;
const ESPIPE: i64 = -29;
const ENOSYS: i64 = -38;
const ENODEV: i64 = -19;
const EEXIST: i64 = -17;
const ENOTDIR: i64 = -20;
const EISDIR: i64 = -21;
const ENOTEMPTY: i64 = -39;

#[derive(Clone)]
struct OpenFile {
    path: String,
    pos: usize,
    kind: u8, // 0 = read-only file, 1 = writable file, 2 = directory, 3 = pipe read, 4 = pipe write
    pipe: usize,
    append: bool,
}

struct Pipe {
    data: Vec<u8>,
}

const FD_FILE_RO: u8 = 0;
const FD_FILE_RW: u8 = 1;
const FD_DIR: u8 = 2;
const FD_PIPE_RD: u8 = 3;
const FD_PIPE_WR: u8 = 4;
const AT_FDCWD: u64 = (-100i64) as u64;
const AT_REMOVEDIR: u64 = 0x200;
const AT_EMPTY_PATH: u64 = 0x1000;

struct LinuxProc {
    pid: u64,
    l1: usize,
    /// Every frame this process owns (tables, segments, stack,
    /// brk/mmap pages); freed by reap() after exit — unlike the
    /// m10 demo processes, ELF processes do not leak.
    frames: Vec<usize>,
    mappings: Vec<(u64, u64)>, // anonymous mmap (va, len)
    brk_base: u64,
    brk: u64,
    mmap_next: u64,
    done: bool,
    exit_code: i64,
    killed: bool, // EL0 fault or shell timeout, not exit_group
    output: Vec<u8>,
    stdin: Vec<u8>,
    stdin_pos: usize,
    fds: Vec<Option<OpenFile>>, // index = fd - 3
    pipes: Vec<Pipe>,
    enosys_logged: Vec<u64>,
    rng: u64,
}

static mut LINUX: Option<LinuxProc> = None;
static mut NEXT_LINUX_PID: u64 = 100;

fn proc() -> Option<&'static mut LinuxProc> {
    unsafe { (*(&raw mut LINUX)).as_mut() }
}

pub(crate) fn align_down(v: u64, a: u64) -> u64 {
    v & !(a - 1)
}
pub(crate) fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

pub(crate) fn rd16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
}
pub(crate) fn rd32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
pub(crate) fn rd64(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off + 8).map(|s| {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    })
}

/// Write bytes into an address space that is not current (loader
/// filling segments/stack/relocations), via frame identity PAs.
pub(crate) fn write_as(l1: usize, va: u64, bytes: &[u8]) -> bool {
    let mut done = 0usize;
    while done < bytes.len() {
        let cur = va + done as u64;
        let page = match user_translate(l1 as u64, cur) {
            Some(p) => p,
            None => return false,
        };
        let off = (cur as usize) & (PAGE_SIZE - 1);
        let n = core::cmp::min(PAGE_SIZE - off, bytes.len() - done);
        unsafe {
            core::ptr::copy_nonoverlapping(
                bytes.as_ptr().add(done),
                (page.pa + off) as *mut u8,
                n,
            );
        }
        done += n;
    }
    true
}

/// Read bytes back out of a not-current address space (COPY
/// relocations, relocated .init_array entries).
pub(crate) fn read_as(l1: usize, va: u64, buf: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < buf.len() {
        let cur = va + done as u64;
        let page = match user_translate(l1 as u64, cur) {
            Some(p) => p,
            None => return false,
        };
        let off = (cur as usize) & (PAGE_SIZE - 1);
        let n = core::cmp::min(PAGE_SIZE - off, buf.len() - done);
        unsafe {
            core::ptr::copy_nonoverlapping(
                (page.pa + off) as *const u8,
                buf.as_mut_ptr().add(done),
                n,
            );
        }
        done += n;
    }
    true
}

/// Load `bytes` as a Linux process and spawn it as an EL0 task.
/// `argv[0]` is `path`; `args` follow. Returns (pid, description).
/// Caller (shell) runs with IRQs masked and then waits via
/// take_output_lines/is_done/reap. Dynamically linked programs
/// (PT_INTERP / DT_NEEDED) are linked by the kernel itself: see
/// the module docs.
pub(crate) fn spawn(
    bytes: &[u8],
    path: &str,
    args: &[String],
) -> Result<(u64, String), String> {
    if proc().is_some() {
        return Err("a Linux process is already running".to_string());
    }
    let mut main = parse_object(bytes.to_vec(), path)
        .map_err(|e| strip_path_prefix(e, path))?;
    main.bias = if main.e_type == 3 {
        USER_BASE as u64 // ET_DYN / PIE: relocate to USER_BASE
    } else {
        0 // ET_EXEC: absolute vaddrs
    };
    let app_dir = dir_of(path);
    let mut objects: Vec<ElfObject> = alloc::vec![main];
    // Breadth-first DT_NEEDED closure, deduplicated by SONAME /
    // file name, each library assigned the next library-region bias.
    let mut lib_cursor = LINUX_LIB_BASE;
    let mut queue: Vec<usize> = alloc::vec![0];
    while let Some(idx) = queue.first().copied() {
        queue.remove(0);
        let needed: Vec<String> = objects[idx]
            .dyn_info
            .as_ref()
            .map(|d| d.needed.clone())
            .unwrap_or_default();
        for name in needed {
            let already = objects.iter().any(|o| {
                o.dyn_info
                    .as_ref()
                    .and_then(|d| d.soname.as_deref())
                    == Some(name.as_str())
                    || base_of(&o.path) == name
                    || o.path == name
            });
            if already {
                continue;
            }
            if objects.len() >= MAX_OBJECTS {
                return Err(format!("too many shared libraries (>{})", MAX_OBJECTS));
            }
            let (lib_path, lib_bytes) = find_library(&name, &objects[idx], &app_dir)?;
            let mut lib = parse_object(lib_bytes, &lib_path)?;
            if lib.e_type != 3 {
                return Err(format!(
                    "{}: shared library {} is not ET_DYN",
                    path, lib_path
                ));
            }
            let (lo, hi) = lib.span();
            let span = align_up(hi - align_down(lo, PAGE_SIZE as u64), PAGE_SIZE as u64);
            if lib_cursor + span > LINUX_LIB_LIMIT {
                return Err(format!(
                    "shared libraries exceed the {} MiB library region",
                    (LINUX_LIB_LIMIT - LINUX_LIB_BASE) / (1024 * 1024)
                ));
            }
            lib.bias = lib_cursor - align_down(lo, PAGE_SIZE as u64);
            lib_cursor = align_up(lib_cursor + span, 0x1_0000);
            kprintln!(
                "[linux] dynamic: {} at {:#x} (from {}, needed by {})",
                name,
                lib.bias,
                lib_path,
                objects[idx].path
            );
            objects.push(lib);
            queue.push(objects.len() - 1);
        }
    }

    let mut frames: Vec<usize> = Vec::new();
    let result = load_and_spawn(&mut objects, path, args, lib_cursor, &mut frames)
        .map_err(|e| strip_path_prefix(e, path));
    if result.is_err() {
        for pa in frames {
            frame_free(pa);
        }
        flush_tlb();
    }
    result
}

/// Loader errors name the object they came from; for the main
/// program the shell already prints the path, so drop the dup.
fn strip_path_prefix(e: String, path: &str) -> String {
    let prefix = format!("{}: ", path);
    match e.strip_prefix(&prefix) {
        Some(rest) => rest.to_string(),
        None => e,
    }
}

fn load_and_spawn(
    objects: &mut [ElfObject],
    path: &str,
    args: &[String],
    mut lib_cursor: u64,
    frames: &mut Vec<usize>,
) -> Result<(u64, String), String> {
    let l1 = new_user_address_space(frames).ok_or("out of frames (page tables)")?;
    let dynamic = objects.len() > 1 || objects[0].interp.is_some();
    let mut exec_pages: Vec<usize> = Vec::new();
    let mut image_end: u64 = 0; // main program only: brk base

    // ---- Map every object's PT_LOADs ----
    for (oi, obj) in objects.iter().enumerate() {
        for seg in &obj.loads {
            let start = obj
                .bias
                .checked_add(seg.vaddr)
                .ok_or("segment vaddr overflow")?;
            let end = start
                .checked_add(seg.memsz)
                .ok_or("segment size overflow")?;
            if start < USER_BASE as u64 {
                return Err(format!(
                    "{}: segment at {:#x} overlaps the kernel identity map; relink as PIE or above {:#x}",
                    obj.path, start, USER_BASE
                ));
            }
            let limit = if oi == 0 { LINUX_LIB_BASE } else { LINUX_LIB_LIMIT };
            if end > limit {
                return Err(format!(
                    "{}: image too large / overlaps the next region",
                    obj.path
                ));
            }
            let writable = seg.flags & 2 != 0;
            let executable = seg.flags & 1 != 0;
            // Map every page of [start, end); frames are zeroed, so
            // the memsz > filesz tail (BSS) is already correct.
            let mut va = align_down(start, PAGE_SIZE as u64);
            while va < end {
                let (pa, _) = ensure_user_page(l1, va, writable, executable, frames)
                    .ok_or("out of frames (segment)")?;
                if executable && !exec_pages.contains(&pa) {
                    exec_pages.push(pa);
                }
                va += PAGE_SIZE as u64;
            }
            let file_bytes =
                &obj.bytes[seg.offset as usize..(seg.offset + seg.filesz) as usize];
            if !file_bytes.is_empty() && !write_as(l1, start, file_bytes) {
                return Err("segment copy failed".to_string());
            }
            if oi == 0 {
                image_end = image_end.max(end);
            }
        }
    }

    // ---- Static TLS block (AArch64 variant I) ----
    // TP -> 16-byte TCB, then each object's PT_TLS block in load
    // order. Module ids follow the same order (main = 1 when it
    // has TLS), matching what DTPMOD relocations expect.
    let mut tls_cursor = TLS_TCB_SIZE;
    let mut module = 0u64;
    for obj in objects.iter_mut() {
        if let Some(tls) = &obj.tls {
            let align = tls.align.clamp(1, PAGE_SIZE as u64);
            if !align.is_power_of_two() {
                return Err(format!("{}: bad PT_TLS alignment {}", obj.path, align));
            }
            module += 1;
            obj.tls_module = module;
            tls_cursor = align_up(tls_cursor, align);
            obj.tls_offset = tls_cursor;
            tls_cursor += tls.memsz;
        }
    }
    let tls_pages = align_up(tls_cursor, PAGE_SIZE as u64);
    if lib_cursor + tls_pages + PAGE_SIZE as u64 > LINUX_LIB_LIMIT {
        return Err("TLS block exceeds the library region".to_string());
    }
    let tp = lib_cursor;
    {
        let mut va = tp;
        while va < tp + tls_pages {
            ensure_user_page(l1, va, true, false, frames).ok_or("out of frames (TLS)")?;
            va += PAGE_SIZE as u64;
        }
        lib_cursor += tls_pages;
        // TCB first word points at itself (glibc/musl convention).
        write_as(l1, tp, &tp.to_le_bytes());
        for obj in objects.iter() {
            if let Some(tls) = &obj.tls {
                let tmpl = &obj.bytes
                    [tls.offset as usize..(tls.offset + tls.filesz) as usize];
                if !tmpl.is_empty() && !write_as(l1, tp + obj.tls_offset, tmpl) {
                    return Err("TLS template copy failed".to_string());
                }
            }
        }
    }

    // ---- Loader stub page (our "interpreter", AT_BASE) ----
    // Hand-assembled EL0 helpers, encodings verified against clang:
    //   +0x00 __tls_get_addr: x0 -> {module, offset}; returns
    //         TP + module_table[module] + offset (table at +0x100)
    //   +0x20 TLSDESC resolver: returns the descriptor's second
    //         word (the TP offset we stored there)
    //   +0x28 rtld_fini stub: plain ret (x0 at entry)
    let stub_va = lib_cursor;
    {
        let (pa, _) = ensure_user_page(l1, stub_va, false, true, frames)
            .ok_or("out of frames (loader stub)")?;
        exec_pages.push(pa);
        lib_cursor += PAGE_SIZE as u64;
        let code: [u32; 11] = [
            0xf940_0001, // ldr x1, [x0]            ; module
            0xf940_0402, // ldr x2, [x0, #8]        ; offset
            0x1000_07c3, // adr x3, table (+0x100)
            0xf861_7861, // ldr x1, [x3, x1, lsl #3]
            0xd53b_d040, // mrs x0, TPIDR_EL0
            0x8b01_0000, // add x0, x0, x1
            0x8b02_0000, // add x0, x0, x2
            0xd65f_03c0, // ret
            0xf940_0400, // ldr x0, [x0, #8]        ; tlsdesc resolver
            0xd65f_03c0, // ret
            0xd65f_03c0, // ret                     ; rtld_fini stub
        ];
        let mut page = alloc::vec![0u8; PAGE_SIZE];
        for (i, w) in code.iter().enumerate() {
            page[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        // Module table: index 0 unused (0), then each module's
        // TP offset. Bounded by MAX_OBJECTS entries.
        for obj in objects.iter() {
            if obj.tls_module > 0 {
                let at = 0x100 + obj.tls_module as usize * 8;
                page[at..at + 8].copy_from_slice(&obj.tls_offset.to_le_bytes());
            }
        }
        if !write_as(l1, stub_va, &page) {
            return Err("loader stub write failed".to_string());
        }
    }

    // ---- Relocations, eager binding for every object ----
    let mut ifunc_slots: Vec<(u64, u64)> = Vec::new(); // (slot, resolver)
    for oi in 0..objects.len() {
        apply_relocations(objects, oi, l1, stub_va, &mut ifunc_slots)?;
    }
    // DT_DEBUG / DT_PLTGOT fixups + RELRO hardening.
    for obj in objects.iter() {
        if let Some(d) = obj.dyn_info.as_ref() {
            if d.debug_slot != 0 {
                // Zeroed r_debug at stub+0x180; debuggers are not
                // supported, this just keeps the slot sane.
                write_as(l1, obj.bias + d.debug_slot, &(stub_va + 0x180).to_le_bytes());
            }
            if d.pltgot != 0 {
                // GOT[0] = &_DYNAMIC, GOT[1]/[2] = link_map/resolver
                // for lazy binding; we bind eagerly, so zeroes/ret.
                write_as(l1, obj.bias + d.pltgot, &0u64.to_le_bytes());
                write_as(l1, obj.bias + d.pltgot + 8, &0u64.to_le_bytes());
                write_as(l1, obj.bias + d.pltgot + 16, &(stub_va + 0x28).to_le_bytes());
            }
        }
        if let Some((vaddr, memsz)) = obj.relro {
            // Pages fully inside PT_GNU_RELRO become RO+NX. A page
            // shared with writable data outside the segment (no
            // relro padding) stays writable — correctness first.
            let lo = align_up(obj.bias + vaddr, PAGE_SIZE as u64);
            let hi = align_down(obj.bias + vaddr + memsz, PAGE_SIZE as u64);
            let mut va = lo;
            while va < hi {
                set_user_page_perms(l1, va, false, false);
                va += PAGE_SIZE as u64;
            }
        }
    }
    flush_tlb();

    // ---- Constructors + IFUNC resolvers via a trampoline ----
    let entry = objects[0].bias + objects[0].entry;
    match user_translate(l1 as u64, entry) {
        Some(p) if p.executable => {}
        _ => {
            return Err(format!(
                "entry point {:#x} is not in an executable segment",
                entry
            ))
        }
    }
    let mut inits: Vec<u64> = Vec::new();
    // Main program DT_PREINIT_ARRAY first, then initializers in
    // reverse load order (dependencies before dependents).
    if let Some(d) = objects[0].dyn_info.as_ref() {
        collect_init_array(objects, 0, d.preinit_array, d.preinit_arraysz, l1, &mut inits)?;
    }
    for oi in (0..objects.len()).rev() {
        if let Some(d) = objects[oi].dyn_info.as_ref() {
            if d.init != 0 {
                inits.push(objects[oi].bias + d.init);
            }
            collect_init_array(objects, oi, d.init_array, d.init_arraysz, l1, &mut inits)?;
        }
    }
    let mut entry_pc = entry;
    if !inits.is_empty() || !ifunc_slots.is_empty() {
        let mut words: Vec<u32> = Vec::new();
        // IFUNC: call resolver, store result into the GOT slot.
        for &(slot, resolver) in &ifunc_slots {
            load_imm64(&mut words, 16, resolver);
            words.push(0xd63f_0200); // blr x16
            load_imm64(&mut words, 17, slot);
            words.push(0xf900_0220); // str x0, [x17]
        }
        // Constructors get (argc, argv, envp) like glibc passes.
        for &init in &inits {
            words.push(0xf940_03e0); // ldr x0, [sp]        ; argc
            words.push(0x9100_23e1); // add x1, sp, #8      ; argv
            words.push(0x8b00_0c22); // add x2, x1, x0, lsl #3
            words.push(0x9100_2042); // add x2, x2, #8      ; envp
            load_imm64(&mut words, 16, init);
            words.push(0xd63f_0200); // blr x16
        }
        load_imm64(&mut words, 0, stub_va + 0x28); // rtld_fini stub
        load_imm64(&mut words, 16, entry);
        words.push(0xd61f_0200); // br x16
        let tramp_bytes = words.len() * 4;
        let tramp_pages = align_up(tramp_bytes as u64, PAGE_SIZE as u64);
        if lib_cursor + tramp_pages > LINUX_LIB_LIMIT {
            return Err("loader trampoline exceeds the library region".to_string());
        }
        let tramp_va = lib_cursor;
        let mut va = tramp_va;
        while va < tramp_va + tramp_pages {
            let (pa, _) = ensure_user_page(l1, va, false, true, frames)
                .ok_or("out of frames (trampoline)")?;
            exec_pages.push(pa);
            va += PAGE_SIZE as u64;
        }
        let mut bytes: Vec<u8> = Vec::new();
        for w in &words {
            bytes.extend_from_slice(&w.to_le_bytes());
        }
        if !write_as(l1, tramp_va, &bytes) {
            return Err("trampoline write failed".to_string());
        }
        entry_pc = tramp_va;
    }
    for pa in &exec_pages {
        cache_clean_exec_page(*pa);
    }

    // ---- Stack (guard hole below the lowest stack page) ----
    let stack_bottom = LINUX_STACK_TOP - LINUX_STACK_PAGES * PAGE_SIZE as u64;
    let mut va = stack_bottom;
    while va < LINUX_STACK_TOP {
        ensure_user_page(l1, va, true, false, frames).ok_or("out of frames (stack)")?;
        va += PAGE_SIZE as u64;
    }
    let pid = unsafe {
        let p = NEXT_LINUX_PID;
        NEXT_LINUX_PID += 1;
        p
    };
    // AT_PHDR: where the main program headers landed in memory, if
    // a PT_LOAD covers them (the usual layout).
    let main = &objects[0];
    let mut phdr_va = 0u64;
    for seg in &main.loads {
        let (o, f) = (seg.offset, seg.filesz);
        if (main.phoff as u64) >= o && (main.phoff as u64) < o + f {
            phdr_va = main.bias + seg.vaddr + (main.phoff as u64 - o);
        }
    }
    let at_base = if dynamic { stub_va } else { 0 };
    let sp = build_stack(l1, path, args, entry, phdr_va, main.phnum, pid, at_base)?;

    let brk_base = align_up(image_end, PAGE_SIZE as u64);
    unsafe {
        *(&raw mut LINUX) = Some(LinuxProc {
            pid,
            l1,
            frames: core::mem::take(frames),
            mappings: Vec::new(),
            brk_base,
            brk: brk_base,
            mmap_next: LINUX_MMAP_BASE,
            done: false,
            exit_code: 0,
            killed: false,
            output: Vec::new(),
            stdin: Vec::new(),
            stdin_pos: 0,
            fds: Vec::new(),
            pipes: Vec::new(),
            enosys_logged: Vec::new(),
            rng: cntvct() ^ (pid << 32) ^ 0x9e37_79b9_7f4a_7c15,
        });
    }
    let mut uart = Uart;
    if !sched_spawn_inner(
        "linux",
        entry_pc,
        0,
        if dynamic { stub_va + 0x28 } else { 0 }, // x0 = rtld_fini stub
        pid,
        sp,
        l1 as u64,
        PROFILE_LINUX,
        tp,
        &mut uart,
    ) {
        // Hand the frames back to the caller's cleanup path.
        if let Some(p) = proc() {
            *frames = core::mem::take(&mut p.frames);
        }
        unsafe { *(&raw mut LINUX) = None };
        return Err("could not spawn Linux process (task table / frames)".to_string());
    }
    let kind = if objects[0].e_type == 3 {
        "ET_DYN (PIE)"
    } else {
        "ET_EXEC"
    };
    let mut info = format!(
        "{} aarch64, {} PT_LOAD, entry {:#x}, bias {:#x}, stack {:#x}",
        kind,
        objects[0].loads.len(),
        entry,
        objects[0].bias,
        sp
    );
    if dynamic {
        info.push_str(&format!(
            ", dynamic: interp {}, {} shared librar{}, TLS TP {:#x}, kernel ld.so",
            objects[0].interp.as_deref().unwrap_or("(none)"),
            objects.len() - 1,
            if objects.len() == 2 { "y" } else { "ies" },
            tp
        ));
    }
    kprintln!("[linux] loaded {} pid {}: {}", path, pid, info);
    Ok((pid, info))
}

/// Build the Linux initial stack: strings at the top, then
/// argc, argv[], NULL, envp[], NULL, auxv pairs, AT_NULL.
/// Returns the 16-byte-aligned stack pointer.
fn build_stack(
    l1: usize,
    path: &str,
    args: &[String],
    entry: u64,
    phdr_va: u64,
    phnum: usize,
    pid: u64,
    at_base: u64,
) -> Result<u64, String> {
    let mut top = LINUX_STACK_TOP;
    let mut writes: Vec<(u64, Vec<u8>)> = Vec::new();
    fn push_str(writes: &mut Vec<(u64, Vec<u8>)>, top: &mut u64, s: &[u8]) -> u64 {
        *top -= (s.len() + 1) as u64;
        let mut b = s.to_vec();
        b.push(0);
        writes.push((*top, b));
        *top
    }
    let platform_va = push_str(&mut writes, &mut top, b"aarch64");
    // AT_RANDOM: 16 bytes. Seeded from the timer counter + pid —
    // enough to keep libc stack canaries distinct per run, not a
    // cryptographic source (documented limitation).
    let mut seed = cntvct() ^ (pid << 40) ^ 0x2545_f491_4f6c_dd1d;
    let mut random = [0u8; 16];
    for chunk in random.chunks_mut(8) {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        chunk.copy_from_slice(&seed.to_le_bytes()[..chunk.len()]);
    }
    top -= 16;
    let random_va = top;
    writes.push((random_va, random.to_vec()));

    let mut argv_vas: Vec<u64> = Vec::new();
    argv_vas.push(push_str(&mut writes, &mut top, path.as_bytes()));
    for a in args {
        argv_vas.push(push_str(&mut writes, &mut top, a.as_bytes()));
    }
    let env = ["PATH=/", "TERM=parsa", "HOME=/"];
    let mut env_vas: Vec<u64> = Vec::new();
    for e in env {
        env_vas.push(push_str(&mut writes, &mut top, e.as_bytes()));
    }

    let auxv: [(u64, u64); 14] = [
        (3, phdr_va),              // AT_PHDR
        (4, 56),                   // AT_PHENT
        (5, phnum as u64),         // AT_PHNUM
        (6, PAGE_SIZE as u64),     // AT_PAGESZ
        (7, at_base),              // AT_BASE (loader stub page, m25)
        (8, 0),                    // AT_FLAGS
        (9, entry),                // AT_ENTRY
        (11, 0),                   // AT_UID
        (12, 0),                   // AT_EUID
        (13, 0),                   // AT_GID
        (14, 0),                   // AT_EGID
        (16, 0b11),                // AT_HWCAP: FP + ASIMD
        (17, 100),                 // AT_CLKTCK
        (25, random_va),           // AT_RANDOM
    ];
    // (AT_EXECFN/AT_PLATFORM appended below; AT_NULL terminates.)
    let words = 1 + argv_vas.len() + 1 + env_vas.len() + 1 + (auxv.len() + 2) * 2 + 2;
    top = align_down(top - (words * 8) as u64, 16);
    let sp = top;
    if sp < LINUX_STACK_TOP - LINUX_STACK_PAGES * PAGE_SIZE as u64 {
        return Err("arguments too large for the stack".to_string());
    }
    let mut array: Vec<u8> = Vec::new();
    let mut put = |v: u64| array.extend_from_slice(&v.to_le_bytes());
    put(argv_vas.len() as u64); // argc
    for va in &argv_vas {
        put(*va);
    }
    put(0);
    for va in &env_vas {
        put(*va);
    }
    put(0);
    for (k, v) in auxv {
        put(k);
        put(v);
    }
    put(15); // AT_PLATFORM
    put(platform_va);
    put(31); // AT_EXECFN
    put(argv_vas[0]);
    put(0); // AT_NULL
    put(0);
    writes.push((sp, array));
    for (va, bytes) in &writes {
        if !write_as(l1, *va, bytes) {
            return Err("stack build failed".to_string());
        }
    }
    Ok(sp)
}

// ---------------------------------------------------------------------
// Shell-facing lifecycle: drain output, wait, reap.

/// Drain complete output lines (plus a trailing partial line when
/// `final_flush`) for the terminal scrollback. Serial already got
/// the raw bytes at write() time.
pub(crate) fn take_output_lines(final_flush: bool) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(p) = proc() {
        loop {
            match p.output.iter().position(|&b| b == b'\n') {
                Some(i) => {
                    let line: Vec<u8> = p.output.drain(..=i).collect();
                    lines.push(String::from_utf8_lossy(&line[..line.len() - 1]).into_owned());
                }
                None => break,
            }
        }
        if final_flush && !p.output.is_empty() {
            let rest = core::mem::take(&mut p.output);
            lines.push(String::from_utf8_lossy(&rest).into_owned());
        }
    }
    lines
}

/// Some((exit_code, killed)) once the process has finished.
pub(crate) fn is_done() -> Option<(i64, bool)> {
    proc().and_then(|p| if p.done { Some((p.exit_code, p.killed)) } else { None })
}

/// Free every frame the process owned and clear the slot, so the
/// next `run` starts clean (and repeated runs do not leak).
pub(crate) fn reap() {
    let _ = crate::sched::reap_dead_tasks();
    if let Some(p) = unsafe { (*(&raw mut LINUX)).take() } {
        let n = p.frames.len();
        for pa in p.frames {
            frame_free(pa);
        }
        flush_tlb();
        kprintln!("[linux] pid {} reaped ({} frames freed)", p.pid, n);
    }
}

/// EL0 fault in a Linux process (handlers.rs): it is killed, the
/// shell wait loop reports it and reaps.
pub(crate) fn note_fault() {
    if let Some(p) = proc() {
        if !p.done {
            p.done = true;
            p.killed = true;
            p.exit_code = 139; // 128 + SIGSEGV, shell convention
        }
    }
}

/// Shell timeout: retire the task slot and mark it killed.
pub(crate) fn kill() {
    if let Some(p) = proc() {
        sched_kill_pid(p.pid);
        p.done = true;
        p.killed = true;
        p.exit_code = 137; // 128 + SIGKILL
    }
}

// ---------------------------------------------------------------------
// Linux syscall translation.

fn copy_cstr(va: u64, max: usize) -> Option<String> {
    let mut buf: Vec<u8> = Vec::new();
    for i in 0..max {
        let mut b = [0u8; 1];
        if !copy_from_user(&mut b, va + i as u64) {
            return None;
        }
        if b[0] == 0 {
            return String::from_utf8(buf).ok();
        }
        buf.push(b[0]);
    }
    None
}

fn linux_write(fd: u64, ptr: u64, len: u64) -> i64 {
    if fd == 1 || fd == 2 {
        let mut done = 0u64;
        let mut chunk = [0u8; 1024];
        while done < len {
            let n = core::cmp::min(chunk.len() as u64, len - done) as usize;
            if !copy_from_user(&mut chunk[..n], ptr + done) {
                return if done > 0 { done as i64 } else { EFAULT };
            }
            let uart = Uart;
            for &b in &chunk[..n] {
                if b == b'\n' {
                    uart.putc(b'\r');
                }
                uart.putc(b);
            }
            if let Some(p) = proc() {
                if p.output.len() < LINUX_OUTPUT_CAP {
                    let take = core::cmp::min(n, LINUX_OUTPUT_CAP - p.output.len());
                    p.output.extend_from_slice(&chunk[..take]);
                }
            }
            done += n as u64;
        }
        return len as i64;
    }
    if fd < 3 {
        return EBADF;
    }
    let (kind, path, pos, pipe, append) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.kind, f.path.clone(), f.pos, f.pipe, f.append))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
    if len > 64 * 1024 {
        return EINVAL;
    }
    let mut data = alloc::vec![0u8; len as usize];
    if len > 0 && !copy_from_user(&mut data, ptr) {
        return EFAULT;
    }
    match kind {
        FD_FILE_RW => {
            let fs = crate::ramfs::ramfs();
            let mut file = fs.read(&path).map(|b| b.to_vec()).unwrap_or_default();
            let at = if append { file.len() } else { pos.min(file.len()) };
            let end = at + data.len();
            if end > file.len() {
                file.resize(end, 0);
            }
            file[at..end].copy_from_slice(&data);
            fs.put(&path, &file);
            if let Some(p) = proc() {
                if let Some(Some(f)) = p.fds.get_mut((fd - 3) as usize) {
                    f.pos = end;
                }
            }
            len as i64
        }
        FD_PIPE_WR => {
            if let Some(p) = proc() {
                if let Some(pl) = p.pipes.get_mut(pipe) {
                    pl.data.extend_from_slice(&data);
                    return len as i64;
                }
            }
            EBADF
        }
        _ => EBADF,
    }
}

fn linux_read(fd: u64, ptr: u64, len: u64) -> i64 {
    if fd == 0 {
        let (data, avail) = match proc() {
            Some(p) => {
                let avail = p.stdin.len() - p.stdin_pos;
                let n = core::cmp::min(len as usize, avail);
                (p.stdin[p.stdin_pos..p.stdin_pos + n].to_vec(), n)
            }
            None => (Vec::new(), 0),
        };
        if avail == 0 {
            return 0;
        }
        if !copy_to_user(ptr, &data) {
            return EFAULT;
        }
        if let Some(p) = proc() {
            p.stdin_pos += avail;
        }
        return avail as i64;
    }
    if fd < 3 {
        return EBADF;
    }
    let (kind, path, pos, pipe) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.kind, f.path.clone(), f.pos, f.pipe))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
    match kind {
        FD_FILE_RO | FD_FILE_RW => {
            let data = match crate::ramfs::ramfs().read(&path) {
                Some(bytes) => {
                    let start = core::cmp::min(pos, bytes.len());
                    let n = core::cmp::min(len as usize, bytes.len() - start);
                    bytes[start..start + n].to_vec()
                }
                None => return ENOENT,
            };
            if !data.is_empty() && !copy_to_user(ptr, &data) {
                return EFAULT;
            }
            if let Some(p) = proc() {
                if let Some(Some(f)) = p.fds.get_mut((fd - 3) as usize) {
                    f.pos += data.len();
                }
            }
            data.len() as i64
        }
        FD_PIPE_RD => {
            let n = match proc() {
                Some(p) => {
                    let pl = &mut p.pipes[pipe];
                    let n = core::cmp::min(len as usize, pl.data.len());
                    let chunk: Vec<u8> = pl.data.drain(..n).collect();
                    if !chunk.is_empty() && !copy_to_user(ptr, &chunk) {
                        return EFAULT;
                    }
                    n
                }
                None => return EBADF,
            };
            n as i64
        }
        FD_DIR => EISDIR,
        _ => EBADF,
    }
}

fn alloc_fd(p: &mut LinuxProc, f: OpenFile) -> i64 {
    for (i, slot) in p.fds.iter_mut().enumerate() {
        if slot.is_none() {
            *slot = Some(f);
            return (i + 3) as i64;
        }
    }
    p.fds.push(Some(f));
    (p.fds.len() + 2) as i64
}

fn resolve_at(dirfd: u64, raw: &str) -> Option<String> {
    if raw.starts_with('/') {
        return Some(crate::ramfs::normalize(raw));
    }
    if dirfd == AT_FDCWD {
        return Some(crate::ramfs::normalize(&format!("/{}", raw)));
    }
    if dirfd >= 3 {
        if let Some(p) = proc() {
            if let Some(Some(f)) = p.fds.get((dirfd - 3) as usize) {
                if f.kind == FD_DIR {
                    let base = if f.path == "/" { String::from("/") } else { format!("{}/", f.path) };
                    return Some(crate::ramfs::normalize(&format!("{}{}", base, raw)));
                }
            }
        }
    }
    None
}

fn linux_openat(dirfd: u64, path_ptr: u64, flags: u64) -> i64 {
    let raw = match copy_cstr(path_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    let path = match resolve_at(dirfd, &raw) {
        Some(p) => p,
        None => return EBADF,
    };
    let acc = flags & 3;
    let creat = flags & 0o100 != 0;
    let excl = flags & 0o200 != 0;
    let trunc = flags & 0o1000 != 0;
    let append = flags & 0o2000 != 0;
    let want_dir = flags & 0o200000 != 0;
    let fs = crate::ramfs::ramfs();
    let is_file = fs.read(&path).is_some();
    let is_dir = fs.is_dir(&path) && !is_file;
    if want_dir {
        if is_file {
            return ENOTDIR;
        }
        if !is_dir {
            return ENOENT;
        }
        return match proc() {
            Some(p) => alloc_fd(p, OpenFile { path, pos: 0, kind: FD_DIR, pipe: 0, append: false }),
            None => ENOSYS,
        };
    }
    if acc == 0 {
        if is_dir {
            return match proc() {
                Some(p) => alloc_fd(p, OpenFile { path, pos: 0, kind: FD_DIR, pipe: 0, append: false }),
                None => ENOSYS,
            };
        }
        if !is_file {
            return ENOENT;
        }
        return match proc() {
            Some(p) => alloc_fd(p, OpenFile { path, pos: 0, kind: FD_FILE_RO, pipe: 0, append: false }),
            None => ENOSYS,
        };
    }
    if is_dir {
        return EISDIR;
    }
    if is_file && creat && excl {
        return EEXIST;
    }
    if !is_file {
        if !creat {
            return ENOENT;
        }
        if crate::ramfs::validate_any(&path).is_err() {
            return EINVAL;
        }
        fs.put(&path, b"");
    }
    if trunc {
        fs.put(&path, b"");
    }
    let len = fs.read(&path).map(|b| b.len()).unwrap_or(0);
    match proc() {
        Some(p) => alloc_fd(
            p,
            OpenFile {
                path,
                pos: if append { len } else { 0 },
                kind: FD_FILE_RW,
                pipe: 0,
                append,
            },
        ),
        None => ENOSYS,
    }
}

fn linux_fstat(fd: u64, buf: u64) -> i64 {
    // struct stat (aarch64 asm-generic), 128 bytes.
    let mut st = [0u8; 128];
    let (mode, size): (u32, u64) = if fd <= 2 {
        (0o020666, 0) // S_IFCHR | 0666: the terminal
    } else {
        let (kind, path, pipe) = match proc().and_then(|p| {
            p.fds
                .get((fd - 3) as usize)
                .and_then(|f| f.as_ref())
                .map(|f| (f.kind, f.path.clone(), f.pipe))
        }) {
            Some(v) => v,
            None => return EBADF,
        };
        match kind {
            FD_DIR => (0o040755, 0),
            FD_PIPE_RD | FD_PIPE_WR => {
                let n = proc().map_or(0, |p| p.pipes.get(pipe).map_or(0, |pl| pl.data.len()));
                (0o010600, n as u64)
            }
            FD_FILE_RW => {
                let size = crate::ramfs::ramfs().read(&path).map(|b| b.len() as u64).unwrap_or(0);
                (0o100644, size)
            }
            _ => {
                let size = crate::ramfs::ramfs().read(&path).map(|b| b.len() as u64).unwrap_or(0);
                (0o100444, size)
            }
        }
    };
    st[0..8].copy_from_slice(&1u64.to_le_bytes());
    st[8..16].copy_from_slice(&(fd + 1).to_le_bytes());
    st[16..20].copy_from_slice(&mode.to_le_bytes());
    st[20..24].copy_from_slice(&1u32.to_le_bytes());
    st[48..56].copy_from_slice(&size.to_le_bytes());
    st[56..60].copy_from_slice(&4096u32.to_le_bytes());
    if copy_to_user(buf, &st) {
        0
    } else {
        EFAULT
    }
}

fn linux_stat_path(path: &str, ino: u64, buf: u64) -> i64 {
    let fs = crate::ramfs::ramfs();
    let is_file = fs.read(path).is_some();
    let is_dir = fs.is_dir(path) && !is_file;
    let (mode, size): (u32, u64) = if is_file {
        (0o100444, fs.read(path).map(|b| b.len() as u64).unwrap_or(0))
    } else if is_dir {
        (0o040755, 0)
    } else {
        return ENOENT;
    };
    let mut st = [0u8; 128];
    st[0..8].copy_from_slice(&1u64.to_le_bytes());
    st[8..16].copy_from_slice(&ino.to_le_bytes());
    st[16..20].copy_from_slice(&mode.to_le_bytes());
    st[20..24].copy_from_slice(&1u32.to_le_bytes());
    st[48..56].copy_from_slice(&size.to_le_bytes());
    st[56..60].copy_from_slice(&4096u32.to_le_bytes());
    if copy_to_user(buf, &st) { 0 } else { EFAULT }
}

fn linux_newfstatat(dirfd: u64, path_ptr: u64, statbuf: u64, flags: u64) -> i64 {
    let raw = match copy_cstr(path_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    if raw.is_empty() && flags & AT_EMPTY_PATH != 0 {
        if dirfd <= 2 {
            let mut st = [0u8; 128];
            st[0..8].copy_from_slice(&1u64.to_le_bytes());
            st[8..16].copy_from_slice(&(dirfd + 1).to_le_bytes());
            st[16..20].copy_from_slice(&0o020666u32.to_le_bytes());
            st[20..24].copy_from_slice(&1u32.to_le_bytes());
            return if copy_to_user(statbuf, &st) { 0 } else { EFAULT };
        }
        return linux_fstat(dirfd, statbuf);
    }
    let path = match resolve_at(dirfd, &raw) {
        Some(p) => p,
        None => return EBADF,
    };
    linux_stat_path(&path, 2, statbuf)
}

fn linux_getdents64(fd: u64, dirp: u64, count: u64) -> i64 {
    if fd < 3 {
        return EBADF;
    }
    let (kind, path, pos) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.kind, f.path.clone(), f.pos))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
    if kind != FD_DIR {
        return ENOTDIR;
    }
    let mut entries: Vec<(String, u8)> = Vec::new();
    entries.push((String::from("."), 4));
    entries.push((String::from(".."), 4));
    for name in crate::ramfs::ramfs().list_dir(&path) {
        let dtype = if name.ends_with('/') { 4 } else { 8 };
        entries.push((name.trim_end_matches('/').to_string(), dtype));
    }
    let mut out: Vec<u8> = Vec::new();
    let mut idx = pos;
    while idx < entries.len() {
        let (name, dtype) = &entries[idx];
        let reclen = ((19 + name.len() + 1) + 7) & !7;
        if out.len() + reclen > count as usize {
            break;
        }
        let mut rec = alloc::vec![0u8; reclen];
        let ino = 100u64 + idx as u64;
        rec[0..8].copy_from_slice(&ino.to_le_bytes());
        rec[8..16].copy_from_slice(&((idx + 1) as i64).to_le_bytes());
        rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
        rec[18] = *dtype;
        rec[19..19 + name.len()].copy_from_slice(name.as_bytes());
        out.extend_from_slice(&rec);
        idx += 1;
    }
    if let Some(p) = proc() {
        if let Some(Some(f)) = p.fds.get_mut((fd - 3) as usize) {
            f.pos = idx;
        }
    }
    if !out.is_empty() && !copy_to_user(dirp, &out) {
        return EFAULT;
    }
    out.len() as i64
}

fn linux_unlinkat(dirfd: u64, path_ptr: u64, flags: u64) -> i64 {
    let raw = match copy_cstr(path_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    let path = match resolve_at(dirfd, &raw) {
        Some(p) => p,
        None => return EBADF,
    };
    let fs = crate::ramfs::ramfs();
    if flags & AT_REMOVEDIR != 0 {
        if fs.read(&path).is_some() {
            return ENOTDIR;
        }
        if !fs.is_dir(&path) {
            return ENOENT;
        }
        if !fs.list_dir(&path).is_empty() {
            return ENOTEMPTY;
        }
        if fs.remove_dir(&path) { 0 } else { ENOENT }
    } else {
        if fs.is_dir(&path) && fs.read(&path).is_none() {
            return EISDIR;
        }
        if fs.remove(&path) { 0 } else { ENOENT }
    }
}

fn linux_mkdirat(dirfd: u64, path_ptr: u64, _mode: u64) -> i64 {
    let raw = match copy_cstr(path_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    let path = match resolve_at(dirfd, &raw) {
        Some(p) => p,
        None => return EBADF,
    };
    match crate::ramfs::ramfs().mkdir(&path) {
        Ok(()) => 0,
        Err("exists") => EEXIST,
        Err(_) => EINVAL,
    }
}

fn linux_renameat(olddirfd: u64, old_ptr: u64, newdirfd: u64, new_ptr: u64) -> i64 {
    let old_raw = match copy_cstr(old_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    let new_raw = match copy_cstr(new_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    let old = match resolve_at(olddirfd, &old_raw) {
        Some(p) => p,
        None => return EBADF,
    };
    let new = match resolve_at(newdirfd, &new_raw) {
        Some(p) => p,
        None => return EBADF,
    };
    let fs = crate::ramfs::ramfs();
    let data = match fs.read(&old) {
        Some(b) => b.to_vec(),
        None => return ENOENT,
    };
    if crate::ramfs::validate_any(&new).is_err() {
        return EINVAL;
    }
    fs.put(&new, &data);
    fs.remove(&old);
    0
}

fn linux_access(dirfd: u64, path_ptr: u64) -> i64 {
    let raw = match copy_cstr(path_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    let path = match resolve_at(dirfd, &raw) {
        Some(p) => p,
        None => return EBADF,
    };
    let fs = crate::ramfs::ramfs();
    if fs.read(&path).is_some() || fs.is_dir(&path) { 0 } else { ENOENT }
}

fn linux_pipe2(ptr: u64, _flags: u64) -> i64 {
    let mut fds = [0u32; 2];
    let (rd, wr) = match proc() {
        Some(p) => {
            let id = p.pipes.len();
            p.pipes.push(Pipe { data: Vec::new() });
            let rd = alloc_fd(p, OpenFile { path: String::from("<pipe>"), pos: 0, kind: FD_PIPE_RD, pipe: id, append: false });
            let wr = alloc_fd(p, OpenFile { path: String::from("<pipe>"), pos: 0, kind: FD_PIPE_WR, pipe: id, append: false });
            (rd, wr)
        }
        None => return ENOSYS,
    };
    if rd < 0 || wr < 0 {
        return ENOMEM;
    }
    fds[0] = rd as u32;
    fds[1] = wr as u32;
    let mut raw = [0u8; 8];
    raw[0..4].copy_from_slice(&fds[0].to_le_bytes());
    raw[4..8].copy_from_slice(&fds[1].to_le_bytes());
    if copy_to_user(ptr, &raw) { 0 } else { EFAULT }
}

fn linux_dup_fd(fd: u64, newfd: u64) -> i64 {
    if fd < 3 {
        return EBADF;
    }
    let f = match proc().and_then(|p| p.fds.get((fd - 3) as usize).and_then(|f| f.clone())) {
        Some(f) => f,
        None => return EBADF,
    };
    match proc() {
        Some(p) => {
            if newfd == 0 {
                alloc_fd(p, f)
            } else if newfd < 3 {
                EBADF
            } else {
                let idx = (newfd - 3) as usize;
                if idx >= 1024 {
                    return EBADF;
                }
                while p.fds.len() <= idx {
                    p.fds.push(None);
                }
                p.fds[idx] = Some(f);
                newfd as i64
            }
        }
        None => ENOSYS,
    }
}

fn linux_ftruncate(fd: u64, len: u64) -> i64 {
    if fd < 3 {
        return EBADF;
    }
    let (kind, path) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.kind, f.path.clone()))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
    if kind != FD_FILE_RW {
        return EINVAL;
    }
    if crate::ramfs::ramfs().truncate(&path, len as usize) { 0 } else { ENOENT }
}

fn linux_nanosleep(ts_ptr: u64) -> i64 {
    let mut ts = [0u8; 16];
    if !copy_from_user(&mut ts, ts_ptr) {
        return EFAULT;
    }
    let secs = i64::from_le_bytes(ts[0..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(ts[8..16].try_into().unwrap());
    if secs < 0 || nsec < 0 || nsec >= 1_000_000_000 {
        return EINVAL;
    }
    // Single Linux process at a time and IRQs masked in svc context:
    // busy-wait on the architected virtual counter (capped at 2 s so a
    // buggy caller can never wedge the shell's 15 s run timeout).
    let total_ns = (secs as u64).saturating_mul(1_000_000_000).saturating_add(nsec as u64);
    let total_ns = core::cmp::min(total_ns, 2_000_000_000);
    let freq = TIMER_FREQ.load(Ordering::Relaxed);
    if freq == 0 {
        return 0;
    }
    let ticks = total_ns.saturating_mul(freq) / 1_000_000_000;
    let start = cntvct();
    while cntvct().wrapping_sub(start) < ticks {
        core::hint::spin_loop();
    }
    0
}

fn linux_fcntl(fd: u64, cmd: u64, arg: u64) -> i64 {
    match cmd {
        0 | 1030 => {
            // F_DUPFD / F_DUPFD_CLOEXEC: lowest free fd >= arg
            if fd < 3 {
                return EBADF;
            }
            let f = match proc().and_then(|p| p.fds.get((fd - 3) as usize).and_then(|f| f.clone())) {
                Some(f) => f,
                None => return EBADF,
            };
            let min = arg.max(3);
            match proc() {
                Some(p) => {
                    let mut idx = (min - 3) as usize;
                    while idx < 1024 {
                        if idx >= p.fds.len() {
                            p.fds.resize(idx + 1, None);
                        }
                        if p.fds[idx].is_none() {
                            p.fds[idx] = Some(f);
                            return (idx + 3) as i64;
                        }
                        idx += 1;
                    }
                    EMFILE
                }
                None => ENOSYS,
            }
        }
        1 | 2 | 3 | 4 => 0, // F_GETFD/F_SETFD/F_GETFL/F_SETFL
        _ => EINVAL,
    }
}

fn linux_brk(addr: u64) -> i64 {
    let (l1, base, cur) = match proc() {
        Some(p) => (p.l1, p.brk_base, p.brk),
        None => return ENOSYS,
    };
    if addr == 0 {
        return cur as i64;
    }
    let limit = core::cmp::min(LINUX_MMAP_BASE, base + LINUX_BRK_MAX);
    if addr < base || addr > limit {
        return cur as i64; // Linux: failure returns the old break
    }
    if addr > cur {
        // Grow: map zeroed RW pages up to the new break.
        let mut va = align_up(cur, PAGE_SIZE as u64);
        let end = align_up(addr, PAGE_SIZE as u64);
        let mut new_frames: Vec<usize> = Vec::new();
        while va < end {
            match ensure_user_page(l1, va, true, false, &mut new_frames) {
                Some(_) => va += PAGE_SIZE as u64,
                None => {
                    if let Some(p) = proc() {
                        p.frames.extend(new_frames);
                    }
                    return cur as i64;
                }
            }
        }
        if let Some(p) = proc() {
            p.frames.extend(new_frames);
        }
    } else if addr < cur {
        // Shrink: unmap whole pages above the new break.
        let mut va = align_up(addr, PAGE_SIZE as u64);
        let end = align_up(cur, PAGE_SIZE as u64);
        let mut freed: Vec<usize> = Vec::new();
        while va < end {
            if let Some(pa) = unmap_user_page(l1, va) {
                freed.push(pa);
            }
            va += PAGE_SIZE as u64;
        }
        flush_tlb();
        if let Some(p) = proc() {
            p.frames.retain(|f| !freed.contains(f));
        }
        for pa in freed {
            frame_free(pa);
        }
    }
    if let Some(p) = proc() {
        p.brk = addr;
    }
    addr as i64
}

fn linux_mmap(addr: u64, len: u64, prot: u64, flags: u64, fd: u64) -> i64 {
    const MAP_ANONYMOUS: u64 = 0x20;
    const MAP_FIXED: u64 = 0x10;
    if len == 0 || len > LINUX_MMAP_LIMIT - LINUX_MMAP_BASE {
        return EINVAL;
    }
    if flags & MAP_ANONYMOUS == 0 && fd != (-1i64) as u64 {
        return ENODEV; // file-backed mmap: not yet
    }
    let writable = prot & 2 != 0;
    let executable = prot & 4 != 0;
    if writable && executable {
        return EPERM; // W^X policy, same as native processes
    }
    let (l1, mut va) = match proc() {
        Some(p) => (p.l1, p.mmap_next),
        None => return ENOSYS,
    };
    if flags & MAP_FIXED != 0 {
        if addr < LINUX_MMAP_BASE || addr >= LINUX_MMAP_LIMIT {
            return EINVAL;
        }
        va = align_down(addr, PAGE_SIZE as u64);
    }
    let total = align_up(len, PAGE_SIZE as u64);
    if va + total > LINUX_MMAP_LIMIT {
        return ENOMEM;
    }
    let mut new_frames: Vec<usize> = Vec::new();
    let mut page = va;
    while page < va + total {
        // Reuse an already-mapped page only under MAP_FIXED
        // semantics; the bump arena never overlaps otherwise.
        match ensure_user_page(l1, page, writable, executable, &mut new_frames) {
            Some((pa, fresh)) => {
                if !fresh {
                    unsafe { core::ptr::write_bytes(pa as *mut u8, 0, PAGE_SIZE) };
                }
                page += PAGE_SIZE as u64;
            }
            None => {
                // Roll back the pages mapped so far.
                let mut p2 = va;
                while p2 < page {
                    unmap_user_page(l1, p2);
                    p2 += PAGE_SIZE as u64;
                }
                flush_tlb();
                for pa in new_frames {
                    frame_free(pa);
                }
                return ENOMEM;
            }
        }
    }
    if executable {
        let mut page = va;
        while page < va + total {
            if let Some(p) = user_translate(l1 as u64, page) {
                cache_clean_exec_page(p.pa);
            }
            page += PAGE_SIZE as u64;
        }
    }
    if let Some(p) = proc() {
        p.frames.extend(new_frames);
        p.mappings.push((va, total));
        if flags & MAP_FIXED == 0 {
            p.mmap_next = va + total;
        }
    }
    va as i64
}

fn linux_munmap(addr: u64, len: u64) -> i64 {
    if len == 0 || addr & (PAGE_SIZE as u64 - 1) != 0 {
        return EINVAL;
    }
    let l1 = match proc() {
        Some(p) => p.l1,
        None => return ENOSYS,
    };
    let total = align_up(len, PAGE_SIZE as u64);
    let mut freed: Vec<usize> = Vec::new();
    let mut va = addr;
    while va < addr + total {
        if va >= LINUX_MMAP_BASE && va < LINUX_MMAP_LIMIT {
            if let Some(pa) = unmap_user_page(l1, va) {
                freed.push(pa);
            }
        }
        va += PAGE_SIZE as u64;
    }
    flush_tlb();
    if let Some(p) = proc() {
        p.frames.retain(|f| !freed.contains(f));
        // Drop/shrink mapping records overlapped by the range.
        let (lo, hi) = (addr, addr + total);
        let mut kept: Vec<(u64, u64)> = Vec::new();
        for (mva, mlen) in p.mappings.drain(..) {
            let (mlo, mhi) = (mva, mva + mlen);
            if mhi <= lo || mlo >= hi {
                kept.push((mva, mlen));
            } else {
                if mlo < lo {
                    kept.push((mlo, lo - mlo));
                }
                if mhi > hi {
                    kept.push((hi, mhi - hi));
                }
            }
        }
        p.mappings = kept;
    }
    for pa in freed {
        frame_free(pa);
    }
    0
}

fn linux_mprotect(addr: u64, len: u64, prot: u64) -> i64 {
    let writable = prot & 2 != 0;
    let executable = prot & 4 != 0;
    if writable && executable {
        return EPERM;
    }
    let l1 = match proc() {
        Some(p) => p.l1,
        None => return ENOSYS,
    };
    let mut va = align_down(addr, PAGE_SIZE as u64);
    let end = align_up(addr + len, PAGE_SIZE as u64);
    while va < end {
        if !set_user_page_perms(l1, va, writable, executable) {
            return ENOMEM;
        }
        va += PAGE_SIZE as u64;
    }
    flush_tlb();
    0
}

/// Handle an svc from a Linux-profile process. Same frame contract
/// as the native handler in user.rs.
pub(crate) fn handle_linux_syscall(frame: u64) -> u64 {
    let arg = |i: u64| unsafe { read_volatile((frame + i * 8) as *const u64) };
    let set_ret = |v: i64| unsafe { write_volatile(frame as *mut u64, v as u64) };
    let nr = arg(8);
    let (a0, a1, a2, a3, a4, _a5) = (arg(0), arg(1), arg(2), arg(3), arg(4), arg(5));
    let ret: i64 = match nr {
        63 => linux_read(a0, a1, a2),                    // read
        64 => linux_write(a0, a1, a2),                   // write
        65 => linux_readv(a0, a1, a2),                   // readv
        66 => linux_writev(a0, a1, a2),                  // writev
        56 => linux_openat(a0, a1, a2),                  // openat
        23 => linux_dup_fd(a0, 0),                       // dup
        24 => {
            if a0 == a1 {
                EINVAL
            } else {
                linux_dup_fd(a0, a1)                     // dup3
            }
        }
        25 => linux_fcntl(a0, a1, a2),                   // fcntl
        34 => linux_mkdirat(a0, a1, a2),                 // mkdirat
        35 => linux_unlinkat(a0, a1, a2),                // unlinkat
        38 => linux_renameat(a0, a1, a2, a3),            // renameat
        276 => linux_renameat(a0, a1, a2, a3),           // renameat2
        46 => linux_ftruncate(a0, a1),                   // ftruncate
        48 => linux_access(a0, a1),                      // faccessat
        439 => linux_access(a0, a1),                     // faccessat2
        59 => linux_pipe2(a0, a1),                       // pipe2
        61 => linux_getdents64(a0, a1, a2),              // getdents64
        79 => linux_newfstatat(a0, a1, a2, a3),          // newfstatat
        101 => linux_nanosleep(a0),                      // nanosleep
        115 => linux_nanosleep(a2),                      // clock_nanosleep(clock, flags, req, rem)
        57 => {
            // close
            if a0 <= 2 {
                0
            } else {
                match proc().and_then(|p| p.fds.get_mut((a0 - 3) as usize)) {
                    Some(slot) if slot.is_some() => {
                        *slot = None;
                        0
                    }
                    _ => EBADF,
                }
            }
        }
        62 => linux_lseek(a0, a1 as i64, a2),            // lseek
        80 => linux_fstat(a0, a1),                       // fstat
        29 => {
            // ioctl: no tty ioctls; isatty() probes get -ENOTTY
            if a0 <= 2 { ENOTTY } else { EBADF }
        }
        214 => linux_brk(a0),                            // brk
        222 => linux_mmap(a0, a1, a2, a3, a4),           // mmap
        215 => linux_munmap(a0, a1),                     // munmap
        226 => linux_mprotect(a0, a1, a2),               // mprotect
        233 => 0,                                        // madvise: accepted, no-op
        160 => linux_uname(a0),                          // uname
        172 => proc().map_or(1, |p| p.pid as i64),       // getpid
        178 => proc().map_or(1, |p| p.pid as i64),       // gettid (single thread)
        173 => 1,                                        // getppid (the shell)
        174 | 175 | 176 | 177 => 0,                      // getuid/euid/gid/egid
        124 => {
            // sched_yield: cooperative reschedule, like native
            set_ret(0);
            return schedule(frame);
        }
        113 => linux_clock_gettime(a0, a1),              // clock_gettime
        278 => linux_getrandom(a0, a1),                  // getrandom
        96 => proc().map_or(1, |p| p.pid as i64),        // set_tid_address
        99 => 0,                                         // set_robust_list
        134 | 135 => 0,                                  // rt_sigaction/rt_sigprocmask
        261 => linux_prlimit64(a2, a3),                  // prlimit64 (old out)
        17 => {
            // getcwd
            if a1 < 2 {
                EINVAL
            } else if copy_to_user(a0, b"/\0") {
                a0 as i64
            } else {
                EFAULT
            }
        }
        93 | 94 => {
            // exit / exit_group
            let code = a0 as i64;
            if let Some(p) = proc() {
                p.done = true;
                p.exit_code = code;
                kprintln!(
                    "[linux] pid {} {}({})",
                    p.pid,
                    if nr == 94 { "exit_group" } else { "exit" },
                    code
                );
            }
            return sched_terminate_current();
        }
        _ => {
            if let Some(p) = proc() {
                if !p.enosys_logged.contains(&nr) {
                    p.enosys_logged.push(nr);
                    kprintln!("[linux] unimplemented syscall {} -> -ENOSYS", nr);
                }
            }
            ENOSYS
        }
    };
    set_ret(ret);
    frame
}

fn linux_writev(fd: u64, iov: u64, iovcnt: u64) -> i64 {
    if iovcnt > 1024 {
        return EINVAL;
    }
    let mut total: i64 = 0;
    for i in 0..iovcnt {
        let mut ent = [0u8; 16];
        if !copy_from_user(&mut ent, iov + i * 16) {
            return if total > 0 { total } else { EFAULT };
        }
        let ptr = u64::from_le_bytes(ent[0..8].try_into().unwrap());
        let len = u64::from_le_bytes(ent[8..16].try_into().unwrap());
        let n = linux_write(fd, ptr, len);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total += n;
    }
    total
}

fn linux_readv(fd: u64, iov: u64, iovcnt: u64) -> i64 {
    if iovcnt > 1024 {
        return EINVAL;
    }
    let mut total: i64 = 0;
    for i in 0..iovcnt {
        let mut ent = [0u8; 16];
        if !copy_from_user(&mut ent, iov + i * 16) {
            return if total > 0 { total } else { EFAULT };
        }
        let ptr = u64::from_le_bytes(ent[0..8].try_into().unwrap());
        let len = u64::from_le_bytes(ent[8..16].try_into().unwrap());
        let n = linux_read(fd, ptr, len);
        if n < 0 {
            return if total > 0 { total } else { n };
        }
        total += n;
        if (n as u64) < len {
            break; // short read / EOF
        }
    }
    total
}

fn linux_lseek(fd: u64, offset: i64, whence: u64) -> i64 {
    if fd <= 2 {
        return ESPIPE;
    }
    let (kind, path, pos) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.kind, f.path.clone(), f.pos))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
    if kind == FD_PIPE_RD || kind == FD_PIPE_WR {
        return ESPIPE;
    }
    let size = if kind == FD_DIR {
        0i64
    } else {
        crate::ramfs::ramfs()
            .read(&path)
            .map(|b| b.len() as i64)
            .unwrap_or(0)
    };
    let new_pos = match whence {
        0 => offset,              // SEEK_SET
        1 => pos as i64 + offset, // SEEK_CUR
        2 => {
            if kind == FD_DIR {
                return EINVAL;
            }
            size + offset // SEEK_END
        }
        _ => return EINVAL,
    };
    if new_pos < 0 {
        return EINVAL;
    }
    if let Some(p) = proc() {
        if let Some(Some(f)) = p.fds.get_mut((fd - 3) as usize) {
            f.pos = new_pos as usize;
        }
    }
    new_pos
}

fn linux_uname(buf: u64) -> i64 {
    // struct utsname: six 65-byte fields.
    let fields: [&str; 6] = [
        "Linux",
        "parsaos",
        "0.18-parsaos",
        "#18 ParsaOS Linux profile",
        "aarch64",
        "(none)",
    ];
    let mut out = [0u8; 65 * 6];
    for (i, f) in fields.iter().enumerate() {
        out[i * 65..i * 65 + f.len()].copy_from_slice(f.as_bytes());
    }
    if copy_to_user(buf, &out) {
        0
    } else {
        EFAULT
    }
}

fn linux_clock_gettime(_clock: u64, tp: u64) -> i64 {
    let secs = TICK_COUNT.load(Ordering::Relaxed);
    let nsec = (SCHED_TICKS.load(Ordering::Relaxed) % TIMER_HZ) * (1_000_000_000 / TIMER_HZ);
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&secs.to_le_bytes());
    out[8..16].copy_from_slice(&nsec.to_le_bytes());
    if copy_to_user(tp, &out) {
        0
    } else {
        EFAULT
    }
}

fn linux_getrandom(buf: u64, len: u64) -> i64 {
    // xorshift seeded at spawn from the timer counter. Not a CSPRNG;
    // enough for canaries/ASLR-ish uses until a real entropy source.
    let mut out: Vec<u8> = Vec::new();
    if let Some(p) = proc() {
        while (out.len() as u64) < len {
            p.rng ^= p.rng << 13;
            p.rng ^= p.rng >> 7;
            p.rng ^= p.rng << 17;
            out.extend_from_slice(&p.rng.to_le_bytes());
        }
    }
    out.truncate(len as usize);
    if copy_to_user(buf, &out) {
        len as i64
    } else {
        EFAULT
    }
}

fn linux_prlimit64(new_rlim: u64, old_rlim: u64) -> i64 {
    if new_rlim != 0 {
        return EPERM; // limits are fixed for now
    }
    if old_rlim != 0 {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&(8u64 * 1024 * 1024).to_le_bytes());
        out[8..16].copy_from_slice(&u64::MAX.to_le_bytes()); // RLIM_INFINITY
        if !copy_to_user(old_rlim, &out) {
            return EFAULT;
        }
    }
    0
}
