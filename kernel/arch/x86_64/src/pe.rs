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
static WINLIB_DLL: &[u8] = include_bytes!("../../../../apps/hello-windows/winlib.dll");
static WINAPP_EXE: &[u8] = include_bytes!("../../../../apps/hello-windows/winapp.exe");
static REALWIN_EXE: &[u8] = include_bytes!("../../../../apps/hello-windows/realwin.exe");
static REALWIN_DLL: &[u8] = include_bytes!("../../../../apps/hello-windows/realwin_dll.dll");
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
const SYS_REGISTER_CLASS_EX_W: u32 = 22;
const SYS_REGISTER_CLASS_EX_A: u32 = 23;
const SYS_CREATE_WINDOW_EX_A: u32 = 24;
const SYS_DEF_WINDOW_PROC_A: u32 = 25;
const SYS_GET_MODULE_HANDLE_A: u32 = 26;
const SYS_LOAD_LIBRARY_A: u32 = 27;
const SYS_GET_PROC_ADDRESS: u32 = 28;
const SYS_VIRTUAL_ALLOC: u32 = 29;
const SYS_VIRTUAL_FREE: u32 = 30;
const SYS_HEAP_ALLOC: u32 = 31;
const SYS_HEAP_FREE: u32 = 32;
const SYS_GET_PROCESS_HEAP: u32 = 33;
const SYS_CREATE_FILE_A: u32 = 34;
const SYS_WRITE_FILE: u32 = 35;
const SYS_READ_FILE: u32 = 36;
const SYS_CLOSE_HANDLE: u32 = 37;
const SYS_GET_COMMAND_LINE_A: u32 = 38;
const SYS_GET_LAST_ERROR: u32 = 39;
const SYS_SET_LAST_ERROR: u32 = 40;
const SYS_GET_CURRENT_PROCESS_ID: u32 = 41;
const SYS_GET_CURRENT_THREAD_ID: u32 = 42;
const SYS_LSTRLEN_A: u32 = 43;
const SYS_MESSAGE_BOX_A: u32 = 44;
const SYS_GET_MODULE_FILE_NAME_A: u32 = 45;
const SYS_SET_WINDOW_TEXT_A: u32 = 46;
const SYS_CALLBACK_RETURN: u32 = 47;
const SYS_TEXT_OUT_A: u32 = 48;
const SYS_GET_DC: u32 = 49;
const SYS_RELEASE_DC: u32 = 50;
const SYS_TRANSLATE_MESSAGE: u32 = 51;
const SYS_DLLMAIN_RETURN: u32 = 52;
const SYS_REG_CREATE_KEY_EX_A: u32 = 53;
const SYS_REG_OPEN_KEY_EX_A: u32 = 54;
const SYS_REG_SET_VALUE_EX_A: u32 = 55;
const SYS_REG_QUERY_VALUE_EX_A: u32 = 56;
const SYS_REG_CLOSE_KEY: u32 = 57;
const SYS_COUNT: u32 = 58;
const MAX_REG_KEYS: usize = 8;
const MAX_REG_VALUES: usize = 16;
const REG_NAME_CAP: usize = 32;
const REG_DATA_CAP: usize = 96;
const REG_KEY_CAP: usize = 64;
#[derive(Clone, Copy)]
struct RegValue {
    used: bool,
    key: u8,
    name: [u8; REG_NAME_CAP],
    name_len: usize,
    typ: u32,
    data: [u8; REG_DATA_CAP],
    len: usize,
}
impl RegValue {
    const EMPTY: RegValue = RegValue {
        used: false,
        key: 0,
        name: [0; REG_NAME_CAP],
        name_len: 0,
        typ: 0,
        data: [0; REG_DATA_CAP],
        len: 0,
    };
}
static mut REG_VALUES: [RegValue; MAX_REG_VALUES] = [RegValue::EMPTY; MAX_REG_VALUES];
static mut REG_KEY_PATHS: [[u8; REG_KEY_CAP]; MAX_REG_KEYS] = [[0; REG_KEY_CAP]; MAX_REG_KEYS];
static mut REG_KEY_PATH_LENS: [usize; MAX_REG_KEYS] = [0; MAX_REG_KEYS];
static mut REG_KEY_COUNT: usize = 0;
static mut CURRENT_HWND: u64 = 1;
static mut LAST_ERROR: u32 = 0;
static mut PROCESS_NAME: [u8; 32] = [0; 32];
static mut PROCESS_NAME_LEN: usize = 0;
static mut CMDLINE_VA: u64 = 0;
const MAX_CLASSES: usize = 4;
#[derive(Clone, Copy)]
struct WinClass {
    name: [u8; 32],
    name_len: usize,
    wndproc: u64,
}
impl WinClass {
    const EMPTY: WinClass = WinClass { name: [0; 32], name_len: 0, wndproc: 0 };
}
static mut CLASSES: [WinClass; MAX_CLASSES] = [WinClass::EMPTY; MAX_CLASSES];
static mut CLASS_COUNT: usize = 0;
const MAX_WNDPROCS: usize = 4;
static mut WNDPROCS: [(u64, u64); MAX_WNDPROCS] = [(0, 0); MAX_WNDPROCS];
const MAX_FILES: usize = 4;
const FILE_CAP: usize = 256;
#[derive(Clone, Copy)]
struct MemFile {
    name: [u8; 32],
    name_len: usize,
    data: [u8; FILE_CAP],
    len: usize,
    pos: usize,
    used: bool,
}
impl MemFile {
    const EMPTY: MemFile = MemFile {
        name: [0; 32],
        name_len: 0,
        data: [0; FILE_CAP],
        len: 0,
        pos: 0,
        used: false,
    };
}
static mut FILES: [MemFile; MAX_FILES] = [MemFile::EMPTY; MAX_FILES];
const MAX_DLLS: usize = 4;
const MAX_EXPORTS: usize = 16;
struct LoadedDll {
    name: [u8; 32],
    name_len: usize,
    base: u64,
    entry: u64,
    exports: [[u8; 40]; MAX_EXPORTS],
    export_lens: [usize; MAX_EXPORTS],
    export_vas: [u64; MAX_EXPORTS],
    export_ords: [u16; MAX_EXPORTS],
    count: usize,
}
static mut DLLS: [LoadedDll; MAX_DLLS] = [const { LoadedDll::new() }; MAX_DLLS];
static mut DLL_COUNT: usize = 0;
impl LoadedDll {
    const fn new() -> Self {
        LoadedDll {
            name: [0; 32],
            name_len: 0,
            base: 0,
            entry: 0,
            exports: [[0; 40]; MAX_EXPORTS],
            export_lens: [0; MAX_EXPORTS],
            export_vas: [0; MAX_EXPORTS],
            export_ords: [0; MAX_EXPORTS],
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
            "GetModuleHandleA" => Some(SYS_GET_MODULE_HANDLE_A),
            "LoadLibraryA" | "LoadLibraryW" => Some(SYS_LOAD_LIBRARY_A),
            "GetProcAddress" => Some(SYS_GET_PROC_ADDRESS),
            "VirtualAlloc" => Some(SYS_VIRTUAL_ALLOC),
            "VirtualFree" => Some(SYS_VIRTUAL_FREE),
            "HeapAlloc" => Some(SYS_HEAP_ALLOC),
            "HeapFree" => Some(SYS_HEAP_FREE),
            "GetProcessHeap" => Some(SYS_GET_PROCESS_HEAP),
            "CreateFileA" | "CreateFileW" => Some(SYS_CREATE_FILE_A),
            "WriteFile" => Some(SYS_WRITE_FILE),
            "ReadFile" => Some(SYS_READ_FILE),
            "CloseHandle" => Some(SYS_CLOSE_HANDLE),
            "GetCommandLineA" => Some(SYS_GET_COMMAND_LINE_A),
            "GetLastError" => Some(SYS_GET_LAST_ERROR),
            "SetLastError" => Some(SYS_SET_LAST_ERROR),
            "GetCurrentProcessId" => Some(SYS_GET_CURRENT_PROCESS_ID),
            "GetCurrentThreadId" => Some(SYS_GET_CURRENT_THREAD_ID),
            "lstrlenA" => Some(SYS_LSTRLEN_A),
            "GetModuleFileNameA" => Some(SYS_GET_MODULE_FILE_NAME_A),
            "RegCreateKeyExA" => Some(SYS_REG_CREATE_KEY_EX_A),
            "RegOpenKeyExA" => Some(SYS_REG_OPEN_KEY_EX_A),
            "RegSetValueExA" => Some(SYS_REG_SET_VALUE_EX_A),
            "RegQueryValueExA" => Some(SYS_REG_QUERY_VALUE_EX_A),
            "RegCloseKey" => Some(SYS_REG_CLOSE_KEY),
            _ => None,
        };
    }
    if name.eq_ignore_ascii_case("advapi32") {
        return match func {
            "RegCreateKeyExA" => Some(SYS_REG_CREATE_KEY_EX_A),
            "RegOpenKeyExA" => Some(SYS_REG_OPEN_KEY_EX_A),
            "RegSetValueExA" => Some(SYS_REG_SET_VALUE_EX_A),
            "RegQueryValueExA" => Some(SYS_REG_QUERY_VALUE_EX_A),
            "RegCloseKey" => Some(SYS_REG_CLOSE_KEY),
            _ => None,
        };
    }
    if name.eq_ignore_ascii_case("user32") {
        return match func {
            "CreateWindowExW" => Some(SYS_CREATE_WINDOW_EX_W),
            "CreateWindowExA" => Some(SYS_CREATE_WINDOW_EX_A),
            "ShowWindow" => Some(SYS_SHOW_WINDOW),
            "UpdateWindow" => Some(SYS_UPDATE_WINDOW),
            "GetMessageW" | "GetMessageA" => Some(SYS_GET_MESSAGE_W),
            "DispatchMessageW" | "DispatchMessageA" => Some(SYS_DISPATCH_MESSAGE_W),
            "TranslateMessage" => Some(SYS_TRANSLATE_MESSAGE),
            "GetDC" => Some(SYS_GET_DC),
            "ReleaseDC" => Some(SYS_RELEASE_DC),
            "TextOutA" => Some(SYS_TEXT_OUT_A),
            "PostQuitMessage" => Some(SYS_POST_QUIT_MESSAGE),
            "DefWindowProcW" => Some(SYS_DEF_WINDOW_PROC_W),
            "DefWindowProcA" => Some(SYS_DEF_WINDOW_PROC_A),
            "TextOutW" => Some(SYS_TEXT_OUT_W),
            "MessageBoxW" => Some(SYS_MESSAGE_BOX_W),
            "MessageBoxA" => Some(SYS_MESSAGE_BOX_A),
            "BeginPaint" => Some(SYS_BEGIN_PAINT),
            "EndPaint" => Some(SYS_END_PAINT),
            "GetClientRect" => Some(SYS_GET_CLIENT_RECT),
            "InvalidateRect" => Some(SYS_INVALIDATE_RECT),
            "SetWindowTextW" => Some(SYS_SET_WINDOW_TEXT_W),
            "SetWindowTextA" => Some(SYS_SET_WINDOW_TEXT_A),
            "DestroyWindow" => Some(SYS_DESTROY_WINDOW),
            "GetSystemMetrics" => Some(SYS_GET_SYSTEM_METRICS),
            "RegisterClassExW" => Some(SYS_REGISTER_CLASS_EX_W),
            "RegisterClassExA" => Some(SYS_REGISTER_CLASS_EX_A),
            _ => None,
        };
    }
    if name.eq_ignore_ascii_case("gdi32") {
        return match func {
            "TextOutA" => Some(SYS_TEXT_OUT_A),
            "TextOutW" => Some(SYS_TEXT_OUT_W),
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
                if entry.export_lens[i] == 0 {
                    continue;
                }
                let ename = core::str::from_utf8(&entry.exports[i][..entry.export_lens[i]]).ok()?;
                if ename == func {
                    return Some(entry.export_vas[i]);
                }
            }
        }
    }
    None
}
fn lookup_loaded_dll_ordinal(dll: &str, ordinal: u16) -> Option<u64> {
    unsafe {
        for d in 0..DLL_COUNT {
            let entry = &DLLS[d];
            let name = core::str::from_utf8(&entry.name[..entry.name_len]).ok()?;
            if !dll_matches(dll, name) {
                continue;
            }
            for i in 0..entry.count {
                if entry.export_ords[i] == ordinal {
                    return Some(entry.export_vas[i]);
                }
            }
        }
    }
    None
}
fn loaded_dll_base(dll: &str) -> Option<u64> {
    unsafe {
        for d in 0..DLL_COUNT {
            let entry = &DLLS[d];
            let name = core::str::from_utf8(&entry.name[..entry.name_len]).ok()?;
            if dll_matches(dll, name) {
                return Some(entry.base);
            }
        }
    }
    None
}
fn lookup_dll_export_by_base(base: u64, func: &str) -> Option<u64> {
    unsafe {
        for d in 0..DLL_COUNT {
            let entry = &DLLS[d];
            if entry.base != base {
                continue;
            }
            for i in 0..entry.count {
                if entry.export_lens[i] == 0 {
                    continue;
                }
                let ename = core::str::from_utf8(&entry.exports[i][..entry.export_lens[i]]).ok()?;
                if ename == func {
                    return Some(entry.export_vas[i]);
                }
            }
        }
    }
    None
}
fn lookup_dll_export_ordinal_by_base(base: u64, ordinal: u16) -> Option<u64> {
    unsafe {
        for d in 0..DLL_COUNT {
            let entry = &DLLS[d];
            if entry.base != base {
                continue;
            }
            for i in 0..entry.count {
                if entry.export_ords[i] == ordinal {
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
fn resolve_import_ordinal(dll: &str, ordinal: u16) -> Option<u64> {
    lookup_loaded_dll_ordinal(dll, ordinal)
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
                let ord = (val & 0xffff) as u16;
                let target = match resolve_import_ordinal(dll, ord) {
                    Some(t) => t,
                    None => {
                        kprintln!("[pe] {}: unsupported ordinal import {}!{}", who, dll, ord);
                        return Err("unsupported Win32 ordinal import");
                    }
                };
                img.w64(slot, target);
                resolved += 1;
                thunk += 8;
                slot += 8;
                continue;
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
    let ordinal_base = img.r32(exp_rva + 0x10).ok_or("bad export dir")?;
    let nfuncs = img.r32(exp_rva + 0x14).ok_or("bad export dir")? as usize;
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
    let mut forwarders = 0usize;
    let resolve_export = |img: &Image, func_rva: usize| -> Result<u64, &'static str> {
        if func_rva >= exp_rva && func_rva < exp_rva + exp_size {
            let fwd = img.cstr(func_rva).ok_or("bad forwarder string")?;
            let (dll_part, func_part) = fwd.split_once('.').ok_or("bad forwarder")?;
            let target = resolve_import(dll_part, func_part)
                .ok_or("unresolved forwarded export")?;
            return Ok(target);
        }
        Ok(load_base + func_rva as u64)
    };
    unsafe {
        let entry = &mut DLLS[slot];
        *entry = LoadedDll::new();
        let n = load_name.len().min(31);
        entry.name[..n].copy_from_slice(&load_name.as_bytes()[..n]);
        entry.name_len = n;
        entry.base = load_base;
        entry.entry = if hdr.entry_rva != 0 && hdr.entry_rva < hdr.size_of_image {
            load_base + hdr.entry_rva as u64
        } else {
            0
        };
        let mut count = 0usize;
        for i in 0..nnames {
            if count >= MAX_EXPORTS {
                break;
            }
            let name_rva = img.r32(names_rva + i * 4).ok_or("bad export name")? as usize;
            let ord = img.r16(ords_rva + i * 2).ok_or("bad export ordinal")? as usize;
            if ord >= nfuncs {
                continue;
            }
            let func_rva = img.r32(funcs_rva + ord * 4).ok_or("bad export function")? as usize;
            if func_rva >= exp_rva && func_rva < exp_rva + exp_size {
                forwarders += 1;
            }
            let va = resolve_export(&img, func_rva)?;
            let ename = img.cstr(name_rva).ok_or("bad export name string")?;
            let m = ename.len().min(39);
            entry.exports[count][..m].copy_from_slice(&ename.as_bytes()[..m]);
            entry.export_lens[count] = m;
            entry.export_vas[count] = va;
            entry.export_ords[count] = (ordinal_base + ord as u32) as u16;
            count += 1;
        }
        // Ordinal-only (unnamed) exports.
        for idx in 0..nfuncs {
            if count >= MAX_EXPORTS {
                break;
            }
            let func_rva = img.r32(funcs_rva + idx * 4).ok_or("bad export function")? as usize;
            if func_rva == 0 {
                continue;
            }
            let ordinal = (ordinal_base + idx as u32) as u16;
            if entry.export_ords[..count].contains(&ordinal) {
                continue;
            }
            if func_rva >= exp_rva && func_rva < exp_rva + exp_size {
                forwarders += 1;
            }
            let va = resolve_export(&img, func_rva)?;
            entry.export_lens[count] = 0;
            entry.export_vas[count] = va;
            entry.export_ords[count] = ordinal;
            count += 1;
        }
        entry.count = count;
        DLL_COUNT = slot + 1;
    }
    kprintln!(
        "[pe] loaded DLL {} at {:#x} (preferred {:#x}, {} DIR64 relocs, {} imports, {} exports, {} forwarded)",
        load_name, load_base, hdr.image_base, relocs, imports, unsafe { DLLS[slot].count }, forwarders
    );
    Ok(())
}
fn find_dll_slot(name: &str) -> Option<usize> {
    unsafe {
        for i in 0..DLL_COUNT {
            if let Ok(n) = core::str::from_utf8(&DLLS[i].name[..DLLS[i].name_len]) {
                if dll_matches(name, n) {
                    return Some(i);
                }
            }
        }
    }
    None
}

/// Run a loaded DLL's entry point once with DLL_PROCESS_ATTACH during
/// initial load (kernel CR3 is active, so a fresh ring-3 run is safe).
fn run_dllmain_initial(name: &str) -> Result<(), &'static str> {
    let Some(slot) = find_dll_slot(name) else {
        return Ok(());
    };
    let (entry, base) = unsafe { (DLLS[slot].entry, DLLS[slot].base) };
    if entry == 0 {
        return Ok(());
    }
    let tramp = usermode::prepare_dllmain_trampoline(entry, base, true);
    let stack_top = usermode::STACK_VA + usermode::STACK_SIZE as u64;
    let user_rsp = stack_top - 8;
    usermode::write_u64(user_rsp, 0);
    let (code, killed) = usermode::run_user(tramp, user_rsp);
    kprintln!(
        "[pe] DllMain {} (DLL_PROCESS_ATTACH) -> {}{}",
        name,
        code,
        if killed { " (fault)" } else { "" }
    );
    if killed {
        return Err("DllMain faulted");
    }
    if code == 0 {
        return Err("DllMain returned FALSE");
    }
    Ok(())
}

fn reg_key_handle(idx: usize) -> u64 {
    0x5000 + idx as u64
}

fn reg_find_key(path: &[u8]) -> Option<usize> {
    unsafe {
        for i in 0..REG_KEY_COUNT {
            if REG_KEY_PATH_LENS[i] == path.len()
                && REG_KEY_PATHS[i][..path.len()] == *path
            {
                return Some(i);
            }
        }
    }
    None
}

fn run_pe_user(bytes: &[u8], name: &str) -> Result<(i32, bool), &'static str> {
    usermode::user_reset();
    desktop::reset_app();
    unsafe {
        DLL_COUNT = 0;
        CURRENT_HWND = 1;
        CLASS_COUNT = 0;
        WNDPROCS = [(0, 0); MAX_WNDPROCS];
        FILES = [MemFile::EMPTY; MAX_FILES];
        REG_VALUES = [RegValue::EMPTY; MAX_REG_VALUES];
        REG_KEY_COUNT = 0;
        REG_KEY_PATH_LENS = [0; MAX_REG_KEYS];
        LAST_ERROR = 0;
        CMDLINE_VA = 0;
        let n = name.len().min(31);
        PROCESS_NAME[..n].copy_from_slice(&name.as_bytes()[..n]);
        PROCESS_NAME_LEN = n;
    }
    if !usermode::build_stubs(SYS_COUNT, SYS_CALLBACK_RETURN) {
        return Err("cannot map syscall stub page");
    }
    if !usermode::map_stack() {
        return Err("cannot map user stack");
    }
    load_dll(PARSA_UI_DLL, "parsa_ui.dll", usermode::DLL_VA)?;
    run_dllmain_initial("parsa_ui.dll")?;
    if name == "winapp.exe" {
        load_dll(WINLIB_DLL, "winlib.dll", usermode::DLL_VA + 0x10000)?;
        run_dllmain_initial("winlib.dll")?;
    }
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
    run_and_report(WINAPP_EXE, "winapp.exe");
    run_and_report(REALWIN_EXE, "realwin.exe");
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
fn read_ansi_into(va: u64, out: &mut [u8]) -> usize {
    let mut n = 0usize;
    while n + 1 < out.len() {
        let mut b = [0u8; 1];
        if !usermode::copy_from_user(va + n as u64, &mut b) {
            break;
        }
        if b[0] == 0 {
            break;
        }
        out[n] = b[0];
        n += 1;
    }
    out[n] = 0;
    n
}
fn find_class(name: &[u8]) -> u64 {
    unsafe {
        for i in 0..CLASS_COUNT {
            let c = &CLASSES[i];
            if c.name_len == name.len() && c.name[..c.name_len] == *name {
                return c.wndproc;
            }
        }
    }
    0
}
fn register_class(name: &[u8], wndproc: u64) -> u32 {
    unsafe {
        if CLASS_COUNT >= MAX_CLASSES {
            return 0;
        }
        let c = &mut CLASSES[CLASS_COUNT];
        let n = name.len().min(31);
        c.name[..n].copy_from_slice(&name[..n]);
        c.name_len = n;
        c.wndproc = wndproc;
        CLASS_COUNT += 1;
        CLASS_COUNT as u32
    }
}
fn bind_wndproc(hwnd: u64, proc: u64) {
    if proc == 0 {
        return;
    }
    unsafe {
        for i in 0..MAX_WNDPROCS {
            if WNDPROCS[i].0 == 0 || WNDPROCS[i].0 == hwnd {
                WNDPROCS[i] = (hwnd, proc);
                return;
            }
        }
    }
}
fn find_wndproc(hwnd: u64) -> u64 {
    unsafe {
        for i in 0..MAX_WNDPROCS {
            if WNDPROCS[i].0 == hwnd {
                return WNDPROCS[i].1;
            }
        }
    }
    0
}
fn module_base_for(name: &[u8]) -> u64 {
    let s = core::str::from_utf8(name).unwrap_or("");
    unsafe {
        if s.is_empty() {
            return usermode::IMAGE_VA;
        }
        let proc_name = core::str::from_utf8(&PROCESS_NAME[..PROCESS_NAME_LEN]).unwrap_or("");
        if dll_matches(s, proc_name) {
            return usermode::IMAGE_VA;
        }
    }
    loaded_dll_base(s).unwrap_or(0)
}
fn write_console_bytes(buf_va: u64, len: usize, written_ptr: u64) -> u64 {
    if len > 0 && buf_va < 0x10000 {
        kprintln!("[win32] WriteFile rejected invalid user pointer {:#x}", buf_va);
        return 0;
    }
    let mut tmp = [0u8; 1024];
    let n = len.min(tmp.len());
    if n > 0 && !usermode::copy_from_user(buf_va, &mut tmp[..n]) {
        kprintln!("[win32] WriteFile rejected invalid user pointer {:#x}", buf_va);
        return 0;
    }
    let text = core::str::from_utf8(&tmp[..n]).unwrap_or("<non-utf8>");
    for line in text.lines() {
        kprintln!("[win32] {}", line);
    }
    if written_ptr != 0 {
        usermode::write_u32(written_ptr, n as u32);
    }
    1
}
#[no_mangle]
pub extern "C" fn syscall_dispatch_rust(frame: *mut UserFrame) -> u64 {
    let id = unsafe { (*frame).rax as u32 };
    if id == SYS_CALLBACK_RETURN {
        let ret = unsafe { (*frame).r10 };
        let is_dllmain = usermode::callback_is_dllmain();
        if usermode::callback_end(frame, ret) {
            if is_dllmain {
                kprintln!("[pe] DllMain returned {}", ret as i64);
            } else {
                kprintln!("[win32] WndProc returned {}", ret as i64);
            }
            return ret;
        }
        return 0;
    }
    let f = unsafe { &*frame };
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
        SYS_DLLMAIN_RETURN => {
            let code = if a1 != 0 { 1 } else { 0 };
            usermode::leave(code, false)
        }
        SYS_GET_TICK_COUNT => TICKS.load(Ordering::Relaxed) * 10,
        SYS_CREATE_WINDOW_EX_W => {
            let mut title = [0u8; 128];
            let n = read_utf16_into(a3, &mut title);
            let title = core::str::from_utf8(&title[..n]).unwrap_or("Window");
            let x = stack_arg(f, 4).unwrap_or(300) as u32 as usize;
            let y = stack_arg(f, 5).unwrap_or(100) as u32 as usize;
            let w = stack_arg(f, 6).unwrap_or(560) as u32 as usize;
            let h = stack_arg(f, 7).unwrap_or(320) as u32 as usize;
            let hwnd = desktop::win_create(title, x, y, w, h);
            unsafe { CURRENT_HWND = hwnd; }
            kprintln!(
                "[win32] CreateWindowExW \"{}\" at {},{} {}x{} -> hwnd {}",
                title, x, y, w, h, hwnd
            );
            if a2 != 0 {
                let mut cls = [0u8; 64];
                let cn = read_utf16_into(a2, &mut cls);
                let proc = find_class(&cls[..cn]);
                if proc != 0 {
                    bind_wndproc(hwnd, proc);
                    kprintln!("[win32] WndProc {:#x} bound to hwnd {} (class \"{}\")", proc, hwnd, core::str::from_utf8(&cls[..cn]).unwrap_or("?"));
                }
            }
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
        SYS_TRANSLATE_MESSAGE => 1,
        SYS_GET_DC => 1,
        SYS_RELEASE_DC => 1,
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
            let hwnd = usermode::read_u64(a1).unwrap_or(0);
            let wparam = usermode::read_u64(a1 + 16).unwrap_or(0);
            let lparam = usermode::read_u64(a1 + 24).unwrap_or(0);
            let proc = find_wndproc(hwnd);
            if proc != 0 {
                kprintln!(
                    "[win32] DispatchMessageW hwnd {} msg 0x{:x} wp 0x{:x} lp 0x{:x} -> WndProc {:#x}",
                    hwnd, msg, wparam, lparam, proc
                );
                if usermode::callback_begin(frame, proc, hwnd, msg as u64, wparam, lparam) {
                    return 0;
                }
                kprintln!("[win32] DispatchMessageW: callback already active");
                return 0;
            }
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
            let len = stack_arg(f, 4).unwrap_or(0) as u32 as usize;
            let mut tmp = [0u8; 256];
            let n = if len > 0 {
                usermode::read_utf16_n(str_va, len as u64, &mut tmp).unwrap_or(0)
            } else {
                usermode::read_utf16(str_va, &mut tmp).unwrap_or(0)
            };
            let text = core::str::from_utf8(&tmp[..n]).unwrap_or("");
            let hwnd = unsafe { CURRENT_HWND };
            desktop::win_text_line(hwnd, y as usize, text);
            kprintln!("[win32] TextOutW hdc={} x={} y={} \"{}\"", hdc, x, y, text);
            1
        }
        SYS_TEXT_OUT_A => {
            let hdc = a1;
            let x = a2;
            let y = a3;
            let str_va = a4;
            let len = stack_arg(f, 4).unwrap_or(0) as u32 as usize;
            let mut tmp = [0u8; 256];
            let n = if len > 0 {
                let take = len.min(tmp.len());
                if usermode::copy_from_user(str_va, &mut tmp[..take]) { take } else { 0 }
            } else {
                read_ansi_into(str_va, &mut tmp)
            };
            let text = core::str::from_utf8(&tmp[..n]).unwrap_or("");
            let hwnd = unsafe { CURRENT_HWND };
            desktop::win_text_line(hwnd, y as usize, text);
            kprintln!("[win32] TextOutA hdc={} x={} y={} \"{}\"", hdc, x, y, text);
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
        SYS_REGISTER_CLASS_EX_W | SYS_REGISTER_CLASS_EX_A => {
            let wndproc = usermode::read_u64(a1 + 8).unwrap_or(0);
            let name_va = usermode::read_u64(a1 + 64).unwrap_or(0);
            let mut name = [0u8; 64];
            let n = if id == SYS_REGISTER_CLASS_EX_W {
                read_utf16_into(name_va, &mut name)
            } else {
                read_ansi_into(name_va, &mut name)
            };
            let atom = register_class(&name[..n], wndproc);
            kprintln!(
                "[win32] {} \"{}\" wndproc {:#x} -> atom {}",
                if id == SYS_REGISTER_CLASS_EX_W { "RegisterClassExW" } else { "RegisterClassExA" },
                core::str::from_utf8(&name[..n]).unwrap_or("?"),
                wndproc,
                atom
            );
            atom as u64
        }
        SYS_CREATE_WINDOW_EX_A => {
            let mut title = [0u8; 128];
            let tn = read_ansi_into(a3, &mut title);
            let title = core::str::from_utf8(&title[..tn]).unwrap_or("Window");
            let mut cls = [0u8; 64];
            let cn = if a2 != 0 { read_ansi_into(a2, &mut cls) } else { 0 };
            let x = stack_arg(f, 4).unwrap_or(300) as u32 as usize;
            let y = stack_arg(f, 5).unwrap_or(100) as u32 as usize;
            let w = stack_arg(f, 6).unwrap_or(560) as u32 as usize;
            let h = stack_arg(f, 7).unwrap_or(320) as u32 as usize;
            let hwnd = desktop::win_create(title, x, y, w, h);
            unsafe { CURRENT_HWND = hwnd; }
            kprintln!(
                "[win32] CreateWindowExA \"{}\" at {},{} {}x{} -> hwnd {}",
                title, x, y, w, h, hwnd
            );
            let proc = find_class(&cls[..cn]);
            if proc != 0 {
                bind_wndproc(hwnd, proc);
                kprintln!("[win32] WndProc {:#x} bound to hwnd {} (class \"{}\")", proc, hwnd, core::str::from_utf8(&cls[..cn]).unwrap_or("?"));
            }
            hwnd
        }
        SYS_DEF_WINDOW_PROC_A => 0,
        SYS_GET_MODULE_HANDLE_A | SYS_GET_MODULE_HANDLE_W | SYS_LOAD_LIBRARY_A => {
            if a1 == 0 {
                return usermode::IMAGE_VA;
            }
            let mut name = [0u8; 64];
            let n = if id == SYS_GET_MODULE_HANDLE_W {
                read_utf16_into(a1, &mut name)
            } else {
                read_ansi_into(a1, &mut name)
            };
            let mut base = module_base_for(&name[..n]);
            if id == SYS_LOAD_LIBRARY_A && base == 0 {
                let dll_name = core::str::from_utf8(&name[..n]).unwrap_or("");
                if dll_matches(dll_name, "realwin_dll.dll") {
                    match load_dll(REALWIN_DLL, "realwin_dll.dll", usermode::DLL_VA + 0x20000) {
                        Ok(()) => {
                            base = module_base_for(&name[..n]);
                            kprintln!(
                                "[win32] LoadLibraryA \"{}\" -> {:#x} (loaded)",
                                dll_name, base
                            );
                            if let Some(slot) = find_dll_slot("realwin_dll.dll") {
                                let entry = unsafe { DLLS[slot].entry };
                                if entry != 0 {
                                    let tramp = usermode::prepare_dllmain_trampoline(entry, base, false);
                                    if usermode::callback_begin_dllmain(frame, tramp, base, 1, 0, base) {
                                        return 0;
                                    }
                                    kprintln!("[pe] DllMain {}: callback already active", dll_name);
                                }
                            }
                            return base;
                        }
                        Err(e) => {
                            kprintln!("[win32] LoadLibraryA \"{}\" failed: {}", dll_name, e);
                            return 0;
                        }
                    }
                }
            }
            if base == 0 {
                kprintln!(
                    "[win32] {} \"{}\" -> not loaded",
                    if id == SYS_LOAD_LIBRARY_A { "LoadLibraryA" } else { "GetModuleHandle" },
                    core::str::from_utf8(&name[..n]).unwrap_or("?")
                );
            }
            base
        }
        SYS_REG_CREATE_KEY_EX_A | SYS_REG_OPEN_KEY_EX_A => {
            let mut path = [0u8; REG_KEY_CAP];
            let mut n = read_ansi_into(a2, &mut path);
            if n == 0 {
                return 87; // ERROR_INVALID_PARAMETER
            }
            let mut created = false;
            let idx = if let Some(i) = reg_find_key(&path[..n]) {
                i
            } else if id == SYS_REG_CREATE_KEY_EX_A {
                unsafe {
                    if REG_KEY_COUNT >= MAX_REG_KEYS {
                        return 1018; // ERROR_NO_MORE_ITEMS
                    }
                    let i = REG_KEY_COUNT;
                    REG_KEY_PATHS[i][..n].copy_from_slice(&path[..n]);
                    REG_KEY_PATH_LENS[i] = n;
                    REG_KEY_COUNT += 1;
                    created = true;
                    i
                }
            } else {
                return 2; // ERROR_FILE_NOT_FOUND
            };
            let handle = reg_key_handle(idx);
            let out_ptr = if id == SYS_REG_CREATE_KEY_EX_A {
                stack_arg(f, 7).unwrap_or(0)
            } else {
                stack_arg(f, 4).unwrap_or(0)
            };
            if out_ptr != 0 {
                usermode::write_u64(out_ptr, handle);
            }
            if id == SYS_REG_CREATE_KEY_EX_A {
                let disp_ptr = stack_arg(f, 8).unwrap_or(0);
                if disp_ptr != 0 {
                    usermode::write_u32(disp_ptr, if created { 1 } else { 2 });
                }
            }
            kprintln!(
                "[win32] {} \"{}\" -> handle {:#x}",
                if id == SYS_REG_CREATE_KEY_EX_A { "RegCreateKeyExA" } else { "RegOpenKeyExA" },
                core::str::from_utf8(&path[..n]).unwrap_or("?"),
                handle
            );
            0
        }
        SYS_REG_SET_VALUE_EX_A => {
            if a1 < 0x5000 || a1 >= 0x5000 + MAX_REG_KEYS as u64 {
                return 6; // ERROR_INVALID_HANDLE
            }
            let key = (a1 - 0x5000) as u8;
            let mut name = [0u8; REG_NAME_CAP];
            let n = read_ansi_into(a2, &mut name);
            let typ = a4 as u32;
            let data_ptr = stack_arg(f, 4).unwrap_or(0);
            let len = stack_arg(f, 5).unwrap_or(0) as u32 as usize;
            let take = len.min(REG_DATA_CAP);
            let mut data = [0u8; REG_DATA_CAP];
            if take > 0 && !usermode::copy_from_user(data_ptr, &mut data[..take]) {
                return 87;
            }
            unsafe {
                let mut slot = None;
                for i in 0..MAX_REG_VALUES {
                    if REG_VALUES[i].used
                        && REG_VALUES[i].key == key
                        && REG_VALUES[i].name_len == n
                        && REG_VALUES[i].name[..n] == name[..n]
                    {
                        slot = Some(i);
                        break;
                    }
                }
                let idx = match slot {
                    Some(i) => i,
                    None => {
                        let mut found = None;
                        for i in 0..MAX_REG_VALUES {
                            if !REG_VALUES[i].used {
                                found = Some(i);
                                break;
                            }
                        }
                        match found {
                            Some(i) => {
                                REG_VALUES[i] = RegValue::EMPTY;
                                REG_VALUES[i].used = true;
                                REG_VALUES[i].key = key;
                                i
                            }
                            None => return 1018,
                        }
                    }
                };
                let v = &mut REG_VALUES[idx];
                v.name[..n].copy_from_slice(&name[..n]);
                v.name_len = n;
                v.typ = typ;
                v.data[..take].copy_from_slice(&data[..take]);
                v.len = take;
            }
            kprintln!(
                "[win32] RegSetValueExA \"{}\" type {} ({} bytes)",
                core::str::from_utf8(&name[..n]).unwrap_or("?"),
                typ,
                take
            );
            0
        }
        SYS_REG_QUERY_VALUE_EX_A => {
            if a1 < 0x5000 || a1 >= 0x5000 + MAX_REG_KEYS as u64 {
                return 6;
            }
            let key = (a1 - 0x5000) as u8;
            let mut name = [0u8; REG_NAME_CAP];
            let n = read_ansi_into(a2, &mut name);
            let data_ptr = stack_arg(f, 4).unwrap_or(0);
            let size_ptr = stack_arg(f, 5).unwrap_or(0);
            let mut cap = if size_ptr != 0 {
                usermode::read_u32(size_ptr).unwrap_or(0) as usize
            } else {
                0
            };
            let mut found = None;
            unsafe {
                for i in 0..MAX_REG_VALUES {
                    let v = &REG_VALUES[i];
                    if v.used && v.key == key && v.name_len == n && v.name[..n] == name[..n] {
                        found = Some((v.typ, v.len, v.data));
                        break;
                    }
                }
            }
            let Some((typ, len, data)) = found else {
                return 2; // ERROR_FILE_NOT_FOUND
            };
            if a4 != 0 {
                usermode::write_u32(a4, typ);
            }
            if size_ptr != 0 {
                usermode::write_u32(size_ptr, len as u32);
            }
            if data_ptr == 0 {
                return 0;
            }
            if cap < len {
                return 234; // ERROR_MORE_DATA
            }
            if len > 0 && !usermode::copy_to_user(data_ptr, &data[..len]) {
                return 87;
            }
            cap = len;
            kprintln!(
                "[win32] RegQueryValueExA \"{}\" -> type {} ({} bytes)",
                core::str::from_utf8(&name[..n]).unwrap_or("?"),
                typ,
                cap
            );
            0
        }
        SYS_REG_CLOSE_KEY => {
            kprintln!("[win32] RegCloseKey({:#x})", a1);
            0
        }
        SYS_GET_PROC_ADDRESS => {
            let mut name = [0u8; 64];
            let mut name_len = 0usize;
            let target = if a2 < 0x10000 {
                lookup_dll_export_ordinal_by_base(a1, a2 as u16)
            } else {
                name_len = read_ansi_into(a2, &mut name);
                lookup_dll_export_by_base(a1, core::str::from_utf8(&name[..name_len]).unwrap_or(""))
            };
            match target {
                Some(va) => {
                    if a2 < 0x10000 {
                        kprintln!("[win32] GetProcAddress({:#x}, ordinal {}) -> {:#x}", a1, a2, va);
                    } else {
                        kprintln!(
                            "[win32] GetProcAddress({:#x}, \"{}\") -> {:#x}",
                            a1,
                            core::str::from_utf8(&name[..name_len]).unwrap_or("?"),
                            va
                        );
                    }
                    va
                }
                None => {
                    unsafe { LAST_ERROR = 127; }
                    kprintln!("[win32] GetProcAddress({:#x}, {:#x}) -> not found", a1, a2);
                    0
                }
            }
        }
        SYS_VIRTUAL_ALLOC => usermode::alloc_user(a2 as usize).unwrap_or(0),
        SYS_VIRTUAL_FREE | SYS_HEAP_FREE => 1,
        SYS_HEAP_ALLOC => usermode::alloc_user(a3 as usize).unwrap_or(0),
        SYS_GET_PROCESS_HEAP => 1,
        SYS_CREATE_FILE_A => {
            let mut path = [0u8; 64];
            let n = read_ansi_into(a1, &mut path);
            let disposition = stack_arg(f, 4).unwrap_or(3) as u32;
            unsafe {
                let mut slot = None;
                for i in 0..MAX_FILES {
                    if FILES[i].used && FILES[i].name_len == n && FILES[i].name[..n] == path[..n] {
                        slot = Some(i);
                        break;
                    }
                }
                let idx = match slot {
                    Some(i) => {
                        if disposition == 2 || disposition == 5 {
                            FILES[i].len = 0;
                        }
                        FILES[i].pos = 0;
                        i
                    }
                    None => {
                        if disposition != 1 && disposition != 2 && disposition != 4 {
                            kprintln!("[win32] CreateFileA \"{}\" -> not found", core::str::from_utf8(&path[..n]).unwrap_or("?"));
                            LAST_ERROR = 2;
                            return u64::MAX;
                        }
                        let mut found = None;
                        for i in 0..MAX_FILES {
                            if !FILES[i].used {
                                found = Some(i);
                                break;
                            }
                        }
                        match found {
                            Some(i) => {
                                FILES[i] = MemFile::EMPTY;
                                FILES[i].used = true;
                                FILES[i].name[..n].copy_from_slice(&path[..n]);
                                FILES[i].name_len = n;
                                i
                            }
                            None => {
                                LAST_ERROR = 8;
                                return u64::MAX;
                            }
                        }
                    }
                };
                kprintln!(
                    "[win32] CreateFileA \"{}\" disp {} -> handle {:#x}",
                    core::str::from_utf8(&path[..n]).unwrap_or("?"),
                    disposition,
                    0x100 + idx
                );
                0x100 + idx as u64
            }
        }
        SYS_WRITE_FILE => {
            let written_ptr = a4;
            if a1 == 1 || a1 == 2 {
                write_console_bytes(a2, a3 as usize, written_ptr)
            } else if a1 >= 0x100 {
                let idx = (a1 - 0x100) as usize;
                let mut tmp = [0u8; FILE_CAP];
                let n = (a3 as usize).min(tmp.len());
                if n > 0 && !usermode::copy_from_user(a2, &mut tmp[..n]) {
                    return 0;
                }
                unsafe {
                    if idx >= MAX_FILES || !FILES[idx].used {
                        return 0;
                    }
                    let room = FILE_CAP.saturating_sub(FILES[idx].len);
                    let take = n.min(room);
                    FILES[idx].data[FILES[idx].len..FILES[idx].len + take].copy_from_slice(&tmp[..take]);
                    FILES[idx].len += take;
                    if written_ptr != 0 {
                        usermode::write_u32(written_ptr, take as u32);
                    }
                    kprintln!("[win32] WriteFile({:#x}, {} bytes) -> {} written (file now {} bytes)", a1, n, take, FILES[idx].len);
                }
                1
            } else {
                0
            }
        }
        SYS_READ_FILE => {
            let read_ptr = a4;
            if a1 >= 0x100 {
                let idx = (a1 - 0x100) as usize;
                let mut tmp = [0u8; FILE_CAP];
                let mut take = 0usize;
                unsafe {
                    if idx >= MAX_FILES || !FILES[idx].used {
                        return 0;
                    }
                    take = (FILES[idx].len.saturating_sub(FILES[idx].pos)).min(a3 as usize).min(FILE_CAP);
                    tmp[..take].copy_from_slice(&FILES[idx].data[FILES[idx].pos..FILES[idx].pos + take]);
                    FILES[idx].pos += take;
                }
                if take > 0 && !usermode::copy_to_user(a2, &tmp[..take]) {
                    return 0;
                }
                if read_ptr != 0 {
                    usermode::write_u32(read_ptr, take as u32);
                }
                unsafe { kprintln!("[win32] ReadFile({:#x}) -> {} bytes", a1, take); }
                1
            } else if a1 == 0 {
                if read_ptr != 0 {
                    usermode::write_u32(read_ptr, 0);
                }
                1
            } else {
                0
            }
        }
        SYS_CLOSE_HANDLE => 1,
        SYS_GET_COMMAND_LINE_A => unsafe {
            if CMDLINE_VA == 0 {
                match usermode::alloc_user(4096) {
                    Some(va) => {
                        let mut buf = [0u8; 32];
                        let n = PROCESS_NAME_LEN.min(31);
                        buf[..n].copy_from_slice(&PROCESS_NAME[..n]);
                        buf[n] = 0;
                        if !usermode::copy_to_user(va, &buf[..n + 1]) {
                            return 0;
                        }
                        CMDLINE_VA = va;
                    }
                    None => return 0,
                }
            }
            CMDLINE_VA
        },
        SYS_GET_LAST_ERROR => unsafe { LAST_ERROR as u64 },
        SYS_SET_LAST_ERROR => {
            unsafe { LAST_ERROR = a1 as u32; }
            0
        }
        SYS_GET_CURRENT_PROCESS_ID | SYS_GET_CURRENT_THREAD_ID => 1,
        SYS_LSTRLEN_A => {
            let mut n = 0u64;
            while n < 4096 {
                let mut b = [0u8; 1];
                if !usermode::copy_from_user(a1 + n, &mut b) || b[0] == 0 {
                    break;
                }
                n += 1;
            }
            n
        }
        SYS_MESSAGE_BOX_A => {
            let mut text = [0u8; 256];
            let tn = read_ansi_into(a2, &mut text);
            let mut cap = [0u8; 128];
            let cn = read_ansi_into(a3, &mut cap);
            let text_s = core::str::from_utf8(&text[..tn]).unwrap_or("");
            let cap_s = core::str::from_utf8(&cap[..cn]).unwrap_or("ParsaOS");
            kprintln!("[win32] MessageBox \"{}\": {}", cap_s, text_s);
            desktop::msgbox(cap_s, text_s);
            1
        }
        SYS_GET_MODULE_FILE_NAME_A => {
            let mut buf = [0u8; 64];
            let prefix = b"C:\\parsa\\";
            let n = unsafe { PROCESS_NAME_LEN }.min(31);
            let total = prefix.len() + n;
            if a3 as usize <= total {
                unsafe { LAST_ERROR = 122; }
                return 0;
            }
            buf[..prefix.len()].copy_from_slice(prefix);
            buf[prefix.len()..prefix.len() + n].copy_from_slice(unsafe { &PROCESS_NAME[..n] });
            buf[total] = 0;
            usermode::copy_to_user(a2, &buf[..total + 1]);
            total as u64
        }
        SYS_SET_WINDOW_TEXT_A => {
            let mut title = [0u8; 128];
            let n = read_ansi_into(a2, &mut title);
            let title = core::str::from_utf8(&title[..n]).unwrap_or("");
            desktop::win_set_title(a1, title);
            1
        }
        other => {
            kprintln!("[win32] unimplemented syscall id {}", other);
            0
        }
    }
}
