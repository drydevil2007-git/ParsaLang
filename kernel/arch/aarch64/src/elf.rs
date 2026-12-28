//! Milestone 18: Linux ELF loader + syscall translation — the first
//! real compatibility profile (docs/COMPAT.md roadmap step 2).
//!
//! Loader: static ELF64 little-endian aarch64, ET_EXEC or ET_DYN
//! (PIE / static-pie). Program headers are parsed, each PT_LOAD is
//! mapped into a fresh EL0 address space (user.rs page-table
//! primitives) with per-segment permissions — RX code, RO data,
//! RW data/BSS (zero-filled tail), W^X always enforced — and
//! R_AARCH64_RELATIVE relocations from PT_DYNAMIC are applied, so a
//! real `clang -static-pie` / musl static-pie binary self-relocates
//! correctly. PT_INTERP (dynamic linking against ld-linux/glibc) is
//! rejected with an honest error: that needs a shipped library set,
//! a later milestone. ET_EXEC segments must live at/above
//! USER_BASE (0x8000_0000): below that is the kernel identity map
//! (MMIO + RAM blocks, AP=00), so a classic 0x400000-linked ET_EXEC
//! cannot be mapped without unmapping the kernel from the process;
//! ET_DYN is loaded at bias USER_BASE instead.
//!
//! Address-space layout for a Linux process:
//!   0x8000_0000.. image (PT_LOADs), then the brk heap (<=16 MiB)
//!   0xA000_0000.. anonymous mmap arena (bump allocator)
//!   0xB000_0000   stack top, 16 pages down, guard hole below
//! The initial stack carries argc/argv/envp/auxv exactly as Linux
//! lays it out (AT_PHDR/AT_PHENT/AT_PHNUM/AT_PAGESZ/AT_ENTRY/
//! AT_RANDOM/AT_EXECFN/...), so a libc _start would be at home.
//!
//! Syscalls: svc with the Linux aarch64 number in x8, dispatched
//! here when the current task's profile is PROFILE_LINUX (sched.rs).
//! Implemented: read/write (stdout/stderr -> UART + terminal buffer,
//! stdin EOF, ramfs files via openat), openat (read-only ramfs),
//! close, fstat, lseek, ioctl (-ENOTTY), brk, mmap/munmap/mprotect
//! (anonymous, W^X), uname, getpid/getuid/..., sched_yield,
//! clock_gettime, getrandom, set_tid_address, rt_sigaction/
//! rt_sigprocmask (accepted, no signals yet), prlimit64, getcwd,
//! readv/writev, exit/exit_group. Anything else returns -ENOSYS and
//! is logged once per number, so the next syscall to implement is
//! always visible in the serial log.
//!
//! One Linux process at a time: the shell `run` command spawns it
//! and waits (draining its output into the terminal), so the
//! process state is a single global. That keeps fd/brk/mmap state
//! simple; concurrent Linux processes need per-task state, later.
//! All entry points run with IRQs masked (svc/fault context, or the
//! shell's masked batch), the kernel-wide serialization protocol.

use crate::*;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub(crate) const LINUX_STACK_TOP: u64 = 0xb000_0000;
pub(crate) const LINUX_STACK_PAGES: u64 = 16; // 64 KiB
pub(crate) const LINUX_MMAP_BASE: u64 = 0xa000_0000;
pub(crate) const LINUX_MMAP_LIMIT: u64 = 0xa800_0000; // 128 MiB arena
pub(crate) const LINUX_BRK_MAX: u64 = 16 * 1024 * 1024;
pub(crate) const LINUX_OUTPUT_CAP: usize = 256 * 1024;

// Linux errno values (returned negated, as Linux does).
const EPERM: i64 = -1;
const ENOENT: i64 = -2;
const EBADF: i64 = -9;
const ENOMEM: i64 = -12;
const EFAULT: i64 = -14;
const EINVAL: i64 = -22;
const ENOTTY: i64 = -25;
const EROFS: i64 = -30;
const ESPIPE: i64 = -29;
const ENOSYS: i64 = -38;
const ENODEV: i64 = -19;

struct OpenFile {
    path: String,
    pos: usize,
}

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
    enosys_logged: Vec<u64>,
    rng: u64,
}

static mut LINUX: Option<LinuxProc> = None;
static mut NEXT_LINUX_PID: u64 = 100;

fn proc() -> Option<&'static mut LinuxProc> {
    unsafe { (*(&raw mut LINUX)).as_mut() }
}

fn align_down(v: u64, a: u64) -> u64 {
    v & !(a - 1)
}
fn align_up(v: u64, a: u64) -> u64 {
    (v + a - 1) & !(a - 1)
}

fn rd16(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn rd32(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn rd64(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off + 8).map(|s| {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    })
}

/// Write bytes into an address space that is not current (loader
/// filling segments/stack/relocations), via frame identity PAs.
fn write_as(l1: usize, va: u64, bytes: &[u8]) -> bool {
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

struct Segment {
    offset: u64,
    vaddr: u64,
    filesz: u64,
    memsz: u64,
    flags: u32, // PF_R=4 PF_W=2 PF_X=1
}

/// Load `bytes` as a Linux process and spawn it as an EL0 task.
/// `argv[0]` is `path`; `args` follow. Returns (pid, description).
/// Caller (shell) runs with IRQs masked and then waits via
/// take_output_lines/is_done/reap.
pub(crate) fn spawn(
    bytes: &[u8],
    path: &str,
    args: &[String],
) -> Result<(u64, String), String> {
    if proc().is_some() {
        return Err("a Linux process is already running".to_string());
    }
    // ---- ELF header ----
    if bytes.len() < 64 || &bytes[0..4] != b"\x7fELF" {
        return Err("not an ELF file".to_string());
    }
    if bytes[4] != 2 {
        return Err("not a 64-bit (ELFCLASS64) binary".to_string());
    }
    if bytes[5] != 1 {
        return Err("not a little-endian binary".to_string());
    }
    let e_type = rd16(bytes, 16).unwrap_or(0);
    let e_machine = rd16(bytes, 18).unwrap_or(0);
    if e_machine != 183 {
        return Err(format!(
            "ELF machine {} is not aarch64 (needs emulation, not yet)",
            e_machine
        ));
    }
    let bias: u64 = match e_type {
        3 => USER_BASE as u64, // ET_DYN / PIE: relocate to USER_BASE
        2 => 0,                // ET_EXEC: absolute vaddrs
        other => return Err(format!("ELF type {} is not executable", other)),
    };
    let e_entry = rd64(bytes, 24).unwrap_or(0);
    let e_phoff = rd64(bytes, 32).unwrap_or(0) as usize;
    let e_phentsize = rd16(bytes, 54).unwrap_or(0) as usize;
    let e_phnum = rd16(bytes, 56).unwrap_or(0) as usize;
    if e_phentsize != 56 || e_phnum == 0 || e_phnum > 64 {
        return Err("bad ELF program header table".to_string());
    }
    if e_phoff
        .checked_add(e_phentsize * e_phnum)
        .map_or(true, |end| end > bytes.len())
    {
        return Err("truncated ELF program headers".to_string());
    }

    // ---- Program headers ----
    let mut loads: Vec<Segment> = Vec::new();
    let mut dynamic: Option<(u64, u64)> = None; // (file offset, filesz)
    for i in 0..e_phnum {
        let off = e_phoff + i * e_phentsize;
        let p_type = rd32(bytes, off).unwrap_or(0);
        let seg = Segment {
            flags: rd32(bytes, off + 4).unwrap_or(0),
            offset: rd64(bytes, off + 8).unwrap_or(0),
            vaddr: rd64(bytes, off + 16).unwrap_or(0),
            filesz: rd64(bytes, off + 32).unwrap_or(0),
            memsz: rd64(bytes, off + 40).unwrap_or(0),
        };
        match p_type {
            1 => loads.push(seg), // PT_LOAD
            2 => dynamic = Some((seg.offset, seg.filesz)), // PT_DYNAMIC
            3 => {
                return Err(
                    "dynamically linked ELF (PT_INTERP): needs ld-linux + libc, not yet"
                        .to_string(),
                )
            }
            _ => {} // PT_PHDR/NOTE/GNU_STACK/RELRO/...: no action
        }
    }
    if loads.is_empty() {
        return Err("ELF has no PT_LOAD segments".to_string());
    }

    // ---- Address space + segments ----
    let mut frames: Vec<usize> = Vec::new();
    let result = load_and_spawn(
        bytes, path, args, bias, e_type, e_entry, e_phoff, e_phnum, &loads, dynamic,
        &mut frames,
    );
    if result.is_err() {
        for pa in frames {
            frame_free(pa);
        }
        flush_tlb();
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn load_and_spawn(
    bytes: &[u8],
    path: &str,
    args: &[String],
    bias: u64,
    e_type: u16,
    e_entry: u64,
    e_phoff: usize,
    e_phnum: usize,
    loads: &[Segment],
    dynamic: Option<(u64, u64)>,
    frames: &mut Vec<usize>,
) -> Result<(u64, String), String> {
    let l1 = new_user_address_space(frames).ok_or("out of frames (page tables)")?;
    let mut image_end: u64 = 0;
    let mut exec_pages: Vec<usize> = Vec::new();
    for seg in loads {
        if seg.filesz > seg.memsz {
            return Err("PT_LOAD filesz > memsz".to_string());
        }
        if seg
            .offset
            .checked_add(seg.filesz)
            .map_or(true, |end| end as usize > bytes.len())
        {
            return Err("truncated ELF segment data".to_string());
        }
        let start = bias
            .checked_add(seg.vaddr)
            .ok_or("segment vaddr overflow")?;
        let end = start
            .checked_add(seg.memsz)
            .ok_or("segment size overflow")?;
        if start < USER_BASE as u64 {
            return Err(format!(
                "ET_EXEC segment at {:#x} overlaps the kernel identity map; relink as PIE or above {:#x}",
                start, USER_BASE
            ));
        }
        if end > LINUX_MMAP_BASE {
            return Err("ELF image too large / overlaps mmap arena".to_string());
        }
        let writable = seg.flags & 2 != 0;
        let executable = seg.flags & 1 != 0;
        // Map every page of [start, end); frames are zeroed, so the
        // memsz > filesz tail (BSS) is already correct.
        let mut va = align_down(start, PAGE_SIZE as u64);
        while va < end {
            let (pa, _) = ensure_user_page(l1, va, writable, executable, frames)
                .ok_or("out of frames (segment)")?;
            if executable && !exec_pages.contains(&pa) {
                exec_pages.push(pa);
            }
            va += PAGE_SIZE as u64;
        }
        // Copy the file-backed part.
        let file_bytes = &bytes[seg.offset as usize..(seg.offset + seg.filesz) as usize];
        if !file_bytes.is_empty() && !write_as(l1, start, file_bytes) {
            return Err("segment copy failed".to_string());
        }
        image_end = image_end.max(end);
    }

    // ---- Relocations (static-pie): R_AARCH64_RELATIVE / RELR ----
    if let Some((dyn_off, dyn_sz)) = dynamic {
        apply_relocations(bytes, loads, bias, l1, dyn_off, dyn_sz)?;
    }

    let entry = bias + e_entry;
    match user_translate(l1 as u64, entry) {
        Some(p) if p.executable => {}
        _ => return Err(format!("entry point {:#x} is not in an executable segment", entry)),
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
    // AT_PHDR: where the program headers landed in memory, if a
    // PT_LOAD covers them (the usual layout).
    let mut phdr_va = 0u64;
    for seg in loads {
        let (o, f) = (seg.offset, seg.filesz);
        if (e_phoff as u64) >= o && (e_phoff as u64) < o + f {
            phdr_va = bias + seg.vaddr + (e_phoff as u64 - o);
        }
    }
    let sp = build_stack(l1, path, args, entry, phdr_va, e_phnum, pid)?;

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
            enosys_logged: Vec::new(),
            rng: cntvct() ^ (pid << 32) ^ 0x9e37_79b9_7f4a_7c15,
        });
    }
    let mut uart = Uart;
    if !sched_spawn_inner(
        "linux",
        entry,
        0,
        0,
        pid,
        sp,
        l1 as u64,
        PROFILE_LINUX,
        &mut uart,
    ) {
        // Hand the frames back to the caller's cleanup path.
        if let Some(p) = proc() {
            *frames = core::mem::take(&mut p.frames);
        }
        unsafe { *(&raw mut LINUX) = None };
        return Err("could not spawn Linux process (task table / frames)".to_string());
    }
    let kind = if e_type == 3 { "ET_DYN (PIE)" } else { "ET_EXEC" };
    let info = format!(
        "{} aarch64, {} PT_LOAD, entry {:#x}, bias {:#x}, stack {:#x}",
        kind,
        loads.len(),
        entry,
        bias,
        sp
    );
    kprintln!("[linux] loaded {} pid {}: {}", path, pid, info);
    Ok((pid, info))
}

/// Apply R_AARCH64_RELATIVE relocations from PT_DYNAMIC (RELA and
/// packed RELR forms). This is what a static-pie libc _start would
/// do for itself; doing it in the loader also covers freestanding
/// PIEs. Writes go through frame PAs, so RELRO pages are fine.
fn apply_relocations(
    bytes: &[u8],
    loads: &[Segment],
    bias: u64,
    l1: usize,
    dyn_off: u64,
    dyn_sz: u64,
) -> Result<(), String> {
    let (mut rela, mut rela_sz, mut rela_ent) = (0u64, 0u64, 24u64);
    let (mut relr, mut relr_sz) = (0u64, 0u64);
    let mut off = dyn_off as usize;
    let dyn_end = (dyn_off + dyn_sz) as usize;
    while off + 16 <= dyn_end && off + 16 <= bytes.len() {
        let tag = rd64(bytes, off).unwrap_or(0) as i64;
        let val = rd64(bytes, off + 8).unwrap_or(0);
        match tag {
            0 => break,                    // DT_NULL
            1 => return Err("ELF needs shared libraries (DT_NEEDED), not yet".to_string()),
            7 => rela = val,               // DT_RELA
            8 => rela_sz = val,            // DT_RELASZ
            9 => rela_ent = val,           // DT_RELAENT
            35 => relr = val,              // DT_RELR
            36 => relr_sz = val,           // DT_RELRSZ
            _ => {}
        }
        off += 16;
    }
    // vaddr -> file offset, for reading the relocation tables.
    let file_off = |vaddr: u64| -> Option<usize> {
        for seg in loads {
            if vaddr >= seg.vaddr && vaddr < seg.vaddr + seg.filesz {
                return Some((seg.offset + (vaddr - seg.vaddr)) as usize);
            }
        }
        None
    };
    if rela_sz > 0 {
        if rela_ent != 24 {
            return Err("unsupported DT_RELAENT".to_string());
        }
        let base = file_off(rela).ok_or("DT_RELA not in file")?;
        let mut i = 0u64;
        while i + 24 <= rela_sz {
            let e = base + i as usize;
            let r_offset = rd64(bytes, e).ok_or("truncated RELA")?;
            let r_info = rd64(bytes, e + 8).ok_or("truncated RELA")?;
            let r_addend = rd64(bytes, e + 16).ok_or("truncated RELA")?;
            if r_info & 0xffff_ffff != 1027 {
                return Err(format!(
                    "unsupported relocation type {} (only R_AARCH64_RELATIVE)",
                    r_info & 0xffff_ffff
                ));
            }
            let value = (bias + r_addend).to_le_bytes();
            if !write_as(l1, bias + r_offset, &value) {
                return Err("relocation target not mapped".to_string());
            }
            i += 24;
        }
    }
    if relr_sz > 0 {
        // RELR: address words set the cursor, odd words are bitmaps
        // of the following 63 slots. Each slot gets += bias.
        let base = file_off(relr).ok_or("DT_RELR not in file")?;
        let mut cursor = 0u64;
        let mut i = 0u64;
        while i + 8 <= relr_sz {
            let word = rd64(bytes, base + i as usize).ok_or("truncated RELR")?;
            if word & 1 == 0 {
                cursor = word;
                relr_apply(l1, bias, cursor)?;
                cursor += 8;
            } else {
                let mut bits = word >> 1;
                let mut slot = cursor;
                while bits != 0 {
                    if bits & 1 != 0 {
                        relr_apply(l1, bias, slot)?;
                    }
                    bits >>= 1;
                    slot += 8;
                }
                cursor += 63 * 8;
            }
            i += 8;
        }
    }
    Ok(())
}

fn relr_apply(l1: usize, bias: u64, vaddr: u64) -> Result<(), String> {
    let va = bias + vaddr;
    let page = user_translate(l1 as u64, va).ok_or("RELR target not mapped")?;
    let pa = page.pa + (va as usize & (PAGE_SIZE - 1));
    unsafe {
        let cur = read_volatile(pa as *const u64);
        write_volatile(pa as *mut u64, cur + bias);
    }
    Ok(())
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
        (7, 0),                    // AT_BASE (no interpreter)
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
    if fd != 1 && fd != 2 {
        // ramfs files are read-only; anything else is not open.
        let is_open = proc().map_or(false, |p| {
            fd >= 3 && p.fds.get((fd - 3) as usize).map_or(false, |f| f.is_some())
        });
        return if is_open { EROFS } else { EBADF };
    }
    let mut done = 0u64;
    let mut chunk = [0u8; 1024];
    while done < len {
        let n = core::cmp::min(chunk.len() as u64, len - done) as usize;
        if !copy_from_user(&mut chunk[..n], ptr + done) {
            return if done > 0 { done as i64 } else { EFAULT };
        }
        let mut uart = Uart;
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
    len as i64
}

fn linux_read(fd: u64, ptr: u64, len: u64) -> i64 {
    if fd == 0 {
        // Stdin: buffered bytes if any were attached (none yet from
        // the shell), otherwise EOF — never block the desktop.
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
    let (path, pos) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.path.clone(), f.pos))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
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

fn linux_openat(dirfd: u64, path_ptr: u64, flags: u64) -> i64 {
    let raw = match copy_cstr(path_ptr, 256) {
        Some(s) => s,
        None => return EFAULT,
    };
    if flags & 0b11 != 0 {
        return EROFS; // O_WRONLY/O_RDWR: ramfs via Linux is read-only for now
    }
    let path = if raw.starts_with('/') {
        crate::ramfs::normalize(&raw)
    } else if dirfd == (-100i64) as u64 {
        crate::ramfs::normalize(&format!("/{}", raw)) // AT_FDCWD = ramfs root
    } else {
        return EBADF; // relative to a directory fd: no directories yet
    };
    if crate::ramfs::ramfs().read(&path).is_none() {
        return ENOENT;
    }
    match proc() {
        Some(p) => {
            for (i, slot) in p.fds.iter_mut().enumerate() {
                if slot.is_none() {
                    *slot = Some(OpenFile { path, pos: 0 });
                    return (i + 3) as i64;
                }
            }
            p.fds.push(Some(OpenFile { path, pos: 0 }));
            (p.fds.len() + 2) as i64
        }
        None => ENOSYS,
    }
}

fn linux_fstat(fd: u64, buf: u64) -> i64 {
    // struct stat (aarch64 asm-generic), 128 bytes.
    let mut st = [0u8; 128];
    let (mode, size): (u32, u64) = if fd <= 2 {
        (0o020666, 0) // S_IFCHR | 0666: the terminal
    } else {
        let path = match proc().and_then(|p| {
            p.fds
                .get((fd - 3) as usize)
                .and_then(|f| f.as_ref())
                .map(|f| f.path.clone())
        }) {
            Some(v) => v,
            None => return EBADF,
        };
        let size = crate::ramfs::ramfs()
            .read(&path)
            .map(|b| b.len() as u64)
            .unwrap_or(0);
        (0o100444, size) // S_IFREG | 0444
    };
    st[0..8].copy_from_slice(&1u64.to_le_bytes()); // st_dev
    st[8..16].copy_from_slice(&(fd + 1).to_le_bytes()); // st_ino
    st[16..20].copy_from_slice(&mode.to_le_bytes()); // st_mode
    st[20..24].copy_from_slice(&1u32.to_le_bytes()); // st_nlink
    st[48..56].copy_from_slice(&size.to_le_bytes()); // st_size
    st[56..60].copy_from_slice(&4096u32.to_le_bytes()); // st_blksize
    if copy_to_user(buf, &st) {
        0
    } else {
        EFAULT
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
        160 => linux_uname(a0),                          // uname
        172 => proc().map_or(1, |p| p.pid as i64),       // getpid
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
    let (path, pos) = match proc().and_then(|p| {
        p.fds
            .get((fd - 3) as usize)
            .and_then(|f| f.as_ref())
            .map(|f| (f.path.clone(), f.pos))
    }) {
        Some(v) => v,
        None => return EBADF,
    };
    let size = crate::ramfs::ramfs()
        .read(&path)
        .map(|b| b.len() as i64)
        .unwrap_or(0);
    let new_pos = match whence {
        0 => offset,              // SEEK_SET
        1 => pos as i64 + offset, // SEEK_CUR
        2 => size + offset,       // SEEK_END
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
