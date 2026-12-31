//! ParsaOS x86_64 bring-up stub.
//!
//! Boot: Multiboot1 (QEMU `-kernel`), 32-bit entry in `boot.S`-style
//! global_asm below: identity page tables (1 GiB via 2 MiB pages),
//! PAE + EFER.LME + paging, 64-bit GDT, far jump to `kernel_main`.
//! Then: COM1 serial, IDT, PIC remap, PIT at 100 Hz, tick counter.

#![no_std]
#![no_main]

use core::arch::{asm, global_asm};
use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicU64, Ordering};

mod desktop;
mod hda;
mod pe;
mod usb;
mod usermode;

// Multiboot1 header + 32-bit entry -> long mode.
global_asm!(
    r#"
    .section .note.Xen, "a"
    .align 4
    .long 4
    .long 4
    .long 18
    .ascii "Xen\0"
    .long _start
    .section .multiboot, "a"
    .align 4
    // Multiboot1 header: request memory info + a 1280x720x32 linear
    // framebuffer so GRUB (ISO) and other multiboot loaders set a
    // real graphics mode for bare-metal PCs.
    .long 0x1BADB002
    .long 0x00000006
    .long -(0x1BADB002 + 0x00000006)
    .long 0
    .long 0
    .long 0
    .long 0
    .long 0
    .long 0
    .long 1280
    .long 720
    .long 32

    .section .data
    .align 8
boot_mbi:
    .quad 0
boot_magic:
    .quad 0

    .section .bss
    .align 4096
    .global pml4
pml4: .skip 4096
    .global pdpt
pdpt: .skip 4096
    .global pd
pd:   .skip 16384
    .align 16
stack_bottom: .skip 16384
stack_top:

    .section .rodata
    .align 8
gdt64:
    .quad 0
    .quad 0x00AF9A000000FFFF
    .quad 0x00CF92000000FFFF
gdt64_ptr:
    .word 23
    .long gdt64

    .section .text
    .code32
    .global _start
_start:
    mov [boot_mbi], ebx
    mov [boot_magic], eax
    mov esp, offset stack_top
    // PML4[0] -> PDPT, PDPT[0] -> PD, PD[i] = i*2MiB | present|write|huge
    mov eax, offset pdpt
    or eax, 0x3
    mov [pml4], eax
    xor ecx, ecx
0:
    mov eax, ecx
    shl eax, 12
    add eax, offset pd
    or eax, 0x3
    mov [pdpt + ecx*8], eax
    inc ecx
    cmp ecx, 4
    jne 0b
    xor ecx, ecx
1:
    mov eax, ecx
    shl eax, 21
    or eax, 0x83
    mov [pd + ecx*8], eax
    mov edx, ecx
    shr edx, 11
    mov [pd + ecx*8 + 4], edx
    inc ecx
    cmp ecx, 2048
    jne 1b
    // CR3, PAE, EFER.LME, paging on
    mov eax, offset pml4
    mov cr3, eax
    mov eax, cr4
    or eax, 1 << 5
    mov cr4, eax
    mov ecx, 0xC0000080
    rdmsr
    or eax, 1 << 8
    wrmsr
    mov eax, cr0
    or eax, (1 << 31) | (1 << 0)
    mov cr0, eax
    lgdt [gdt64_ptr]
    jmp 0x08, offset long_mode
    .code64
long_mode:
    mov ax, 0x10
    mov ds, ax
    mov es, ax
    mov ss, ax
    mov rsp, offset stack_top
    mov edi, dword ptr [boot_mbi]
    mov esi, dword ptr [boot_magic]
    call kernel_main
2:  hlt
    jmp 2b
    "#
);

const COM1: u16 = 0x3F8;

pub(crate) unsafe fn outb(port: u16, val: u8) {
    asm!("out dx, al", in("dx") port, in("al") val, options(nomem, nostack));
}
pub(crate) unsafe fn inb(port: u16) -> u8 {
    let v: u8;
    asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack));
    v
}
pub(crate) unsafe fn outw(port: u16, val: u16) {
    asm!("out dx, ax", in("dx") port, in("ax") val, options(nomem, nostack));
}
pub(crate) unsafe fn inw(port: u16) -> u16 {
    let v: u16;
    asm!("in ax, dx", in("dx") port, out("ax") v, options(nomem, nostack));
    v
}
pub(crate) unsafe fn outl(port: u16, val: u32) {
    asm!("out dx, eax", in("dx") port, in("eax") val, options(nomem, nostack));
}
pub(crate) unsafe fn inl(port: u16) -> u32 {
    let v: u32;
    asm!("in eax, dx", in("dx") port, out("eax") v, options(nomem, nostack));
    v
}
unsafe fn io_wait() {
    outb(0x80, 0);
}

pub(crate) struct Serial;
impl Write for Serial {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            unsafe {
                while inb(COM1 + 5) & 0x20 == 0 {}
                outb(COM1, b);
            }
        }
        Ok(())
    }
}

#[macro_export]
macro_rules! kprintln {
    ($($arg:tt)*) => {{
        let _ = writeln!($crate::Serial, $($arg)*);
    }};
}

pub(crate) static TICKS: AtomicU64 = AtomicU64::new(0);

extern "C" {
    static mut pdpt: [u64; 512];
    static mut pd: [u64; 2048];
}

#[repr(align(4096))]
struct MmioPd([u64; 512]);
static mut MMIO_PDS: [MmioPd; 4] = [const { MmioPd([0; 512]) }; 4];
static mut MMIO_PD_PDPT: [usize; 4] = [usize::MAX; 4];

/// Identity-map an MMIO BAR range with uncached (PWT+PCD) 2 MiB pages.
/// Below 4 GiB the boot page directory's huge entries are updated in
/// place; above 4 GiB a page directory is taken from a small static
/// pool and linked into the PDPT (covers up to 512 GiB). This lets
/// real PCs keep their firmware-assigned 64-bit BARs instead of being
/// forced into a possibly-unrouted address below 4 GiB.
pub(crate) fn map_mmio_2m(addr: u64, size: u64) -> bool {
    if size == 0 {
        return true;
    }
    let start = addr & !0x1F_FFFF;
    let end = addr.saturating_add(size).saturating_add(0x1F_FFFF) & !0x1F_FFFF;
    if end < start {
        return false;
    }
    unsafe {
        let pd_ptr = core::ptr::addr_of_mut!(pd) as *mut [u64; 2048];
        let pdpt_ptr = core::ptr::addr_of_mut!(pdpt) as *mut [u64; 512];
        let pool = core::ptr::addr_of_mut!(MMIO_PDS) as *mut MmioPd;
        let mut a = start;
        while a < end {
            if a < 0x1_0000_0000 {
                let idx = ((a >> 21) & 0x7FF) as usize;
                (*pd_ptr)[idx] = (a & !0x1F_FFFF) | 0x9B;
            } else {
                if a >= 512u64 * 1024 * 1024 * 1024 {
                    return false;
                }
                if (a >> 39) & 0x1FF != 0 {
                    return false;
                }
                let pdpt_idx = ((a >> 30) & 0x1FF) as usize;
                let mut slot = usize::MAX;
                let mut i = 0;
                while i < 4 {
                    if MMIO_PD_PDPT[i] == pdpt_idx {
                        slot = i;
                        break;
                    }
                    i += 1;
                }
                if slot == usize::MAX {
                    let mut i = 0;
                    while i < 4 {
                        if MMIO_PD_PDPT[i] == usize::MAX {
                            MMIO_PD_PDPT[i] = pdpt_idx;
                            slot = i;
                            break;
                        }
                        i += 1;
                    }
                }
                if slot == usize::MAX {
                    return false;
                }
                let table = pool.add(slot);
                if (*pdpt_ptr)[pdpt_idx] == 0 {
                    (*pdpt_ptr)[pdpt_idx] = (table as u64) | 0x3;
                }
                let idx = ((a >> 21) & 0x1FF) as usize;
                let entries = core::ptr::addr_of_mut!((*table).0) as *mut [u64; 512];
                (*entries)[idx] = (a & !0x1F_FFFF) | 0x9B;
            }
            a += 0x20_0000;
        }
        asm!("mov rax, cr3", "mov cr3, rax", out("rax") _, options(nostack));
    }
    true
}

// --- IDT ---
#[repr(C, packed)]
#[derive(Clone, Copy)]
struct IdtEntry {
    offset_low: u16,
    selector: u16,
    ist: u8,
    type_attr: u8,
    offset_mid: u16,
    offset_high: u32,
    zero: u32,
}
impl IdtEntry {
    const fn missing() -> Self {
        IdtEntry { offset_low: 0, selector: 0, ist: 0, type_attr: 0, offset_mid: 0, offset_high: 0, zero: 0 }
    }
    fn set(&mut self, handler: u64) {
        self.offset_low = handler as u16;
        self.selector = 0x08;
        self.ist = 0;
        self.type_attr = 0x8E; // present, ring0, interrupt gate
        self.offset_mid = (handler >> 16) as u16;
        self.offset_high = (handler >> 32) as u32;
        self.zero = 0;
    }
}

static mut IDT: [IdtEntry; 256] = [IdtEntry::missing(); 256];

#[no_mangle]
pub extern "C" fn timer_handler_rust() {
    let t = TICKS.fetch_add(1, Ordering::Relaxed) + 1;
    if t % 100 == 0 {
        kprintln!("tick {}", t / 100);
    }
    unsafe { outb(0x20, 0x20) }; // PIC EOI
}

extern "C" { fn timer_stub(); }
// Interrupt entry stubs — assembly because only asm can save the
// interrupted registers and `iretq` back. Contract: the CPU has
// already pushed SS/RSP/RFLAGS/CS/RIP; timer_stub additionally
// saves exactly the caller-saved registers (rax/rcx/rdx/rsi/rdi/
// r8-r11) around the Rust handler, which itself preserves the
// callee-saved ones per the SysV ABI — so the interrupted context
// survives whole. (No task switching here yet, unlike aarch64's
// exception-frame switch in kernel/arch/aarch64/src/exceptions.rs.)
global_asm!(r#"
    .section .text
    .global timer_stub
timer_stub:
    push rax; push rcx; push rdx; push rsi; push rdi; push r8; push r9; push r10; push r11
    call timer_handler_rust
    pop r11; pop r10; pop r9; pop r8; pop rdi; pop rsi; pop rdx; pop rcx; pop rax
    iretq
"#);

/// Framebuffer reported by the multiboot loader (GRUB or the
/// ParsaOS BIOS boot image), when it set a linear graphics mode.
fn read_multiboot_fb(mbi: u64, magic: u64) -> Option<desktop::BootFb> {
    if magic != 0x2BAD_B002 || mbi == 0 {
        return None;
    }
    unsafe {
        let base = mbi as *const u8;
        let flags = core::ptr::read_unaligned(base as *const u32);
        if flags & 0x200 != 0 {
            let name_ptr = core::ptr::read_unaligned(base.add(64) as *const u32) as *const u8;
            let mut name = [0u8; 64];
            let mut n = 0usize;
            while n < 63 {
                let b = core::ptr::read_volatile(name_ptr.add(n));
                if b == 0 {
                    break;
                }
                name[n] = b;
                n += 1;
            }
            if let Ok(s) = core::str::from_utf8(&name[..n]) {
                kprintln!("  boot: multiboot loader \"{}\"", s);
            }
        }
        if flags & 0x1000 == 0 {
            kprintln!("  boot: multiboot magic {:#x}, no framebuffer info (flags {:#x})", magic, flags);
            return None;
        }
        let addr = core::ptr::read_unaligned(base.add(88) as *const u64) as usize;
        let pitch = core::ptr::read_unaligned(base.add(96) as *const u32) as usize;
        let width = core::ptr::read_unaligned(base.add(100) as *const u32) as usize;
        let height = core::ptr::read_unaligned(base.add(104) as *const u32) as usize;
        let bpp = core::ptr::read_volatile(base.add(108));
        let fb_type = core::ptr::read_volatile(base.add(109));
        kprintln!(
            "  boot: multiboot framebuffer {}x{}x{} at {:#x} pitch {} type {}",
            width, height, bpp, addr, pitch, fb_type
        );
        if fb_type != 1 || bpp != 32 || addr == 0 || width < desktop::W || height < desktop::H || pitch < width * 4 {
            return None;
        }
        Some(desktop::BootFb { addr, pitch, width, height })
    }
}

#[no_mangle]
pub extern "C" fn kernel_main(mbi: u64, magic: u64) -> ! {
    unsafe {
        // COM1 init 38400 8n1
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x80);
        outb(COM1 + 0, 0x03);
        outb(COM1 + 1, 0x00);
        outb(COM1 + 3, 0x03);
        outb(COM1 + 2, 0xC7);
        outb(COM1 + 4, 0x0B);
    }
    kprintln!("ParsaOS x86_64: hello from x86_64");
    kprintln!("  milestone 29: bare-metal multiboot boot (BIOS image / GRUB ISO) + desktop");
    let boot_fb = read_multiboot_fb(mbi, magic);

    usermode::init();
    unsafe {
        for i in 0..32 {
            IDT[i].set(usermode::isr_stub(i));
        }
        IDT[32].set(timer_stub as *const () as u64);
        IDT[33].set(desktop::kbd_stub as *const () as u64);
        #[repr(C, packed)]
        struct IdtPtr { limit: u16, base: u64 }
        let ptr = IdtPtr { limit: (core::mem::size_of::<[IdtEntry; 256]>() - 1) as u16, base: core::ptr::addr_of!(IDT) as u64 };
        asm!("lidt [{}]", in(reg) &ptr, options(readonly, nostack));

        // PIC remap: IRQ0-7 -> 32-39, IRQ8-15 -> 40-47; unmask IRQ0 only
        outb(0x20, 0x11); io_wait();
        outb(0xA0, 0x11); io_wait();
        outb(0x21, 32); io_wait();
        outb(0xA1, 40); io_wait();
        outb(0x21, 4); io_wait();
        outb(0xA1, 2); io_wait();
        outb(0x21, 1); io_wait();
        outb(0xA1, 1); io_wait();
        outb(0x21, 0xFC); // unmask IRQ0 timer + IRQ1 keyboard
        outb(0xA1, 0xFF);

        // PIT channel 0, 100 Hz
        let divisor: u16 = 11932;
        outb(0x43, 0x36);
        outb(0x40, (divisor & 0xFF) as u8);
        outb(0x40, (divisor >> 8) as u8);

        asm!("sti");
    }
    kprintln!("  IDT + PIC + PIT 100Hz up, waiting for ticks (hlt)");
    desktop::init(boot_fb);
    usb::init();
    hda::init_and_test();
    pe::run_all();
    loop {
        unsafe { asm!("hlt") };
        usb::poll();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    kprintln!("panic: {}", info);
    loop {
        unsafe { asm!("hlt") };
    }
}
