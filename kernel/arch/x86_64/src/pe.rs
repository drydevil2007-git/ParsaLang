//! Milestone 22: PE32+ loader stub (Windows compatibility profile).
//!
//! Parses a PE32+ x86-64 console executable, maps its sections into
//! a static image buffer, patches the import address table to kernel
//! Win32 stubs (kernel32: WriteConsoleA, GetStdHandle, ExitProcess),
//! and calls the entry point natively (ring 0 for now — no user-mode
//! isolation on x86_64 yet, unlike aarch64 EL0; honest limit).
//! ExitProcess unwinds back to the loader via a saved stack pointer.
//! Unsupported imports fail the load with a named error instead of
//! jumping into the void. No relocations/ASLR, no TLS, no DLLs
//! beyond the stubbed kernel32 surface: enough for a crafted
//! hello.exe (tools/build_hello_exe.py), the first step of the
//! Windows profile in docs/COMPAT.md.

use crate::kprintln;
use core::arch::global_asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicI32, Ordering};

static HELLO_EXE: &[u8] = include_bytes!("../../../../apps/hello-windows/hello.exe");

/// Image buffer sections are mapped into (SizeOfImage must fit).
static mut IMAGE: [u8; 64 * 1024] = [0; 64 * 1024];
static EXIT_CODE: AtomicI32 = AtomicI32::new(0);

global_asm!(r#"
    .section .text
    .global pe_trampoline
pe_trampoline:
    // rdi = entry point. Save rsp so ExitProcess can unwind here;
    // the return address to Rust is at [rsp] when we are called.
    mov [rip + PE_SAVED_RSP], rsp
    sub rsp, 8
    call rdi
    add rsp, 8
    ret
    .global pe_exit_stub
pe_exit_stub:
    // ExitProcess(UINT code) in ecx; never returns to the PE.
    mov [rip + PE_EXIT_CODE], ecx
    mov rsp, [rip + PE_SAVED_RSP]
    ret
    .section .bss
    .global PE_SAVED_RSP
PE_SAVED_RSP: .skip 8
    .global PE_EXIT_CODE
PE_EXIT_CODE: .skip 4
"#);
extern "C" {
    fn pe_trampoline(entry: u64);
    fn pe_exit_stub();
}

/// kernel32!WriteConsoleA(handle, buf, len, written, reserved).
/// The stub ignores the handle and prints to serial + desktop.
extern "win64" fn write_console_a(
    _handle: u64,
    buf: *const u8,
    len: u32,
    written: *mut u32,
    _reserved: u64,
) -> i32 {
    if buf.is_null() {
        return 0;
    }
    let bytes = unsafe { core::slice::from_raw_parts(buf, len as usize) };
    let text = core::str::from_utf8(bytes).unwrap_or("<non-utf8>");
    for line in text.lines() {
        kprintln!("[win32] {}", line);
    }
    crate::desktop::text(64, 220, 2, 0x4ADE80, "Windows profile: hello.exe ran");
    if !written.is_null() {
        unsafe { *written = len };
    }
    1
}

/// kernel32!GetStdHandle(which) -> fake handle.
extern "win64" fn get_std_handle(_which: i32) -> u64 {
    1
}

fn u16le(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32le(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn u64le(b: &[u8], off: usize) -> Option<u64> {
    b.get(off..off + 8)
        .map(|s| u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]))
}
fn cstr(b: &[u8], off: usize) -> Option<&str> {
    let rest = b.get(off..)?;
    let end = rest.iter().position(|&c| c == 0)?;
    core::str::from_utf8(&rest[..end]).ok()
}

/// Load + run a PE32+ image; returns exit code or a named error.
pub(crate) fn run_pe(bytes: &[u8], name: &str) -> Result<i32, &'static str> {
    if bytes.len() < 0x100 || &bytes[0..2] != b"MZ" {
        return Err("bad MZ signature");
    }
    let pe_off = u32le(bytes, 0x3c).ok_or("truncated DOS header")? as usize;
    if bytes.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        return Err("bad PE signature");
    }
    let coff = pe_off + 4;
    let machine = u16le(bytes, coff).ok_or("truncated COFF")?;
    if machine != 0x8664 {
        return Err("not x86-64 PE");
    }
    let nsections = u16le(bytes, coff + 2).ok_or("truncated COFF")? as usize;
    let opt_size = u16le(bytes, coff + 16).ok_or("truncated COFF")? as usize;
    let opt = coff + 20;
    if u16le(bytes, opt) != Some(0x20B) {
        return Err("not PE32+");
    }
    let entry_rva = u32le(bytes, opt + 16).ok_or("truncated optional header")? as usize;
    let size_of_image = u32le(bytes, opt + 56).ok_or("truncated optional header")? as usize;
    let import_rva = u32le(bytes, opt + 112 + 8).unwrap_or(0) as usize;
    if size_of_image > 64 * 1024 || entry_rva >= size_of_image {
        return Err("image too large for loader buffer");
    }
    let image = unsafe { &mut *(&raw mut IMAGE) };
    for b in image.iter_mut() {
        *b = 0;
    }
    // Map sections.
    let sec_base = opt + opt_size;
    for i in 0..nsections {
        let s = sec_base + i * 40;
        let vsize = u32le(bytes, s + 8).ok_or("truncated section")? as usize;
        let vaddr = u32le(bytes, s + 12).ok_or("truncated section")? as usize;
        let raw_size = u32le(bytes, s + 16).ok_or("truncated section")? as usize;
        let raw_ptr = u32le(bytes, s + 20).ok_or("truncated section")? as usize;
        let copy = raw_size.min(vsize.max(raw_size)).min(bytes.len().saturating_sub(raw_ptr));
        if vaddr + copy > image.len() {
            return Err("section outside image buffer");
        }
        image[vaddr..vaddr + copy].copy_from_slice(&bytes[raw_ptr..raw_ptr + copy]);
        let sname = cstr(bytes, s).unwrap_or("?");
        kprintln!(
            "[pe] section {} rva {:#x} vsize {:#x} raw {:#x}",
            sname, vaddr, vsize, raw_size
        );
    }
    // Resolve imports: walk descriptors, patch IAT thunks.
    if import_rva != 0 {
        let mut desc = import_rva;
        loop {
            let ilt_rva = u32le(image, desc).ok_or("bad import descriptor")? as usize;
            let name_rva = u32le(image, desc + 12).ok_or("bad import descriptor")? as usize;
            let iat_rva = u32le(image, desc + 16).ok_or("bad import descriptor")? as usize;
            if ilt_rva == 0 && name_rva == 0 && iat_rva == 0 {
                break;
            }
            let mut dll_buf = [0u8; 32];
            let dll_len = {
                let d = cstr(image, name_rva).unwrap_or("?");
                let n = d.len().min(31);
                dll_buf[..n].copy_from_slice(&d.as_bytes()[..n]);
                n
            };
            let dll = core::str::from_utf8(&dll_buf[..dll_len]).unwrap_or("?");
            kprintln!("[pe] imports from {}", dll);
            let mut thunk = if ilt_rva != 0 { ilt_rva } else { iat_rva };
            let mut slot = iat_rva;
            loop {
                let val = u64le(image, thunk).ok_or("bad import thunk")?;
                if val == 0 {
                    break;
                }
                if val & (1u64 << 63) != 0 {
                    return Err("ordinal imports unsupported");
                }
                let mut name_buf = [0u8; 32];
                let name_len = {
                    let f = cstr(image, val as usize + 2).ok_or("bad import name")?;
                    let n = f.len().min(31);
                    name_buf[..n].copy_from_slice(&f.as_bytes()[..n]);
                    n
                };
                let fname = core::str::from_utf8(&name_buf[..name_len]).unwrap_or("?");
                let stub: u64 = match fname {
                    "WriteConsoleA" => write_console_a as *const () as u64,
                    "GetStdHandle" => get_std_handle as *const () as u64,
                    "ExitProcess" => pe_exit_stub as *const () as u64,
                    _ => {
                        kprintln!("[pe] unsupported import {}!{}", dll, fname);
                        return Err("unsupported Win32 import");
                    }
                };
                kprintln!("[pe]   {} -> stub {:#x}", fname, stub);
                image[slot..slot + 8].copy_from_slice(&stub.to_le_bytes());
                thunk += 8;
                slot += 8;
            }
            desc += 20;
        }
    }
    let entry = image.as_ptr() as u64 + entry_rva as u64;
    kprintln!(
        "[pe] {} loaded: entry {:#x} (rva {:#x}), {} sections, image {} bytes",
        name, entry, entry_rva, nsections, size_of_image
    );
    EXIT_CODE.store(0, Ordering::Relaxed);
    unsafe {
        // Mirror the asm exit-code cell after the call.
        pe_trampoline(entry);
        let code = core::ptr::read_volatile(&raw const EXIT_CODE_CELL);
        EXIT_CODE.store(code, Ordering::Relaxed);
    }
    Ok(EXIT_CODE.load(Ordering::Relaxed))
}

extern "C" {
    #[link_name = "PE_EXIT_CODE"]
    static EXIT_CODE_CELL: i32;
}

/// Boot-time demo: run the embedded crafted hello.exe.
pub(crate) fn run_hello() {
    match run_pe(HELLO_EXE, "hello.exe") {
        Ok(code) => kprintln!("[pe] hello.exe exited with code {}", code),
        Err(e) => kprintln!("[pe] hello.exe failed: {}", e),
    }
}
