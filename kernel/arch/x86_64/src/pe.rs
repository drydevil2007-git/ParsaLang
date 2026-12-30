//! Milestone 26: realistic PE32+ loader for the Windows profile.
//!
//! Extends the M22 ring-0 stub: PE32+ executables and DLLs load into
//! the ring-3 user address space (`usermode.rs`), sections get
//! per-page RX/RW/NX permissions, base relocations (DIR64) are
//! applied when an image is not at its preferred base, imports are
//! resolved from built-in Win32 API DLLs (kernel32/user32, served by
//! `syscall` stubs) and from real PE DLL fixtures loaded with their
//! own export tables (`parsa_ui.dll`). The exe runs at CPL3; Win32
//! calls enter the kernel through `syscall`, and user32 window APIs
//! map onto the x86_64 desktop window manager (`desktop.rs`).
//! Honest limits: no ordinal imports, no forwarded exports, no TLS,
//! no DllMain call, WndProc is not invoked by DispatchMessageW.

use crate::kprintln;
use crate::usermode::{self, UserFrame};
use crate::{desktop, TICKS};
use core::arch::asm;
use core::fmt::Write;
use core::sync::atomic::Ordering;

static HELLO_EXE: &[u8] = include_bytes!("../../../../apps/hello-windows/hello.exe");
static WINGUI_EXE: &[u8] = include_bytes!("../../../../apps/hello-windows/wingui.exe");
static ISOLATION_EXE: &[u8] = include_bytes!("../../../../apps/hello-windows/isolation.exe");
static PARSA_UI_DLL: &[u8] = include_bytes!("../../../../apps/hello-windows/parsa_ui.dll");

const SYS_WRITE_CONSOLE_A: u32 = 0;
const SYS_GET_STD_HANDLE: u32 = 1;
const SYS_EXIT_PROCESS: u32 = 2;
const SYS_GET_TICK_COUNT: u32 = 3;
const SYS_CREATE_WINDOW_EX_W: u32 = 4;
const SYS_SHOW_WINDOW: u32 = 5;
const SYS_UPDATE_WINDOW: u32 = 6;
const SYS_GET_MESSAGE_W: u32 = 7;
const SYS_DISPATCH_MESSAGE_W: u32 = 8;
const SYS_POST_QUIT_MESSAGE: u32 = 9;
const SYS_DEF_WINDOW_PROC_W: u32 = 10;
const SYS_TEXT_OUT_W: u32 = 11;
const SYS_MESSAGE_BOX_W: u32 = 12;
const SYS_BEGIN_PAINT: u32 = 13;
const SYS_END_PAINT: u32 = 14;
const SYS_GET_CLIENT_RECT: u32 = 15;
const SYS_INVALIDATE_RECT: u32 = 16;
const SYS_SET_WINDOW_TEXT_W: u32 = 17;
const SYS_DESTROY_WINDOW: u32 = 18;
const SYS_SLEEP: u32 = 19;
const SYS_GET_MODULE_HANDLE_W: u32 = 20;
const SYS_GET_SYSTEM_METRICS: u32 = 21;
const SYS_COUNT: u32 = 22;

static mut CURRENT_HWND: u64 = 1;

const MAX_DLLS: usize = 4;
const MAX_EXPORTS: usize = 16;

struct LoadedDll {
    name: [u8; 32],
    name_len: usize,
    exports: [[u8; 40]; MAX_EXPORTS],
    export_lens: [usize; MAX_EXPORTS],
    export_vas: [u64; MAX_EXPORTS],
    count: usize,
}
static mut DLLS: [LoadedDll; MAX_DLLS] = [const { LoadedDll::new() }; MAX_DLLS];
static mut DLL_COUNT: usize = 0;

impl LoadedDll {
    const fn new() -> Self {
        LoadedDll {
            name: [0; 32],
            name_len: 0,
            exports: [[0; 40]; MAX_EXPORTS],
            export_lens: [0; MAX_EXPORTS],
            export_vas: [0; MAX_EXPORTS],
            count: 0,
        }
    }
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

struct PeHeader {
    image_base: u64,
    size_of_image: usize,
    size_of_headers: usize,
    entry_rva: usize,
    nsections: usize,
    opt: usize,
    sec_base: usize,
    is_dll: bool,
}

fn parse_pe(bytes: &[u8]) -> Result<PeHeader, &'static str> {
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
    let characteristics = u16le(bytes, coff + 18).ok_or("truncated COFF")?;
    let opt = coff + 20;
    if u16le(bytes, opt) != Some(0x20B) {
        return Err("not PE32+");
    }
    let entry_rva = u32le(bytes, opt + 16).ok_or("truncated optional header")? as usize;
    let image_base = u64le(bytes, opt + 24).ok_or("truncated optional header")?;
    let size_of_image = u32le(bytes, opt + 56).ok_or("truncated optional header")? as usize;
    let size_of_headers = u32le(bytes, opt + 60).ok_or("truncated optional header")? as usize;
    if size_of_image == 0 || size_of_image > 4 * 1024 * 1024 {
        return Err("image too large for user region");
    }
    let sec_base = opt + opt_size;
    if bytes.len() < sec_base + nsections * 40 {
        return Err("truncated section table");
    }
    Ok(PeHeader {
        image_base,
        size_of_image,
        size_of_headers,
        entry_rva,
        nsections,
        opt,
        sec_base,
        is_dll: characteristics & 0x2000 != 0,
    })
}

fn data_dir(bytes: &[u8], opt: usize, index: usize) -> (usize, usize) {
    let count = u32le(bytes, opt + 108).unwrap_or(0) as usize;
    if index >= count || index >= 16 {
        return (0, 0);
    }
    let off = opt + 112 + index * 8;
    (
        u32le(bytes, off).unwrap_or(0) as usize,
        u32le(bytes, off + 4).unwrap_or(0) as usize,
    )
}

/// Loaded image memory: frames are contiguous from the pool, so a
/// plain slice covers the whole image while it is being prepared.
struct Image {
    base_va: u64,
    mem_ptr: *mut u8,
    len: usize,
}

impl Image {
    fn r16(&self, rva: usize) -> Option<u16> {
        if rva + 2 > self.len { return None; }
        Some(unsafe { u16::from_le_bytes([*self.mem_ptr.add(rva), *self.mem_ptr.add(rva + 1)]) })
    }
    fn r32(&self, rva: usize) -> Option<u32> {
        if rva + 4 > self.len { return None; }
        let mut b = [0u8; 4];
        for i in 0..4 { b[i] = unsafe { *self.mem_ptr.add(rva + i) }; }
        Some(u32::from_le_bytes(b))
    }
    fn r64(&self, rva: usize) -> Option<u64> {
        if rva + 8 > self.len { return None; }
        let mut b = [0u8; 8];
        for i in 0..8 { b[i] = unsafe { *self.mem_ptr.add(rva + i) }; }
        Some(u64::from_le_bytes(b))
    }
    fn w32(&mut self, rva: usize, v: u32) {
        if rva + 4 <= self.len {
            let b = v.to_le_bytes();
            for i in 0..4 { unsafe { *self.mem_ptr.add(rva + i) = b[i]; } }
        }
    }
    fn w64(&mut self, rva: usize, v: u64) {
        if rva + 8 <= self.len {
            let b = v.to_le_bytes();
            for i in 0..8 { unsafe { *self.mem_ptr.add(rva + i) = b[i]; } }
        }
    }
    fn cstr(&self, rva: usize) -> Option<&str> {
        if rva >= self.len { return None; }
        let slice = unsafe { core::slice::from_raw_parts(self.mem_ptr.add(rva), self.len - rva) };
        let end = slice.iter().position(|&c| c == 0)?;
        core::str::from_utf8(&slice[..end]).ok()
    }
}

/// Allocate frames and map `base_va` with per-page permissions
/// derived from the section table (bit0 write, bit1 execute).
fn map_image(base_va: u64, bytes: &[u8], hdr: &PeHeader) -> Result<Image, &'static str> {
    let pages = (hdr.size_of_image + 4095) / 4096;
    let mut flags = [0u8; 1024];
    if pages > flags.len() {
        return Err("image has too many pages");
    }
    // Headers page: read-only, non-executable.
    flags[0] = 0;
    for i in 1..pages {
        flags[i] = 1; // writable data by default
    }
    for i in 0..hdr.nsections {
        let s = hdr.sec_base + i * 40;
        let vsize = u32le(bytes, s + 8).ok_or("truncated section")? as usize;
        let vaddr = u32le(bytes, s + 12).ok_or("truncated section")? as usize;
        let raw_size = u32le(bytes, s + 16).ok_or("truncated section")? as usize;
        let chars = u32le(bytes, s + 36).ok_or("truncated section")?;
        let span = vsize.max(raw_size);
        let first = vaddr / 4096;
        let last = ((vaddr + span + 4095) / 4096).min(pages);
        let exec = chars & 0x2000_0000 != 0;
        let write = chars & 0x8000_0000 != 0;
        for f in flags.iter_mut().take(last).skip(first) {
            *f = 0;
            if exec { *f |= 2; }
            if write && !exec { *f |= 1; }
            if exec && write { *f |= 3; }
        }
    }
    let mut first_pa = 0u64;
    for i in 0..pages {
        let pa = usermode::alloc_frame().ok_or("out of user memory")?;
        if i == 0 {
            first_pa = pa;
        }
        let f = flags[i];
        if !usermode::map_page(base_va + (i as u64) * 4096, pa, f & 1 != 0, f & 2 != 0) {
            return Err("cannot map user page");
        }
    }
    let mem = first_pa as *mut u8;
    unsafe {
        core::ptr::write_bytes(mem, 0, pages * 4096);
        let hcopy = hdr.size_of_headers.min(bytes.len()).min(pages * 4096);
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), mem, hcopy);
        for i in 0..hdr.nsections {
            let s = hdr.sec_base + i * 40;
            let vaddr = u32le(bytes, s + 12).ok_or("truncated section")? as usize;
            let raw_size = u32le(bytes, s + 16).ok_or("truncated section")? as usize;
            let raw_ptr = u32le(bytes, s + 20).ok_or("truncated section")? as usize;
            let copy = raw_size.min(bytes.len().saturating_sub(raw_ptr));
            if vaddr + copy > pages * 4096 {
                return Err("section outside image buffer");
            }
            core::ptr::copy_nonoverlapping(bytes.as_ptr().add(raw_ptr), mem.add(vaddr), copy);
        }
    }
    Ok(Image { base_va, mem_ptr: mem, len: pages * 4096 })
}

fn apply_relocations(img: &mut Image, bytes: &[u8], hdr: &PeHeader) -> Result<usize, &'static str> {
    let delta = img.base_va.wrapping_sub(hdr.image_base);
    let (reloc_rva, reloc_size) = data_dir(bytes, hdr.opt, 5);
    if delta == 0 || reloc_rva == 0 {
        return Ok(0);
    }
    let mut pos = reloc_rva;
    let end = reloc_rva + reloc_size;
    let mut count = 0usize;
    while pos + 8 <= end {
        let page_rva = img.r32(pos).ok_or("bad reloc block")? as usize;
        let block_size = img.r32(pos + 4).ok_or("bad reloc block")? as usize;
        if block_size < 8 || pos + block_size > end {
            return Err("bad relocation block size");
        }
        let entries = (block_size - 8) / 2;
        for e in 0..entries {
            let ent = img.r16(pos + 8 + e * 2).ok_or("bad reloc entry")?;
            let kind = ent >> 12;
            let off = (ent & 0xfff) as usize;
            match kind {
                0 => {}
                10 => {
                    let rva = page_rva + off;
                    let v = img.r64(rva).ok_or("reloc outside image")?;
                    img.w64(rva, v.wrapping_add(delta));
                    count += 1;
                }
                _ => return Err("unsupported relocation type"),
            }
        }
        pos += block_size;
    }
    Ok(count)
}

fn strip_dll(s: &str) -> &str {
    let base = s.rsplit(['\\', '/']).next().unwrap_or(s);
    base.strip_suffix(".dll")
        .or_else(|| base.strip_suffix(".DLL"))
        .unwrap_or(base)
}

fn dll_matches(name: &str, want: &str) -> bool {
    strip_dll(name).eq_ignore_ascii_case(strip_dll(want))
}

fn builtin_lookup(dll: &str, func: &str) -> Option<u32> {
    let base = dll.rsplit(['\\', '/']).next().unwrap_or(dll);
    let name = base
        .strip_suffix(".dll")
        .or_else(|| base.strip_suffix(".DLL"))
        .unwrap_or(base);
    if name.eq_ignore_ascii_case("kernel32") {
        return match func {
            "WriteConsoleA" => Some(SYS_WRITE_CONSOLE_A),
            "GetStdHandle" => Some(SYS_GET_STD_HANDLE),
            "ExitProcess" => Some(SYS_EXIT_PROCESS),
            "GetTickCount" => Some(SYS_GET_TICK_COUNT),
            "Sleep" => Some(SYS_SLEEP),
            "GetModuleHandleW" => Some(SYS_GET_MODULE_HANDLE_W),
            _ => None,
        };
    }
    if name.eq_ignore_ascii_case("user32") {
        return match func {
            "CreateWindowExW" => Some(SYS_CREATE_WINDOW_EX_W),
            "ShowWindow" => Some(SYS_SHOW_WINDOW),
            "UpdateWindow" => Some(SYS_UPDATE_WINDOW),
            "GetMessageW" => Some(SYS_GET_MESSAGE_W),
            "DispatchMessageW" => Some(SYS_DISPATCH_MESSAGE_W),
            "PostQuitMessage" => Some(SYS_POST_QUIT_MESSAGE),
            "DefWindowProcW" => Some(SYS_DEF_WINDOW_PROC_W),
            "TextOutW" => Some(SYS_TEXT_OUT_W),
            "MessageBoxW" => Some(SYS_MESSAGE_BOX_W),
            "BeginPaint" => Some(SYS_BEGIN_PAINT),
            "EndPaint" => Some(SYS_END_PAINT),
            "GetClientRect" => Some(SYS_GET_CLIENT_RECT),
            "InvalidateRect" => Some(SYS_INVALIDATE_RECT),
            "SetWindowTextW" => Some(SYS_SET_WINDOW_TEXT_W),
            "DestroyWindow" => Some(SYS_DESTROY_WINDOW),
            "GetSystemMetrics" => Some(SYS_GET_SYSTEM_METRICS),
            _ => None,
        };
    }
    None
}

fn lookup_loaded_dll(dll: &str, func: &str) -> Option<u64> {
    unsafe {
        for d in 0..DLL_COUNT {
            let entry = &DLLS[d];
            let name = core::str::from_utf8(&entry.name[..entry.name_len]).ok()?;
            if !dll_matches(dll, name) {
                continue;
            }
            for i in 0..entry.count {
                let ename = core::str::from_utf8(&entry.exports[i][..entry.export_lens[i]]).ok()?;
                if ename == func {
                    return Some(entry.export_vas[i]);
                }
            }
        }
    }
    None
}

fn resolve_import(dll: &str, func: &str) -> Option<u64> {
    if let Some(id) = builtin_lookup(dll, func) {
        return Some(usermode::stub_for(id));
    }
    lookup_loaded_dll(dll, func)
}

fn resolve_imports(img: &mut Image, bytes: &[u8], hdr: &PeHeader, who: &str) -> Result<usize, &'static str> {
    let (import_rva, _) = data_dir(bytes, hdr.opt, 1);
    if import_rva == 0 {
        return Ok(0);
    }
    let mut desc = import_rva;
    let mut resolved = 0usize;
    loop {
        let ilt_rva = img.r32(desc).ok_or("bad import descriptor")? as usize;
        let name_rva = img.r32(desc + 12).ok_or("bad import descriptor")? as usize;
        let iat_rva = img.r32(desc + 16).ok_or("bad import descriptor")? as usize;
        if ilt_rva == 0 && name_rva == 0 && iat_rva == 0 {
            break;
        }
        let mut dll_buf = [0u8; 48];
        let dll_len = {
            let d = img.cstr(name_rva).ok_or("bad import dll name")?;
            let n = d.len().min(47);
            dll_buf[..n].copy_from_slice(&d.as_bytes()[..n]);
            n
        };
        let dll = core::str::from_utf8(&dll_buf[..dll_len]).unwrap_or("?");
        let mut thunk = if ilt_rva != 0 { ilt_rva } else { iat_rva };
        let mut slot = iat_rva;
        loop {
            let val = img.r64(thunk).ok_or("bad import thunk")?;
            if val == 0 {
                break;
            }
            if val & (1u64 << 63) != 0 {
                return Err("ordinal imports unsupported");
            }
            let fname = img.cstr(val as usize + 2).ok_or("bad import name")?;
            let target = match resolve_import(dll, fname) {
                Some(t) => t,
                None => {
                    kprintln!("[pe] {}: unsupported import {}!{}", who, dll, fname);
                    return Err("unsupported Win32 import");
                }
            };
            img.w64(slot, target);
            resolved += 1;
            thunk += 8;
            slot += 8;
        }
        desc += 20;
    }
    Ok(resolved)
}

fn load_dll(bytes: &[u8], load_name: &str, load_base: u64) -> Result<(), &'static str> {
    let hdr = parse_pe(bytes)?;
    if !hdr.is_dll {
        return Err("not a DLL");
    }
    let mut img = map_image(load_base, bytes, &hdr)?;
    let relocs = apply_relocations(&mut img, bytes, &hdr)?;
    let imports = resolve_imports(&mut img, bytes, &hdr, load_name)?;

    // Register exports before any dependent image resolves them.
    let (exp_rva, exp_size) = data_dir(bytes, hdr.opt, 0);
    if exp_rva == 0 {
        return Err("DLL has no export directory");
    }
    let nfuncs = img.r32(exp_rva + 0x14).ok_or("bad export dir")?;
    let nnames = img.r32(exp_rva + 0x18).ok_or("bad export dir")? as usize;
    let funcs_rva = img.r32(exp_rva + 0x1c).ok_or("bad export dir")? as usize;
    let names_rva = img.r32(exp_rva + 0x20).ok_or("bad export dir")? as usize;
    let ords_rva = img.r32(exp_rva + 0x24).ok_or("bad export dir")? as usize;
    let slot = unsafe {
        if DLL_COUNT >= MAX_DLLS {
            return Err("too many DLLs loaded");
        }
        DLL_COUNT
    };
    unsafe {
        let entry = &mut DLLS[slot];
        *entry = LoadedDll::new();
        let n = load_name.len().min(31);
        entry.name[..n].copy_from_slice(&load_name.as_bytes()[..n]);
        entry.name_len = n;
        let mut count = 0usize;
        for i in 0..nnames.min(MAX_EXPORTS) {
            let name_rva = img.r32(names_rva + i * 4).ok_or("bad export name")? as usize;
            let ord = img.r16(ords_rva + i * 2).ok_or("bad export ordinal")? as usize;
            if ord >= nfuncs as usize {
                continue;
            }
            let func_rva = img.r32(funcs_rva + ord * 4).ok_or("bad export function")? as usize;
            if func_rva >= exp_rva && func_rva < exp_rva + exp_size {
                return Err("forwarded exports unsupported");
            }
            let ename = img.cstr(name_rva).ok_or("bad export name string")?;
            let m = ename.len().min(39);
            entry.exports[count][..m].copy_from_slice(&ename.as_bytes()[..m]);
            entry.export_lens[count] = m;
            entry.export_vas[count] = load_base + func_rva as u64;
            count += 1;
        }
        entry.count = count;
        DLL_COUNT = slot + 1;
    }
    kprintln!(
        "[pe] loaded DLL {} at {:#x} (preferred {:#x}, {} DIR64 relocs, {} imports, {} exports)",
        load_name, load_base, hdr.image_base, relocs, imports, nnames.min(MAX_EXPORTS)
    );
    Ok(())
}

fn run_pe_user(bytes: &[u8], name: &str) -> Result<(i32, bool), &'static str> {
    usermode::user_reset();
    desktop::reset_app();
    unsafe { DLL_COUNT = 0; CURRENT_HWND = 1; }
    if !usermode::build_stubs(SYS_COUNT) {
        return Err("cannot map syscall stub page");
    }
    if !usermode::map_stack() {
        return Err("cannot map user stack");
    }
    load_dll(PARSA_UI_DLL, "parsa_ui.dll", usermode::DLL_VA)?;

    let hdr = parse_pe(bytes)?;
    let mut img = map_image(usermode::IMAGE_VA, bytes, &hdr)?;
    let relocs = apply_relocations(&mut img, bytes, &hdr)?;
    let imports = resolve_imports(&mut img, bytes, &hdr, name)?;
    if hdr.entry_rva == 0 || hdr.entry_rva >= hdr.size_of_image {
        return Err("bad entry point");
    }
    let entry = usermode::IMAGE_VA + hdr.entry_rva as u64;
    kprintln!(
        "[pe] {} loaded at {:#x} for ring 3: entry {:#x}, {} sections, image {} bytes, {} imports, {} relocs",
        name, usermode::IMAGE_VA, entry, hdr.nsections, hdr.size_of_image, imports, relocs
    );
    let stack_top = usermode::STACK_VA + usermode::STACK_SIZE as u64;
    let user_rsp = stack_top - 8;
    usermode::write_u64(user_rsp, 0);
    let (code, killed) = usermode::run_user(entry, user_rsp);
    desktop::reset_app();
    desktop::redraw();
    Ok((code, killed))
}

fn run_and_report(bytes: &[u8], name: &str) {
    match run_pe_user(bytes, name) {
        Ok((code, killed)) => {
            if killed {
                kprintln!("[pe] {} killed (exit code {:#x})", name, code as u32);
            } else {
                kprintln!("[pe] {} exited with code {}", name, code);
            }
        }
        Err(e) => kprintln!("[pe] {} failed: {}", name, e),
    }
}

/// Boot-time Windows-profile demo: console hello, isolation probe,
/// then the GUI app (window + message loop; exits on Enter).
pub(crate) fn run_all() {
    run_and_report(HELLO_EXE, "hello.exe");
    run_and_report(ISOLATION_EXE, "isolation.exe");
    run_and_report(WINGUI_EXE, "wingui.exe");
}

// --- Syscall dispatch ---

fn stack_arg(frame: &UserFrame, index: usize) -> Option<u64> {
    if index < 4 {
        return None;
    }
    let off = 0x28 + ((index - 4) as u64) * 8;
    usermode::read_u64(frame.rsp + off)
}

fn read_utf16_into(va: u64, out: &mut [u8]) -> usize {
    usermode::read_utf16(va, out).unwrap_or(0)
}

#[no_mangle]
pub extern "C" fn syscall_dispatch_rust(frame: *mut UserFrame) -> u64 {
    let f = unsafe { &*frame };
    let id = f.rax as u32;
    let a1 = f.r10;
    let a2 = f.rdx;
    let a3 = f.r8;
    let a4 = f.r9;
    match id {
        SYS_WRITE_CONSOLE_A => {
            let buf = a2;
            let len = a3.min(4096) as usize;
            if len > 0 && buf < 0x10000 {
                kprintln!("[win32] WriteConsoleA rejected invalid user pointer {:#x}", buf);
                return 0;
            }
            let mut tmp = [0u8; 1024];
            let n = len.min(tmp.len());
            if n > 0 && !usermode::copy_from_user(buf, &mut tmp[..n]) {
                kprintln!("[win32] WriteConsoleA rejected invalid user pointer {:#x}", buf);
                return 0;
            }
            let text = core::str::from_utf8(&tmp[..n]).unwrap_or("<non-utf8>");
            for line in text.lines() {
                kprintln!("[win32] {}", line);
            }
            if a4 != 0 {
                usermode::write_u32(a4, n as u32);
            }
            1
        }
        SYS_GET_STD_HANDLE => 1,
        SYS_EXIT_PROCESS => {
            let code = a1 as u32 as i32;
            kprintln!("[pe] ExitProcess({})", code);
            usermode::leave(code, false)
        }
        SYS_GET_TICK_COUNT => TICKS.load(Ordering::Relaxed) * 10,
        SYS_CREATE_WINDOW_EX_W => {
            let mut title = [0u8; 128];
            let n = read_utf16_into(a3, &mut title);
            let title = core::str::from_utf8(&title[..n]).unwrap_or("Window");
            let x = stack_arg(f, 4).unwrap_or(300) as usize;
            let y = stack_arg(f, 5).unwrap_or(100) as usize;
            let w = stack_arg(f, 6).unwrap_or(560) as usize;
            let h = stack_arg(f, 7).unwrap_or(320) as usize;
            let hwnd = desktop::win_create(title, x, y, w, h);
            unsafe { CURRENT_HWND = hwnd; }
            kprintln!(
                "[win32] CreateWindowExW \"{}\" at {},{} {}x{} -> hwnd {}",
                title, x, y, w, h, hwnd
            );
            hwnd
        }
        SYS_SHOW_WINDOW => {
            desktop::win_show(a1);
            kprintln!("[win32] ShowWindow(hwnd {}, cmd {})", a1, a2);
            1
        }
        SYS_UPDATE_WINDOW => {
            desktop::win_redraw(a1);
            kprintln!("[win32] UpdateWindow(hwnd {})", a1);
            1
        }
        SYS_GET_MESSAGE_W => {
            let msg_ptr = a1;
            loop {
                let mut msg = [0u8; 48];
                if desktop::quit_requested() {
                    msg[8..12].copy_from_slice(&0x12u32.to_le_bytes()); // WM_QUIT
                    usermode::copy_to_user(msg_ptr, &msg);
                    return 0;
                }
                if let Some(c) = desktop::key_pop() {
                    let hwnd = unsafe { CURRENT_HWND };
                    msg[0..8].copy_from_slice(&hwnd.to_le_bytes());
                    msg[8..12].copy_from_slice(&0x102u32.to_le_bytes()); // WM_CHAR
                    msg[16..24].copy_from_slice(&(c as u64).to_le_bytes());
                    msg[24..32].copy_from_slice(&1u64.to_le_bytes());
                    msg[32..36].copy_from_slice(&(TICKS.load(Ordering::Relaxed) as u32 * 10).to_le_bytes());
                    if !usermode::copy_to_user(msg_ptr, &msg) {
                        kprintln!("[win32] GetMessageW rejected invalid msg pointer {:#x}", msg_ptr);
                        return 0;
                    }
                    return 1;
                }
                unsafe {
                    asm!("sti");
                    asm!("hlt");
                    asm!("cli");
                }
                crate::usb::poll();
            }
        }
        SYS_DISPATCH_MESSAGE_W => {
            let msg = usermode::read_u32(a1 + 8).unwrap_or(0);
            kprintln!("[win32] DispatchMessageW msg=0x{:x}", msg);
            0
        }
        SYS_POST_QUIT_MESSAGE => {
            desktop::request_quit();
            kprintln!("[win32] PostQuitMessage({})", a1 as i32);
            0
        }
        SYS_DEF_WINDOW_PROC_W => 0,
        SYS_TEXT_OUT_W => {
            let hdc = a1;
            let x = a2;
            let y = a3;
            let str_va = a4;
            let len = stack_arg(f, 4).unwrap_or(0);
            let mut tmp = [0u8; 256];
            let n = if len > 0 {
                usermode::read_utf16_n(str_va, len, &mut tmp).unwrap_or(0)
            } else {
                usermode::read_utf16(str_va, &mut tmp).unwrap_or(0)
            };
            let text = core::str::from_utf8(&tmp[..n]).unwrap_or("");
            let hwnd = unsafe { CURRENT_HWND };
            desktop::win_text_line(hwnd, y as usize, text);
            kprintln!("[win32] TextOutW hdc={} x={} y={} \"{}\"", hdc, x, y, text);
            1
        }
        SYS_MESSAGE_BOX_W => {
            let mut text = [0u8; 256];
            let tn = read_utf16_into(a2, &mut text);
            let mut cap = [0u8; 128];
            let cn = read_utf16_into(a3, &mut cap);
            let text_s = core::str::from_utf8(&text[..tn]).unwrap_or("");
            let cap_s = core::str::from_utf8(&cap[..cn]).unwrap_or("ParsaOS");
            kprintln!("[win32] MessageBox \"{}\": {}", cap_s, text_s);
            desktop::msgbox(cap_s, text_s);
            1
        }
        SYS_BEGIN_PAINT | SYS_END_PAINT => 1,
        SYS_GET_CLIENT_RECT => {
            let (w, h) = desktop::win_client_size(a1);
            let mut rect = [0u8; 16];
            rect[8..12].copy_from_slice(&(w as u32).to_le_bytes());
            rect[12..16].copy_from_slice(&(h as u32).to_le_bytes());
            usermode::copy_to_user(a2, &rect);
            1
        }
        SYS_INVALIDATE_RECT => {
            desktop::win_redraw(a1);
            1
        }
        SYS_SET_WINDOW_TEXT_W => {
            let mut title = [0u8; 128];
            let n = read_utf16_into(a2, &mut title);
            let title = core::str::from_utf8(&title[..n]).unwrap_or("");
            desktop::win_set_title(a1, title);
            1
        }
        SYS_DESTROY_WINDOW => {
            desktop::win_destroy(a1);
            kprintln!("[win32] DestroyWindow(hwnd {})", a1);
            1
        }
        SYS_SLEEP => 0,
        SYS_GET_MODULE_HANDLE_W => usermode::IMAGE_VA,
        SYS_GET_SYSTEM_METRICS => match a1 as u32 {
            0 => 1280,
            1 => 720,
            _ => 0,
        },
        other => {
            kprintln!("[win32] unimplemented syscall id {}", other);
            0
        }
    }
}
