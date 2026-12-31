//! Milestone 26: x86_64 user-mode isolation (ring 3).
//!
//! A PE process runs at CPL3 with its own page tables: the kernel's
//! 4 GiB identity map stays supervisor-only (U/S=0 at the PDPT level),
//! while the image (5 GiB), stack (6 GiB), DLL region (6.5 GiB) and
//! syscall trampoline page (7 GiB) are mapped U/S=1 in the same PML4.
//! Win32 API calls go through `syscall` stubs in the user trampoline
//! page; LSTAR enters `syscall_entry`, which switches to a dedicated
//! kernel stack, saves the full user frame and dispatches to pe.rs.
//! `ExitProcess` or a ring-3 fault unwinds back to the loader through
//! `usermode_exit`; kernel faults still halt loudly.

use crate::kprintln;
use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::sync::atomic::{AtomicU64, Ordering};

pub(crate) const IMAGE_VA: u64 = 0x1_4000_0000;
pub(crate) const STACK_VA: u64 = 0x1_8000_0000;
pub(crate) const STACK_SIZE: usize = 64 * 1024;
pub(crate) const DLL_VA: u64 = 0x1_A000_0000;
pub(crate) const STUB_VA: u64 = 0x1_C000_0000;
pub(crate) const STUB_STRIDE: u64 = 16;
pub(crate) const HEAP_VA: u64 = 0x1_D000_0000;
pub(crate) const HEAP_SIZE: usize = 2 * 1024 * 1024;

const POOL_PAGES: usize = 512;
const NX: u64 = 1 << 63;

#[repr(C, align(4096))]
struct Pool([u8; POOL_PAGES * 4096]);
#[repr(C, align(4096))]
struct Table([u64; 512]);

static mut POOL: Pool = Pool([0; POOL_PAGES * 4096]);
static mut POOL_NEXT: usize = 0;

static mut U_PML4: Table = Table([0; 512]);
static mut U_PDPT: Table = Table([0; 512]);
static mut U_PD5: Table = Table([0; 512]);
static mut U_PD6: Table = Table([0; 512]);
static mut U_PD7: Table = Table([0; 512]);
static mut U_PT_IMG0: Table = Table([0; 512]);
static mut U_PT_IMG1: Table = Table([0; 512]);
static mut U_PT_STACK: Table = Table([0; 512]);
static mut U_PT_DLL0: Table = Table([0; 512]);
static mut U_PT_DLL1: Table = Table([0; 512]);
static mut U_PT_STUB: Table = Table([0; 512]);
static mut U_PT_HEAP: Table = Table([0; 512]);
static mut HEAP_NEXT: u64 = 0;

static mut CALLBACK_SAVE: [u64; 19] = [0; 19];
static mut CALLBACK_ACTIVE: bool = false;
static mut CALLBACK_DLLMAIN: bool = false;
static STUB_PA: AtomicU64 = AtomicU64::new(0);

static mut KSTACK: [u8; 32 * 1024] = [0; 32 * 1024];

#[repr(C, packed)]
struct Tss {
    reserved0: u32,
    rsp0: u64,
    rsp1: u64,
    rsp2: u64,
    reserved1: u64,
    ist: [u64; 7],
    reserved2: u64,
    reserved3: u16,
    iomap_base: u16,
}

static mut TSS: Tss = Tss {
    reserved0: 0,
    rsp0: 0,
    rsp1: 0,
    rsp2: 0,
    reserved1: 0,
    ist: [0; 7],
    reserved2: 0,
    reserved3: 0,
    iomap_base: 104,
};

static mut GDT: [u64; 7] = [0; 7];

#[repr(C, packed)]
struct GdtPtr {
    limit: u16,
    base: u64,
}

static mut GDT_PTR: GdtPtr = GdtPtr { limit: 0, base: 0 };

static KERNEL_CR3: AtomicU64 = AtomicU64::new(0);
static mut EXIT_KILLED: bool = false;

extern "C" {
    static pdpt: [u64; 512];
}

global_asm!(r#"
    .section .text
    .global usermode_load_gdt
usermode_load_gdt:
    // rdi = GdtPtr*
    lgdt [rdi]
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov fs, ax
    mov gs, ax
    // far return to reload CS with 0x08
    push 0x08
    lea rax, [rip + 1f]
    push rax
    retfq
1:
    mov ax, 0x28
    ltr ax
    ret

    .global usermode_enter
usermode_enter:
    // rdi = user entry, rsi = user stack top, rdx = user CR3
    push rbp
    push rbx
    push r12
    push r13
    push r14
    push r15
    mov [rip + USER_KERNEL_RSP_SAVE], rsp
    push 0x23                  // user SS
    push rsi                   // user RSP
    push 0x202                 // RFLAGS (IF=1)
    push 0x1b                  // user CS
    push rdi                   // user RIP
    mov ax, 0x23
    mov ds, ax
    mov es, ax
    mov cr3, rdx
    iretq

    .global usermode_exit
usermode_exit:
    // rdi = exit code; never returns to the caller of usermode_enter
    mov [rip + USER_EXIT_CODE], edi
    mov rax, [rip + USER_KERNEL_RSP_SAVE]
    mov rsp, rax
    pop r15
    pop r14
    pop r13
    pop r12
    pop rbx
    pop rbp
    ret

    .global syscall_entry
syscall_entry:
    // SYSCALL: rcx = user RIP, r11 = user RFLAGS, rsp = user RSP
    mov [rip + USER_RSP_SAVE], rsp
    mov rsp, [rip + USER_KSTACK_TOP]
    sub rsp, 8
    push 0x23                  // user SS
    push qword ptr [rip + USER_RSP_SAVE]
    push r11                   // user RFLAGS
    push 0x1b                  // user CS
    push rcx                   // user RIP
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    call syscall_dispatch_rust
    mov [rsp + 13 * 8], rax    // saved rax slot
    pop r15
    pop r14
    pop r13
    pop r12
    pop r10
    pop r9
    pop r8
    pop rbp
    pop rdi
    pop rsi
    pop rdx
    pop rcx
    pop rbx
    pop rax
    iretq

    .section .bss
    .global USER_KERNEL_RSP_SAVE
USER_KERNEL_RSP_SAVE: .skip 8
    .global USER_KSTACK_TOP
USER_KSTACK_TOP: .skip 8
    .global USER_EXIT_CODE
USER_EXIT_CODE: .skip 4
    .global USER_RSP_SAVE
USER_RSP_SAVE: .skip 8
"#);

extern "C" {
    fn usermode_load_gdt(ptr: *const GdtPtr);
    fn usermode_enter(entry: u64, stack: u64, cr3: u64);
    fn usermode_exit(code: i32) -> !;
    fn syscall_entry();
    static mut USER_KSTACK_TOP: u64;
    static mut USER_EXIT_CODE: i32;
}

#[repr(C)]
pub(crate) struct UserFrame {
    pub(crate) r15: u64,
    pub(crate) r14: u64,
    pub(crate) r13: u64,
    pub(crate) r12: u64,
    pub(crate) r10: u64,
    pub(crate) r9: u64,
    pub(crate) r8: u64,
    pub(crate) rbp: u64,
    pub(crate) rdi: u64,
    pub(crate) rsi: u64,
    pub(crate) rdx: u64,
    pub(crate) rcx: u64,
    pub(crate) rbx: u64,
    pub(crate) rax: u64,
    pub(crate) rip: u64,
    pub(crate) cs: u64,
    pub(crate) rflags: u64,
    pub(crate) rsp: u64,
    pub(crate) ss: u64,
}

#[repr(C)]
struct FaultFrame {
    r15: u64,
    r14: u64,
    r13: u64,
    r12: u64,
    r11: u64,
    r10: u64,
    r9: u64,
    r8: u64,
    rbp: u64,
    rdi: u64,
    rsi: u64,
    rdx: u64,
    rcx: u64,
    rbx: u64,
    rax: u64,
    vector: u64,
    err: u64,
    rip: u64,
    cs: u64,
    rflags: u64,
    rsp: u64,
    ss: u64,
}

extern "C" {
    fn syscall_dispatch_rust(frame: *mut UserFrame) -> u64;
}

fn wrmsr(msr: u32, val: u64) {
    unsafe {
        asm!("wrmsr", in("ecx") msr, in("eax") val as u32, in("edx") (val >> 32) as u32, options(nomem, nostack));
    }
}
fn rdmsr(msr: u32) -> u64 {
    let (lo, hi): (u32, u32);
    unsafe {
        asm!("rdmsr", in("ecx") msr, out("eax") lo, out("edx") hi, options(nomem, nostack));
    }
    ((hi as u64) << 32) | lo as u64
}

pub(crate) fn kernel_cr3() -> u64 {
    KERNEL_CR3.load(Ordering::Relaxed)
}

pub(crate) fn restore_kernel_cr3() {
    let cr3 = KERNEL_CR3.load(Ordering::Relaxed);
    unsafe {
        asm!("mov cr3, {}", in(reg) cr3, options(nostack, preserves_flags));
    }
}

/// Load the runtime GDT (kernel + user segments + TSS), enable SYSCALL
/// and NX in EFER, and point LSTAR at the syscall entry stub.
pub(crate) fn init() {
    unsafe {
        // Enable SSE/SSE2 for compiled ring-3 code (real MinGW/UCRT
        // binaries use pxor/movaps for zeroing and copies): clear
        // CR0.EM, set CR0.MP, and set CR4.OSFXSR + OSXMMEXCPT.
        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack));
        cr0 &= !(1 << 2);
        cr0 |= 1 << 1;
        asm!("mov cr0, {}", in(reg) cr0, options(nomem, nostack));
        let mut cr4: u64;
        asm!("mov {}, cr4", out(reg) cr4, options(nomem, nostack));
        cr4 |= (1 << 9) | (1 << 10);
        asm!("mov cr4, {}", in(reg) cr4, options(nomem, nostack));
        let cr3: u64;
        asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack));
        KERNEL_CR3.store(cr3, Ordering::Relaxed);

        let kstack_top = (&raw const KSTACK as *const u8 as u64) + 32 * 1024;
        TSS.rsp0 = kstack_top;
        USER_KSTACK_TOP = kstack_top;

        let tss_base = &raw const TSS as *const Tss as u64;
        let tss_limit = core::mem::size_of::<Tss>() as u64 - 1;
        let low = (tss_limit & 0xffff)
            | ((tss_base & 0xffff) << 16)
            | (((tss_base >> 16) & 0xff) << 32)
            | (0x89u64 << 40)
            | (((tss_limit >> 16) & 0xf) << 48)
            | (((tss_base >> 24) & 0xff) << 56);
        let high = tss_base >> 32;

        GDT[0] = 0;
        GDT[1] = 0x00AF_9A00_0000_FFFF; // 0x08 kernel code
        GDT[2] = 0x00CF_9200_0000_FFFF; // 0x10 kernel data
        GDT[3] = 0x00AF_FA00_0000_FFFF; // 0x18 user code (DPL3)
        GDT[4] = 0x00CF_F200_0000_FFFF; // 0x20 user data (DPL3)
        GDT[5] = low;
        GDT[6] = high;

        GDT_PTR.limit = (7 * 8 - 1) as u16;
        GDT_PTR.base = &raw const GDT as *const u64 as u64;
        usermode_load_gdt(&raw const GDT_PTR);

        let mut efer = rdmsr(0xC000_0080);
        efer |= (1 << 0) | (1 << 11); // SCE | NXE
        wrmsr(0xC000_0080, efer);
        wrmsr(0xC000_0081, 0x08u64 << 32); // STAR: kernel CS = 0x08
        wrmsr(0xC000_0082, syscall_entry as *const () as u64); // LSTAR
        wrmsr(0xC000_0084, 0x600); // FMASK: clear IF + DF on syscall entry
        kprintln!("  usermode: GDT+TSS loaded, SYSCALL/NX enabled (ring 3 isolation)");
    }
}

fn table_addr(t: *const Table) -> u64 {
    t as u64
}

/// Reset the per-process user address space (tables + frame pool).
pub(crate) fn user_reset() {
    unsafe {
        for t in [
            &raw mut U_PML4,
            &raw mut U_PDPT,
            &raw mut U_PD5,
            &raw mut U_PD6,
            &raw mut U_PD7,
            &raw mut U_PT_IMG0,
            &raw mut U_PT_IMG1,
            &raw mut U_PT_STACK,
            &raw mut U_PT_DLL0,
            &raw mut U_PT_DLL1,
            &raw mut U_PT_STUB,
            &raw mut U_PT_HEAP,
        ] {
            (*t).0 = [0; 512];
        }
        POOL_NEXT = 0;
        HEAP_NEXT = 0;
        CALLBACK_ACTIVE = false;
        CALLBACK_DLLMAIN = false;
        U_PML4.0[0] = table_addr(&raw const U_PDPT) | 0x7;
        for i in 0..4 {
            U_PDPT.0[i] = pdpt[i] | 0x3; // supervisor-only kernel identity map
        }
        U_PDPT.0[5] = table_addr(&raw const U_PD5) | 0x7;
        U_PDPT.0[6] = table_addr(&raw const U_PD6) | 0x7;
        U_PDPT.0[7] = table_addr(&raw const U_PD7) | 0x7;
        U_PD5.0[0] = table_addr(&raw const U_PT_IMG0) | 0x7;
        U_PD5.0[1] = table_addr(&raw const U_PT_IMG1) | 0x7;
        U_PD6.0[0] = table_addr(&raw const U_PT_STACK) | 0x7;
        U_PD6.0[256] = table_addr(&raw const U_PT_DLL0) | 0x7;
        U_PD6.0[257] = table_addr(&raw const U_PT_DLL1) | 0x7;
        U_PD7.0[0] = table_addr(&raw const U_PT_STUB) | 0x7;
        U_PD7.0[128] = table_addr(&raw const U_PT_HEAP) | 0x7;
    }
}

pub(crate) fn user_cr3() -> u64 {
    table_addr(&raw const U_PML4)
}

pub(crate) fn alloc_frame() -> Option<u64> {
    unsafe {
        if POOL_NEXT >= POOL_PAGES {
            return None;
        }
        let base = &raw const POOL as *const Pool as u64;
        let pa = base + (POOL_NEXT as u64) * 4096;
        POOL_NEXT += 1;
        core::ptr::write_bytes(pa as *mut u8, 0, 4096);
        Some(pa)
    }
}

fn pt_for(va: u64) -> Option<(*mut Table, usize)> {
    unsafe {
        if (IMAGE_VA..IMAGE_VA + 4 * 1024 * 1024).contains(&va) {
            let idx = ((va - IMAGE_VA) / 4096) as usize;
            return Some((
                if idx < 512 { &raw mut U_PT_IMG0 } else { &raw mut U_PT_IMG1 },
                idx % 512,
            ));
        }
        if (STACK_VA..STACK_VA + 2 * 1024 * 1024).contains(&va) {
            return Some((&raw mut U_PT_STACK, ((va - STACK_VA) / 4096) as usize));
        }
        if (DLL_VA..DLL_VA + 4 * 1024 * 1024).contains(&va) {
            let idx = ((va - DLL_VA) / 4096) as usize;
            return Some((
                if idx < 512 { &raw mut U_PT_DLL0 } else { &raw mut U_PT_DLL1 },
                idx % 512,
            ));
        }
        if (STUB_VA..STUB_VA + 2 * 1024 * 1024).contains(&va) {
            return Some((&raw mut U_PT_STUB, ((va - STUB_VA) / 4096) as usize));
        }
        if (HEAP_VA..HEAP_VA + HEAP_SIZE as u64).contains(&va) {
            return Some((&raw mut U_PT_HEAP, ((va - HEAP_VA) / 4096) as usize));
        }
        None
    }
}

pub(crate) fn map_page(va: u64, pa: u64, writable: bool, executable: bool) -> bool {
    let Some((pt, idx)) = pt_for(va) else { return false };
    let mut pte = pa | 0x5; // present | user
    if writable {
        pte |= 0x2;
    }
    if !executable {
        pte |= NX;
    }
    unsafe {
        (*pt).0[idx] = pte;
    }
    true
}

/// Map `len` bytes of freshly allocated zeroed frames at `va`; returns
/// the first physical frame so the loader can fill it through the
/// identity map before launch.
pub(crate) fn map_fresh(va: u64, len: usize, writable: bool, executable: bool) -> Option<u64> {
    let pages = (len + 4095) / 4096;
    let mut first = 0u64;
    for i in 0..pages {
        let pa = alloc_frame()?;
        if i == 0 {
            first = pa;
        }
        if !map_page(va + (i as u64) * 4096, pa, writable, executable) {
            return None;
        }
    }
    Some(first)
}

pub(crate) fn translate(va: u64) -> Option<(u64, bool)> {
    unsafe {
        let l4 = (va >> 39) & 0x1ff;
        if l4 != 0 {
            return None;
        }
        let pml4e = U_PML4.0[0];
        if pml4e & 0x5 != 0x5 {
            return None;
        }
        let pdpte = U_PDPT.0[((va >> 30) & 0x1ff) as usize];
        if pdpte & 0x5 != 0x5 {
            return None;
        }
        let pd = pdpte & 0x000f_ffff_ffff_f000;
        let pde = *((pd + ((va >> 21) & 0x1ff) * 8) as *const u64);
        if pde & 0x5 != 0x5 || pde & 0x80 != 0 {
            return None;
        }
        let pt = pde & 0x000f_ffff_ffff_f000;
        let pte = *((pt + ((va >> 12) & 0x1ff) * 8) as *const u64);
        if pte & 0x5 != 0x5 {
            return None;
        }
        let pa = (pte & 0x000f_ffff_ffff_f000) | (va & 0xfff);
        Some((pa, pte & 0x2 != 0))
    }
}

pub(crate) fn copy_from_user(va: u64, dst: &mut [u8]) -> bool {
    let mut done = 0usize;
    while done < dst.len() {
        let cur = match va.checked_add(done as u64) {
            Some(v) => v,
            None => return false,
        };
        let Some((pa, _)) = translate(cur) else { return false };
        let off = (cur & 0xfff) as usize;
        let n = core::cmp::min(4096 - off, dst.len() - done);
        unsafe {
            core::ptr::copy_nonoverlapping(pa as *const u8, dst.as_mut_ptr().add(done), n);
        }
        done += n;
    }
    true
}

pub(crate) fn copy_to_user(va: u64, src: &[u8]) -> bool {
    let mut done = 0usize;
    while done < src.len() {
        let cur = match va.checked_add(done as u64) {
            Some(v) => v,
            None => return false,
        };
        let Some((pa, writable)) = translate(cur) else { return false };
        if !writable {
            return false;
        }
        let off = (cur & 0xfff) as usize;
        let n = core::cmp::min(4096 - off, src.len() - done);
        unsafe {
            core::ptr::copy_nonoverlapping(src.as_ptr().add(done), pa as *mut u8, n);
        }
        done += n;
    }
    true
}

pub(crate) fn read_u64(va: u64) -> Option<u64> {
    let mut b = [0u8; 8];
    if copy_from_user(va, &mut b) { Some(u64::from_le_bytes(b)) } else { None }
}
pub(crate) fn read_u32(va: u64) -> Option<u32> {
    let mut b = [0u8; 4];
    if copy_from_user(va, &mut b) { Some(u32::from_le_bytes(b)) } else { None }
}
pub(crate) fn write_u32(va: u64, v: u32) -> bool {
    copy_to_user(va, &v.to_le_bytes())
}
pub(crate) fn write_u64(va: u64, v: u64) -> bool {
    copy_to_user(va, &v.to_le_bytes())
}

/// Read a NUL-terminated UTF-16LE string from user memory into UTF-8.
pub(crate) fn read_utf16(va: u64, out: &mut [u8]) -> Option<usize> {
    let mut n = 0usize;
    let mut i = 0u64;
    loop {
        let mut raw = [0u8; 2];
        if !copy_from_user(va + i * 2, &mut raw) {
            return None;
        }
        let unit = u16::from_le_bytes(raw);
        if unit == 0 {
            break;
        }
        let mut cp = unit as u32;
        if (0xD800..0xDC00).contains(&unit) {
            let mut raw2 = [0u8; 2];
            if !copy_from_user(va + (i + 1) * 2, &mut raw2) {
                return None;
            }
            let low = u16::from_le_bytes(raw2);
            if (0xDC00..0xE000).contains(&low) {
                cp = 0x10000 + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                i += 1;
            }
        }
        if let Some(ch) = char::from_u32(cp) {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            if n + s.len() > out.len() {
                break;
            }
            out[n..n + s.len()].copy_from_slice(s.as_bytes());
            n += s.len();
        }
        i += 1;
        if i > 4096 {
            return None;
        }
    }
    Some(n)
}

/// Read `count` UTF-16LE code units from user memory into UTF-8.
pub(crate) fn read_utf16_n(va: u64, count: u64, out: &mut [u8]) -> Option<usize> {
    let mut n = 0usize;
    let mut i = 0u64;
    while i < count {
        let mut raw = [0u8; 2];
        if !copy_from_user(va + i * 2, &mut raw) {
            return None;
        }
        let unit = u16::from_le_bytes(raw);
        let mut cp = unit as u32;
        if (0xD800..0xDC00).contains(&unit) && i + 1 < count {
            let mut raw2 = [0u8; 2];
            if !copy_from_user(va + (i + 1) * 2, &mut raw2) {
                return None;
            }
            let low = u16::from_le_bytes(raw2);
            if (0xDC00..0xE000).contains(&low) {
                cp = 0x10000 + (((unit as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                i += 1;
            }
        }
        if let Some(ch) = char::from_u32(cp) {
            let mut buf = [0u8; 4];
            let s = ch.encode_utf8(&mut buf);
            if n + s.len() > out.len() {
                break;
            }
            out[n..n + s.len()].copy_from_slice(s.as_bytes());
            n += s.len();
        }
        i += 1;
    }
    Some(n)
}

/// Map the syscall trampoline page and fill it with 16-byte stubs:
/// `mov r10, rcx; mov eax, id; syscall; ret` (arg1 survives in r10).
pub(crate) fn build_stubs(count: u32, callback_id: u32) -> bool {
    let Some(pa) = map_fresh(STUB_VA, 4096, false, true) else { return false };
    STUB_PA.store(pa, Ordering::Relaxed);
    let mem = pa as *mut u8;
    unsafe {
        for id in 0..count {
            let p = mem.add((id as usize) * STUB_STRIDE as usize);
            // mov r10, rcx
            core::ptr::write_bytes(p, 0, STUB_STRIDE as usize);
            p.add(0).write_volatile(0x4c);
            p.add(1).write_volatile(0x8b);
            p.add(2).write_volatile(0xd1);
            // mov eax, imm32
            p.add(3).write_volatile(0xb8);
            let b = id.to_le_bytes();
            for j in 0..4 {
                p.add(4 + j).write_volatile(b[j]);
            }
            // syscall; ret
            p.add(8).write_volatile(0x0f);
            p.add(9).write_volatile(0x05);
            p.add(10).write_volatile(0xc3);
        }
        // Dedicated callback-return stub: mov r10, rax; mov eax, id; syscall; ret.
        let p = mem.add(CALLBACK_STUB_OFF);
        core::ptr::write_bytes(p, 0, 16);
        p.add(0).write_volatile(0x49);
        p.add(1).write_volatile(0x89);
        p.add(2).write_volatile(0xc2);
        p.add(3).write_volatile(0xb8);
        let b = callback_id.to_le_bytes();
        for j in 0..4 {
            p.add(4 + j).write_volatile(b[j]);
        }
        p.add(8).write_volatile(0x0f);
        p.add(9).write_volatile(0x05);
        p.add(10).write_volatile(0xc3);
    }
    true
}

const CALLBACK_STUB_OFF: usize = 0xF00;
const DLLMAIN_SYS_TRAMP_OFF: usize = 0x800;
const DLLMAIN_CB_TRAMP_OFF: usize = 0x900;

pub(crate) fn callback_stub() -> u64 {
    STUB_VA + CALLBACK_STUB_OFF as u64
}

/// Write a tiny ring-3 DllMain caller into the executable stub page.
/// It calls `entry(hinst, DLL_PROCESS_ATTACH, 0)` with the Windows x64
/// ABI; `via_syscall` returns through `SYS_DLLMAIN_RETURN` (initial
/// load, called from `run_user`), otherwise it returns via `ret` to
/// the callback stub (dynamic LoadLibraryA inside a syscall).
pub(crate) fn prepare_dllmain_trampoline(entry: u64, hinst: u64, via_syscall: bool) -> u64 {
    const SYS_CALL: [u8; 68] = [
        0x48, 0x83, 0xec, 0x38, 0x48, 0xb9, 0x88, 0x77, 0x66, 0x55, 0x44,
        0x33, 0x22, 0x11, 0x48, 0x89, 0x4c, 0x24, 0x20, 0xba, 0x01, 0x00,
        0x00, 0x00, 0x45, 0x31, 0xc0, 0x48, 0xb8, 0x11, 0x22, 0x33, 0x44,
        0x55, 0x66, 0x77, 0x88, 0xff, 0xd0, 0x85, 0xc0, 0x74, 0x07, 0x48,
        0x8b, 0x44, 0x24, 0x20, 0xeb, 0x02, 0x31, 0xc0, 0x48, 0x83, 0xc4,
        0x38, 0x49, 0x89, 0xc2, 0xb8, 0x34, 0x00, 0x00, 0x00, 0x0f, 0x05,
        0x0f, 0x0b,
    ];
    const RET_CALL: [u8; 57] = [
        0x48, 0x83, 0xec, 0x38, 0x48, 0xb9, 0x88, 0x77, 0x66, 0x55, 0x44,
        0x33, 0x22, 0x11, 0x48, 0x89, 0x4c, 0x24, 0x20, 0xba, 0x01, 0x00,
        0x00, 0x00, 0x45, 0x31, 0xc0, 0x48, 0xb8, 0x11, 0x22, 0x33, 0x44,
        0x55, 0x66, 0x77, 0x88, 0xff, 0xd0, 0x85, 0xc0, 0x74, 0x07, 0x48,
        0x8b, 0x44, 0x24, 0x20, 0xeb, 0x02, 0x31, 0xc0, 0x48, 0x83, 0xc4,
        0x38, 0xc3,
    ];
    let (off, mut code): (usize, [u8; 68]) = if via_syscall {
        (DLLMAIN_SYS_TRAMP_OFF, SYS_CALL)
    } else {
        let mut c = [0u8; 68];
        c[..RET_CALL.len()].copy_from_slice(&RET_CALL);
        (DLLMAIN_CB_TRAMP_OFF, c)
    };
    code[6..14].copy_from_slice(&hinst.to_le_bytes());
    code[29..37].copy_from_slice(&entry.to_le_bytes());
    let pa = STUB_PA.load(Ordering::Relaxed);
    if pa != 0 {
        unsafe {
            core::ptr::copy_nonoverlapping(code.as_ptr(), (pa as *mut u8).add(off), code.len());
        }
    }
    STUB_VA + off as u64
}

/// Allocate zeroed user pages from the heap region and return their VA.
pub(crate) fn alloc_user(size: usize) -> Option<u64> {
    let len = (size + 4095) & !4095;
    if len == 0 {
        return None;
    }
    unsafe {
        if HEAP_NEXT as usize + len > HEAP_SIZE {
            return None;
        }
        let va = HEAP_VA + HEAP_NEXT;
        map_fresh(va, len, true, false)?;
        HEAP_NEXT += len as u64;
        Some(va)
    }
}

pub(crate) fn heap_remaining() -> usize {
    unsafe { HEAP_SIZE.saturating_sub(HEAP_NEXT as usize) }
}

/// Redirect the current syscall's user frame to call a user-mode
/// callback (WndProc). The original frame is saved; when the callback
/// returns it hits the callback stub, which enters the kernel with
/// `SYS_CALLBACK_RETURN`, and `callback_end` restores the frame.
pub(crate) fn callback_begin(
    frame: *mut UserFrame,
    target: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> bool {
    unsafe {
        if CALLBACK_ACTIVE {
            return false;
        }
        let f = &mut *frame;
        let raw = core::slice::from_raw_parts(frame as *const u64, 19);
        CALLBACK_SAVE.copy_from_slice(raw);
        let base = (f.rsp - 0x200) & !0xF;
        let new_rsp = base - 8;
        let ret = callback_stub();
        if !copy_to_user(new_rsp, &ret.to_le_bytes()) {
            return false;
        }
        CALLBACK_ACTIVE = true;
        f.rip = target;
        f.rcx = a1;
        f.rdx = a2;
        f.r8 = a3;
        f.r9 = a4;
        f.rax = 0;
        f.rsp = new_rsp;
        f.rflags = (f.rflags | 0x200) & !0x100;
        true
    }
}

pub(crate) fn callback_active() -> bool {
    unsafe { CALLBACK_ACTIVE }
}

/// Like `callback_begin`, but marks the callback as a DllMain call so
/// the return path logs it separately from WndProc.
pub(crate) fn callback_begin_dllmain(
    frame: *mut UserFrame,
    target: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> bool {
    if callback_begin(frame, target, a1, a2, a3, a4) {
        unsafe { CALLBACK_DLLMAIN = true; }
        true
    } else {
        false
    }
}

pub(crate) fn callback_is_dllmain() -> bool {
    unsafe { CALLBACK_DLLMAIN }
}

/// Restore the frame saved by `callback_begin`, delivering the
/// callback's return value as the original syscall's return value.
pub(crate) fn callback_end(frame: *mut UserFrame, retval: u64) -> bool {
    unsafe {
        if !CALLBACK_ACTIVE {
            return false;
        }
        let f = &mut *frame;
        let saved = CALLBACK_SAVE;
        f.r15 = saved[0];
        f.r14 = saved[1];
        f.r13 = saved[2];
        f.r12 = saved[3];
        f.r10 = saved[4];
        f.r9 = saved[5];
        f.r8 = saved[6];
        f.rbp = saved[7];
        f.rdi = saved[8];
        f.rsi = saved[9];
        f.rdx = saved[10];
        f.rcx = saved[11];
        f.rbx = saved[12];
        f.rax = retval;
        f.rip = saved[14];
        f.cs = saved[15];
        f.rflags = saved[16];
        f.rsp = saved[17];
        f.ss = saved[18];
        CALLBACK_ACTIVE = false;
        CALLBACK_DLLMAIN = false;
        true
    }
}

pub(crate) fn stub_for(id: u32) -> u64 {
    STUB_VA + (id as u64) * STUB_STRIDE
}

pub(crate) fn map_stack() -> bool {
    map_fresh(STACK_VA, STACK_SIZE, true, false).is_some()
}

/// Enter ring 3 at `entry` with `stack` (RSP) and run until
/// ExitProcess or a ring-3 fault unwinds. Returns (code, killed).
pub(crate) fn run_user(entry: u64, stack: u64) -> (i32, bool) {
    unsafe {
        USER_EXIT_CODE = 0;
        EXIT_KILLED = false;
        usermode_enter(entry, stack, user_cr3());
        let code = USER_EXIT_CODE;
        let killed = EXIT_KILLED;
        restore_kernel_cr3();
        (code, killed)
    }
}

/// Leave ring 3 from a syscall or fault handler: record the result,
/// restore the kernel CR3 and unwind to the caller of run_user.
pub(crate) fn leave(code: i32, killed: bool) -> ! {
    unsafe {
        EXIT_KILLED = killed;
        restore_kernel_cr3();
        usermode_exit(code);
    }
}

// --- Fault handling (IDT vectors 0..31) ---

global_asm!(r#"
    .section .text
    .macro ISR_NOERR n
isr_\n:
    push 0
    push \n
    jmp isr_common
    .endm
    .macro ISR_ERR n
isr_\n:
    push \n
    jmp isr_common
    .endm
    ISR_NOERR 0
    ISR_NOERR 1
    ISR_NOERR 2
    ISR_NOERR 3
    ISR_NOERR 4
    ISR_NOERR 5
    ISR_NOERR 6
    ISR_NOERR 7
    ISR_ERR 8
    ISR_NOERR 9
    ISR_ERR 10
    ISR_ERR 11
    ISR_ERR 12
    ISR_ERR 13
    ISR_ERR 14
    ISR_NOERR 15
    ISR_NOERR 16
    ISR_ERR 17
    ISR_NOERR 18
    ISR_NOERR 19
    ISR_NOERR 20
    ISR_ERR 21
    ISR_NOERR 22
    ISR_NOERR 23
    ISR_NOERR 24
    ISR_NOERR 25
    ISR_NOERR 26
    ISR_NOERR 27
    ISR_NOERR 28
    ISR_ERR 29
    ISR_ERR 30
    ISR_NOERR 31
isr_common:
    push rax
    push rbx
    push rcx
    push rdx
    push rsi
    push rdi
    push rbp
    push r8
    push r9
    push r10
    push r11
    push r12
    push r13
    push r14
    push r15
    mov rdi, rsp
    call fault_dispatch_rust
1:  hlt
    jmp 1b
    .section .rodata
    .global isr_table
isr_table:
    .quad isr_0, isr_1, isr_2, isr_3, isr_4, isr_5, isr_6, isr_7
    .quad isr_8, isr_9, isr_10, isr_11, isr_12, isr_13, isr_14, isr_15
    .quad isr_16, isr_17, isr_18, isr_19, isr_20, isr_21, isr_22, isr_23
    .quad isr_24, isr_25, isr_26, isr_27, isr_28, isr_29, isr_30, isr_31
"#);

extern "C" {
    static isr_table: [u64; 32];
}

pub(crate) fn isr_stub(vector: usize) -> u64 {
    unsafe { isr_table[vector] }
}

#[no_mangle]
pub extern "C" fn fault_dispatch_rust(frame: *const FaultFrame) -> ! {
    let f = unsafe { &*frame };
    let names = [
        "DE", "DB", "NMI", "BP", "OF", "BR", "UD", "NM", "DF", "MF", "TS", "NP", "SS", "GP", "PF",
        "RSVD", "MF", "AC", "MC", "XM", "VE", "CP", "RSVD", "RSVD", "RSVD", "RSVD", "RSVD", "RSVD",
        "HV", "VC", "SX", "RSVD",
    ];
    let name = names.get(f.vector as usize).copied().unwrap_or("?");
    if f.cs & 3 == 3 {
        kprintln!(
            "[pe] ring3 fault: #{} (vector {}) err {:#x} rip {:#x} rsp {:#x} -> process killed (user isolation OK)",
            name, f.vector, f.err, f.rip, f.rsp
        );
        leave(0xC000_0005u32 as i32, true);
    }
    kprintln!(
        "[kernel] fault: #{} (vector {}) err {:#x} rip {:#x} rsp {:#x} cs {:#x}",
        name, f.vector, f.err, f.rip, f.rsp, f.cs
    );
    loop {
        unsafe { asm!("hlt") };
    }
}

const _: () = assert!(core::mem::size_of::<UserFrame>() == 19 * 8);
