//! ParsaOS kernel module: uart (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// PL011 UART on QEMU virt.
pub(crate) const UART0: usize = 0x0900_0000;
pub(crate) const UART_DR: usize = UART0;
pub(crate) const UART_FR: usize = UART0 + 0x18;
pub(crate) const UART_FR_TXFF: u32 = 1 << 5;

pub(crate) struct Uart;

impl Uart {
    pub(crate) fn putc(&self, c: u8) {
        unsafe {
            while read_volatile(UART_FR as *const u32) & UART_FR_TXFF != 0 {}
            write_volatile(UART_DR as *mut u32, c as u32);
        }
    }
}

impl Write for Uart {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                self.putc(b'\r');
            }
            self.putc(b);
        }
        Ok(())
    }
}

/// Print one line atomically w.r.t. preemption and IRQ handlers
/// (milestone 9). Tasks run with IRQs unmasked and can be preempted
/// mid-`writeln!`; an input/timer IRQ handler printing at the same
/// moment would interleave characters. So task-context printing masks
/// IRQs for the (short) duration of the line: the timer cannot switch
/// away and no IRQ handler can print inside the line. IRQ handlers
/// themselves already run with IRQs masked by exception entry and
/// print directly — they can never interrupt a holder of this section
/// because the holder masked IRQs first, so there is no lock to
/// deadlock on (single core; an SMP port needs a real spinlock here,
/// taken with IRQs masked, exactly like the heap lock below).
pub(crate) fn uart_print_line(args: core::fmt::Arguments) {
    let daif: u64;
    unsafe {
        asm!("mrs {}, DAIF", out(reg) daif);
        asm!("msr DAIFSet, #2");
    }
    let mut uart = Uart;
    let _ = uart.write_fmt(args);
    let _ = uart.write_str("\n");
    unsafe { asm!("msr DAIF, {}", in(reg) daif) };
}

#[macro_export]
macro_rules! kprintln {
    ($($arg:tt)*) => { uart_print_line(format_args!($($arg)*)) };
}

pub(crate) fn current_el() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, CurrentEL", out(reg) v) };
    (v >> 2) & 0b11
}

pub(crate) fn mpidr() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, MPIDR_EL1", out(reg) v) };
    v
}

pub(crate) fn midr() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, MIDR_EL1", out(reg) v) };
    v
}

