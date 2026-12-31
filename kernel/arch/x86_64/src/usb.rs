//! xHCI USB controller driver + HID boot keyboard (x86_64).
//!
//! Finds the xHCI PCI function (class 0C:03:30) through PCI config
//! space, enables memory space + bus mastering, sizes/assigns BAR0
//! when booted without firmware, resets the controller, sets up the
//! DCBAA / command ring / event ring / ERST, resets a connected port,
//! enables a slot, addresses the device, reads the device and
//! configuration descriptors, selects the configuration, puts a HID
//! interface into boot protocol, configures the interrupt-IN endpoint
//! and keeps four report TRBs posted. Everything is polled: `poll()`
//! drains transfer events, decodes the 8-byte boot keyboard report and
//! feeds the key into the same desktop/shell input path as the PS/2
//! keyboard.
//!
//! All controller memory comes from a static page-aligned pool (the
//! x86_64 kernel has no allocator), and the kernel identity map makes
//! those addresses valid DMA addresses.

use core::fmt::Write;
use core::sync::atomic::Ordering;

use crate::{inl, outl, kprintln, TICKS};

const PCI_ADDR: u16 = 0xCF8;
const PCI_DATA: u16 = 0xCFC;

const POOL_PAGES: usize = 10;
#[repr(align(4096))]
struct Pool([u8; POOL_PAGES * 4096]);
static mut POOL: Pool = Pool([0; POOL_PAGES * 4096]);

fn r8(a: usize) -> u8 {
    unsafe { core::ptr::read_volatile(a as *const u8) }
}
fn r32(a: usize) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn w32(a: usize, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}
fn w64(a: usize, v: u64) {
    unsafe { core::ptr::write_volatile(a as *mut u64, v) }
}
fn fence() {
    unsafe { core::arch::asm!("mfence", options(nostack, preserves_flags)) };
}

fn now_ms() -> u64 {
    TICKS.load(Ordering::Relaxed) * 10
}

fn pci_read(dev: u32, func: u32, off: u32) -> u32 {
    let addr = 0x8000_0000 | (dev << 11) | (func << 8) | (off & 0xFC);
    unsafe {
        outl(PCI_ADDR, addr);
        inl(PCI_DATA)
    }
}

fn pci_write(dev: u32, func: u32, off: u32, val: u32) {
    let addr = 0x8000_0000 | (dev << 11) | (func << 8) | (off & 0xFC);
    unsafe {
        outl(PCI_ADDR, addr);
        outl(PCI_DATA, val);
    }
}

fn find_xhci() -> Option<usize> {
    for dev in 0..32u32 {
        for func in 0..8u32 {
            let id = pci_read(dev, func, 0x00);
            if id == 0xFFFF_FFFF {
                if func == 0 {
                    break;
                }
                continue;
            }
            let class = pci_read(dev, func, 0x08);
            if (class >> 24) & 0xFF != 0x0C || (class >> 16) & 0xFF != 0x03 || (class >> 8) & 0xFF != 0x30 {
                continue;
            }
            let cmd = pci_read(dev, func, 0x04);
            pci_write(dev, func, 0x04, cmd | 0x6);
            let bar0 = pci_read(dev, func, 0x10);
            let is64 = (bar0 & 0x6) == 0x4;
            let orig_hi = if is64 { pci_read(dev, func, 0x14) } else { 0 };
            pci_write(dev, func, 0x10, 0xFFFF_FFFF);
            if is64 {
                pci_write(dev, func, 0x14, 0xFFFF_FFFF);
            }
            let mask_lo = pci_read(dev, func, 0x10);
            let mask_hi = if is64 { pci_read(dev, func, 0x14) } else { 0 };
            pci_write(dev, func, 0x10, bar0);
            if is64 {
                pci_write(dev, func, 0x14, orig_hi);
            }
            let mask = ((mask_hi as u64) << 32) | ((mask_lo & !0xF) as u64);
            let mut size = (!mask).wrapping_add(1);
            if size == 0 || size > 0x1000_0000 {
                size = 0x10000;
            }
            let size = size as usize;
            let mut addr = ((orig_hi as u64) << 32) | (bar0 & !0xF) as u64;
            let fw_ok = addr >= 0x1000 && (addr & (size as u64 - 1)) == 0;
            let mut assigned = false;
            if fw_ok && crate::map_mmio_2m(addr, size as u64) {
                assigned = true;
            }
            if !assigned {
                let align = size.max(0x10000);
                addr = (0xFE80_0000u64 + align as u64 - 1) & !(align as u64 - 1);
                if addr + size as u64 > 0x1_0000_0000 {
                    kprintln!("[usb] cannot assign BAR0 below 4 GiB (size {:#x})", size);
                    return None;
                }
                pci_write(dev, func, 0x10, addr as u32);
                if is64 {
                    pci_write(dev, func, 0x14, (addr >> 32) as u32);
                }
                if !crate::map_mmio_2m(addr, size as u64) {
                    kprintln!("[usb] cannot map assigned BAR0 {:#x}", addr);
                    return None;
                }
            }
            kprintln!(
                "[usb] pci 00:{:02x}.{} id {:08x} class {:06x}: BAR0 {:#x} size {:#x} {} {:#x}",
                dev,
                func,
                id,
                class >> 8,
                bar0,
                size,
                if assigned { "using firmware BAR" } else { "assigned" },
                addr
            );
            return Some(addr as usize);
        }
    }
    None
}

/// xHCI extended capability USBLEGSUP (ID 2) handoff: if firmware
/// still owns the controller (BIOS semaphore bit 16 set), claim OS
/// ownership (bit 24) and wait for the BIOS bit to clear. Required on
/// real Intel/AMD boards where the BIOS sets up the ports via SMM.
fn bios_handoff(base: usize) {
    let hcc = r32(base + 0x10);
    let mut xecp = ((hcc >> 16) & 0xFFFF) as usize;
    let mut guard = 0;
    while xecp != 0 && guard < 32 {
        let cap = base + xecp * 4;
        let dword = r32(cap);
        let id = dword & 0xFF;
        let next = ((dword >> 8) & 0xFF) as usize;
        if id == 2 {
            let v = r32(cap);
            if v & (1 << 16) != 0 {
                kprintln!("[usb] BIOS owns xHCI (USBLEGSUP {:#x}), taking ownership", v);
                w32(cap, v | (1 << 24));
                fence();
                let deadline = now_ms() + 1000;
                while r32(cap) & (1 << 16) != 0 && now_ms() < deadline {
                    core::hint::spin_loop();
                }
                let v2 = r32(cap);
                if v2 & (1 << 16) != 0 {
                    kprintln!("[usb] BIOS handoff timed out, clearing BIOS semaphore");
                    w32(cap, v2 | (1 << 16));
                    let d2 = now_ms() + 200;
                    while r32(cap) & (1 << 16) != 0 && now_ms() < d2 {
                        core::hint::spin_loop();
                    }
                }
                kprintln!("[usb] USBLEGSUP now {:#x}", r32(cap));
            }
            return;
        }
        if next == 0 {
            break;
        }
        xecp += next;
        guard += 1;
    }
}

#[derive(Clone, Copy)]
enum KeyEv {
    Char(u8),
    Enter,
    Backspace,
    Escape,
}

fn usage_to_event(usage: u8, shift: bool, caps: bool) -> Option<KeyEv> {
    let upper = shift ^ caps;
    let ch = match usage {
        0x04..=0x1D => {
            let base = if upper { b'A' } else { b'a' };
            base + (usage - 0x04)
        }
        0x1E..=0x27 => {
            let digits = b"1234567890";
            let shifted = b"!@#$%^&*()";
            if shift {
                shifted[(usage - 0x1E) as usize]
            } else {
                digits[(usage - 0x1E) as usize]
            }
        }
        0x2C => b' ',
        0x2D => if shift { b'_' } else { b'-' },
        0x2E => if shift { b'+' } else { b'=' },
        0x2F => if shift { b'{' } else { b'[' },
        0x30 => if shift { b'}' } else { b']' },
        0x31 => if shift { b'|' } else { b'\\' },
        0x33 => if shift { b':' } else { b';' },
        0x34 => if shift { b'"' } else { b'\'' },
        0x35 => if shift { b'~' } else { b'`' },
        0x36 => if shift { b'<' } else { b',' },
        0x37 => if shift { b'>' } else { b'.' },
        0x38 => if shift { b'?' } else { b'/' },
        0x28 => return Some(KeyEv::Enter),
        0x2A => return Some(KeyEv::Backspace),
        0x29 => return Some(KeyEv::Escape),
        _ => return None,
    };
    Some(KeyEv::Char(ch))
}

struct Xhci {
    ready: bool,
    base: usize,
    op: usize,
    rt: usize,
    db: usize,
    ctx_size: usize,
    max_slots: u32,
    max_ports: u32,
    dcbaa: usize,
    dev_ctx: usize,
    cmd_ring: usize,
    cmd_enq: usize,
    cmd_cycle: u32,
    evt_ring: usize,
    evt_deq: usize,
    evt_cycle: u32,
    erst: usize,
    input_ctx: usize,
    ctrl_buf: usize,
    ep0_ring: usize,
    ep0_enq: usize,
    ep0_cycle: u32,
    ep1_ring: usize,
    ep1_enq: usize,
    ep1_cycle: u32,
    report_buf: usize,
    slot: u32,
    port: u32,
    speed: u32,
    ep1_dci: u32,
    ep_addr: u8,
    ep_mps: u16,
    ep_interval: u8,
    prev_keys: [u8; 6],
    shift: bool,
    caps: bool,
    keys_pressed: u32,
    reports: u32,
    controller_ok: bool,
    last_scan: u64,
}

impl Xhci {
    const fn empty() -> Self {
        Xhci {
            ready: false,
            base: 0,
            op: 0,
            rt: 0,
            db: 0,
            ctx_size: 32,
            max_slots: 0,
            max_ports: 0,
            dcbaa: 0,
            dev_ctx: 0,
            cmd_ring: 0,
            cmd_enq: 0,
            cmd_cycle: 1,
            evt_ring: 0,
            evt_deq: 0,
            evt_cycle: 1,
            erst: 0,
            input_ctx: 0,
            ctrl_buf: 0,
            ep0_ring: 0,
            ep0_enq: 0,
            ep0_cycle: 1,
            ep1_ring: 0,
            ep1_enq: 0,
            ep1_cycle: 1,
            report_buf: 0,
            slot: 0,
            port: 0,
            speed: 0,
            ep1_dci: 0,
            ep_addr: 0,
            ep_mps: 0,
            ep_interval: 0,
            prev_keys: [0; 6],
            shift: false,
            caps: false,
            keys_pressed: 0,
            reports: 0,
            controller_ok: false,
            last_scan: 0,
        }
    }

    fn page(&mut self, index: usize) -> usize {
        let p = unsafe { core::ptr::addr_of_mut!(POOL) as usize + index * 4096 };
        unsafe { core::ptr::write_bytes(p as *mut u8, 0, 4096) };
        p
    }

    fn wait_bits(&self, reg: usize, mask: u32, set: bool, timeout_ms: u64) -> bool {
        let deadline = now_ms() + timeout_ms;
        loop {
            let v = r32(reg);
            if (v & mask != 0) == set {
                return true;
            }
            if now_ms() >= deadline {
                return false;
            }
            core::hint::spin_loop();
        }
    }

    fn ring_cmd(&mut self, trb_type: u32, d0: u32, d1: u32, d2: u32, slot: u32) {
        let addr = self.cmd_ring + self.cmd_enq * 16;
        let d3 = self.cmd_cycle | (trb_type << 10) | (slot << 24);
        w32(addr, d0);
        w32(addr + 4, d1);
        w32(addr + 8, d2);
        w32(addr + 12, d3);
        self.cmd_enq += 1;
        if self.cmd_enq >= 256 {
            self.cmd_enq = 0;
            self.cmd_cycle ^= 1;
        }
        fence();
        w32(self.db, 0);
    }

    fn poll_event(&mut self) -> Option<[u32; 4]> {
        let addr = self.evt_ring + self.evt_deq * 16;
        let d3 = r32(addr + 12);
        if (d3 & 1) != self.evt_cycle {
            return None;
        }
        let ev = [r32(addr), r32(addr + 4), r32(addr + 8), d3];
        self.evt_deq += 1;
        if self.evt_deq >= 256 {
            self.evt_deq = 0;
            self.evt_cycle ^= 1;
        }
        fence();
        w64(self.rt + 0x38, ((self.evt_ring + self.evt_deq * 16) as u64) | 0x8);
        Some(ev)
    }

    fn wait_event(&mut self, trb_type: u32, timeout_ms: u64) -> Result<[u32; 4], &'static str> {
        let deadline = now_ms() + timeout_ms;
        loop {
            while let Some(ev) = self.poll_event() {
                let dtype = (ev[3] >> 10) & 0x3F;
                if dtype == trb_type {
                    return Ok(ev);
                }
            }
            if now_ms() >= deadline {
                return Err("xHCI event timeout");
            }
            core::hint::spin_loop();
        }
    }

    fn enable_slot(&mut self) -> Result<u32, &'static str> {
        self.ring_cmd(9, 0, 0, 0, 0);
        let ev = self.wait_event(33, 1000)?;
        if (ev[2] >> 24) != 1 {
            return Err("Enable Slot failed");
        }
        Ok(ev[3] >> 24)
    }

    fn address_device(&mut self) -> Result<(), &'static str> {
        w64(self.dcbaa + self.slot as usize * 8, self.dev_ctx as u64);
        fence();
        unsafe { core::ptr::write_bytes(self.input_ctx as *mut u8, 0, 4096) };
        w32(self.input_ctx, 0);
        w32(self.input_ctx + 4, 0x3);
        let slot_ctx = self.input_ctx + self.ctx_size;
        let ep0_ctx = self.input_ctx + 2 * self.ctx_size;
        let mps: u32 = if self.speed >= 3 { 64 } else { 8 };
        w32(slot_ctx, (self.speed << 20) | (1 << 27));
        w32(slot_ctx + 4, self.port << 16);
        w32(ep0_ctx, 1);
        w32(ep0_ctx + 4, (3 << 1) | (4 << 3) | (mps << 16));
        w64(ep0_ctx + 8, (self.ep0_ring as u64) | 1);
        w32(ep0_ctx + 16, 8);
        fence();
        let ctx = self.input_ctx;
        self.ring_cmd(11, ctx as u32, (ctx >> 32) as u32, 0, self.slot);
        let ev = self.wait_event(33, 1000)?;
        if (ev[2] >> 24) != 1 {
            return Err("Address Device failed");
        }
        Ok(())
    }

    fn ep0_push(&mut self, d0: u32, d1: u32, d2: u32, d3_flags: u32) {
        let addr = self.ep0_ring + self.ep0_enq * 16;
        let d3 = self.ep0_cycle | d3_flags;
        w32(addr, d0);
        w32(addr + 4, d1);
        w32(addr + 8, d2);
        w32(addr + 12, d3);
        self.ep0_enq += 1;
        if self.ep0_enq >= 256 {
            self.ep0_enq = 0;
            self.ep0_cycle ^= 1;
        }
    }

    fn ep0_transfer(&mut self, setup: [u8; 8], w_length: u16, data_in: bool) -> Result<usize, &'static str> {
        let trt: u32 = if w_length == 0 {
            0
        } else if data_in {
            3
        } else {
            2
        };
        let s0 = u32::from_le_bytes([setup[0], setup[1], setup[2], setup[3]]);
        let s1 = u32::from_le_bytes([setup[4], setup[5], setup[6], setup[7]]);
        self.ep0_push(s0, s1, 8, (2 << 10) | (1 << 6) | (trt << 16));
        if w_length > 0 {
            let d3 = (3 << 10) | if data_in { 1 << 16 } else { 0 };
            let buf = self.ctrl_buf;
            self.ep0_push(buf as u32, (buf >> 32) as u32, w_length as u32, d3);
        }
        let st_d3 = (4 << 10) | (1 << 5) | if data_in { 0 } else { 1 << 16 };
        self.ep0_push(0, 0, 0, st_d3);
        fence();
        w32(self.db + (self.slot as usize) * 4, 1);
        let deadline = now_ms() + 1500;
        loop {
            while let Some(ev) = self.poll_event() {
                let dtype = (ev[3] >> 10) & 0x3F;
                if dtype != 32 {
                    continue;
                }
                let slot = ev[3] >> 24;
                let ep = (ev[3] >> 16) & 0x1F;
                if slot != self.slot || ep != 1 {
                    continue;
                }
                let code = ev[2] >> 24;
                if code != 1 && code != 13 {
                    return Err("control transfer failed");
                }
                let residual = (ev[2] & 0xFFFFFF) as usize;
                return Ok((w_length as usize).saturating_sub(residual));
            }
            if now_ms() >= deadline {
                return Err("control transfer timeout");
            }
            core::hint::spin_loop();
        }
    }

    fn get_descriptor(&mut self, dtype: u8, index: u8, len: u16) -> Result<usize, &'static str> {
        let w_value = ((dtype as u16) << 8) | index as u16;
        let setup = [
            0x80,
            6,
            (w_value & 0xFF) as u8,
            (w_value >> 8) as u8,
            0,
            0,
            (len & 0xFF) as u8,
            (len >> 8) as u8,
        ];
        self.ep0_transfer(setup, len, true)
    }

    fn set_configuration(&mut self, value: u8) -> Result<(), &'static str> {
        self.ep0_transfer([0x00, 9, value, 0, 0, 0, 0, 0], 0, false)?;
        Ok(())
    }

    fn set_boot_protocol(&mut self) -> Result<(), &'static str> {
        self.ep0_transfer([0x21, 0x0B, 0, 0, 0, 0, 0, 0], 0, false)?;
        Ok(())
    }

    fn configure_endpoint(&mut self) -> Result<(), &'static str> {
        let ep_num = (self.ep_addr & 0x0F) as u32;
        let dci = ep_num * 2 + 1;
        self.ep1_dci = dci;
        unsafe { core::ptr::write_bytes(self.input_ctx as *mut u8, 0, 4096) };
        w32(self.input_ctx, 0);
        w32(self.input_ctx + 4, (1 << 0) | (1 << dci));
        let slot_ctx = self.input_ctx + self.ctx_size;
        w32(slot_ctx, (self.speed << 20) | (dci << 27));
        w32(slot_ctx + 4, self.port << 16);
        let ep_ctx = self.input_ctx + self.ctx_size * (1 + dci as usize);
        let interval = if self.speed >= 3 {
            (self.ep_interval.saturating_sub(1)).min(15) as u32
        } else {
            (self.ep_interval as u32).clamp(1, 16)
        };
        w32(ep_ctx, 1 | (interval << 16));
        w32(ep_ctx + 4, (3 << 1) | (7 << 3) | ((self.ep_mps as u32) << 16));
        w64(ep_ctx + 8, (self.ep1_ring as u64) | 1);
        w32(ep_ctx + 16, self.ep_mps as u32);
        fence();
        let ctx = self.input_ctx;
        self.ring_cmd(12, ctx as u32, (ctx >> 32) as u32, 0, self.slot);
        let ev = self.wait_event(33, 1000)?;
        if (ev[2] >> 24) != 1 {
            return Err("Configure Endpoint failed");
        }
        Ok(())
    }

    fn post_report_trb(&mut self) {
        let idx = self.ep1_enq;
        let addr = self.ep1_ring + idx * 16;
        let buf = self.report_buf + (idx & 3) * 8;
        w32(addr, buf as u32);
        w32(addr + 4, (buf >> 32) as u32);
        w32(addr + 8, 8);
        w32(addr + 12, self.ep1_cycle | (1 << 10) | (1 << 5));
        self.ep1_enq += 1;
        if self.ep1_enq >= 256 {
            self.ep1_enq = 0;
            self.ep1_cycle ^= 1;
        }
        fence();
        w32(self.db + (self.slot as usize) * 4, self.ep1_dci);
    }

    fn reset_port(&mut self, port: u32) -> bool {
        let reg = self.op + 0x400 + ((port - 1) as usize) * 0x10;
        let portsc = r32(reg);
        if portsc & 1 == 0 {
            return false;
        }
        let neutral = portsc & !0xFE_0000;
        w32(reg, neutral | (1 << 9) | (1 << 4) | 0xFE_0000);
        let deadline = now_ms() + 600;
        loop {
            let v = r32(reg);
            if (v & (1 << 4)) == 0 && (v & (1 << 21)) != 0 {
                break;
            }
            if now_ms() >= deadline {
                return false;
            }
            core::hint::spin_loop();
        }
        let v = r32(reg);
        w32(reg, (v & !0xFE_0000) | 0xFE_0000);
        let v2 = r32(reg);
        let enabled = v2 & (1 << 1) != 0;
        self.speed = (v2 >> 10) & 0xF;
        enabled
    }

    fn controller_setup(&mut self, base: usize) -> bool {
        self.ready = false;
        self.controller_ok = false;
        self.cmd_enq = 0;
        self.cmd_cycle = 1;
        self.evt_deq = 0;
        self.evt_cycle = 1;
        self.ep0_enq = 0;
        self.ep0_cycle = 1;
        self.ep1_enq = 0;
        self.ep1_cycle = 1;
        self.slot = 0;
        self.port = 0;
        self.speed = 0;
        self.ep1_dci = 0;
        self.ep_addr = 0;
        self.ep_mps = 0;
        self.ep_interval = 0;
        self.prev_keys = [0; 6];
        self.shift = false;
        self.caps = false;
        bios_handoff(base);
        let caplen = (r32(base) & 0xFF) as usize;
        let version = ((r32(base) >> 16) & 0xFFFF) as u16;
        let hcsparams1 = r32(base + 0x04);
        let max_slots = hcsparams1 & 0xFF;
        let max_ports = (hcsparams1 >> 24) & 0xFF;
        let hccparams1 = r32(base + 0x10);
        let ctx_size = if (hccparams1 >> 2) & 1 != 0 { 64 } else { 32 };
        let dboff = r32(base + 0x14) as usize;
        let rtsoff = r32(base + 0x18) as usize;
        let op = base + caplen;
        let rt = base + rtsoff;
        let db = base + dboff;
        kprintln!(
            "[usb] xHCI at {:#x} (version {:#x}, {} slots, {} ports, context {} bytes)",
            base,
            version,
            max_slots,
            max_ports,
            ctx_size
        );
        if !self.wait_bits(op + 0x04, 1 << 11, false, 500) {
            kprintln!("[usb] controller not ready (CNR stuck)");
            return false;
        }
        w32(op + 0x00, 0);
        let _ = self.wait_bits(op + 0x04, 1, true, 200);
        w32(op + 0x00, 2);
        if !self.wait_bits(op + 0x00, 2, false, 500) || !self.wait_bits(op + 0x04, 1 << 11, false, 500) {
            kprintln!("[usb] controller reset failed");
            return false;
        }
        self.base = base;
        self.op = op;
        self.rt = rt;
        self.db = db;
        self.ctx_size = ctx_size;
        self.max_slots = max_slots;
        self.max_ports = max_ports;
        self.dcbaa = self.page(0);
        self.cmd_ring = self.page(1);
        self.evt_ring = self.page(2);
        self.erst = self.page(3);
        self.input_ctx = self.page(4);
        self.ctrl_buf = self.page(5);
        self.ep0_ring = self.page(6);
        self.ep1_ring = self.page(7);
        self.report_buf = self.page(8);
        self.dev_ctx = self.page(9);
        w32(op + 0x08, 1);
        w64(op + 0x30, self.dcbaa as u64);
        w32(op + 0x38, max_slots.min(32));
        w64(op + 0x18, (self.cmd_ring as u64) | 1);
        w64(self.erst, self.evt_ring as u64);
        w32(self.erst + 8, 256);
        w32(self.erst + 12, 0);
        w32(rt + 0x28, 1);
        w64(rt + 0x30, self.erst as u64);
        w64(rt + 0x38, self.evt_ring as u64);
        w32(rt + 0x20, 0);
        fence();
        w32(op + 0x00, 1);
        if !self.wait_bits(op + 0x04, 1 << 11, false, 500) {
            kprintln!("[usb] controller did not start");
            return false;
        }
        self.controller_ok = true;
        kprintln!("[usb] xHCI running (polled, interrupts off)");
        true
    }

    fn enumerate_port(&mut self, port: u32) -> Result<(), &'static str> {
        self.port = port;
        while self.poll_event().is_some() {}
        let slot = self.enable_slot()?;
        self.slot = slot;
        self.address_device()?;
        kprintln!("[usb] slot {} addressed (EP0 ready)", slot);
        let n = self.get_descriptor(1, 0, 18)?;
        if n < 18 {
            return Err("short device descriptor");
        }
        let (vid, pid, mps0) = (
            u16::from_le_bytes([r8(self.ctrl_buf + 8), r8(self.ctrl_buf + 9)]),
            u16::from_le_bytes([r8(self.ctrl_buf + 10), r8(self.ctrl_buf + 11)]),
            r8(self.ctrl_buf + 7),
        );
        kprintln!("[usb] device {:04x}:{:04x} (bMaxPacketSize0 {})", vid, pid, mps0);
        self.get_descriptor(2, 0, 9)?;
        let total_len = (r8(self.ctrl_buf + 2) as usize) | ((r8(self.ctrl_buf + 3) as usize) << 8);
        if total_len < 9 || total_len > 512 {
            return Err("bad config descriptor length");
        }
        self.get_descriptor(2, 0, total_len as u16)?;
        let cfg = unsafe { core::slice::from_raw_parts(self.ctrl_buf as *const u8, total_len) };
        let cfg_value = cfg[5];
        let mut iface_class = 0u8;
        let mut iface_sub = 0u8;
        let mut iface_proto = 0u8;
        let mut ep_in: Option<(u8, u16, u8)> = None;
        let mut i = 0usize;
        while i + 2 <= total_len {
            let blen = cfg[i] as usize;
            let dtype = cfg[i + 1];
            if blen < 2 || i + blen > total_len {
                break;
            }
            match dtype {
                4 if blen >= 9 => {
                    iface_class = cfg[i + 5];
                    iface_sub = cfg[i + 6];
                    iface_proto = cfg[i + 7];
                }
                5 if blen >= 7 => {
                    let addr = cfg[i + 2];
                    let attr = cfg[i + 3];
                    let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]);
                    let interval = cfg[i + 6];
                    if addr & 0x80 != 0 && attr & 0x03 == 3 && ep_in.is_none() {
                        ep_in = Some((addr, mps, interval));
                    }
                }
                _ => {}
            }
            i += blen;
        }
        kprintln!(
            "[usb] interface class {} subclass {} protocol {} (HID boot keyboard = 3/1/1)",
            iface_class,
            iface_sub,
            iface_proto
        );
        if iface_class != 3 || iface_sub != 1 || iface_proto != 1 {
            return Err("not a HID boot keyboard (class/sub/proto != 3/1/1)");
        }
        let Some((ep_addr, ep_mps, ep_interval)) = ep_in else {
            return Err("no interrupt-IN endpoint in configuration");
        };
        self.ep_addr = ep_addr;
        self.ep_mps = ep_mps;
        self.ep_interval = ep_interval;
        self.set_configuration(cfg_value)?;
        if let Err(e) = self.set_boot_protocol() {
            kprintln!("[usb] HID SET_PROTOCOL(boot) failed: {}", e);
        }
        self.configure_endpoint()?;
        for _ in 0..4 {
            self.post_report_trb();
        }
        self.ready = true;
        kprintln!(
            "[usb] HID keyboard ready: EP{:#04x} IN, mps {}, interval {} ms (boot protocol)",
            ep_addr,
            ep_mps,
            ep_interval
        );
        Ok(())
    }

    fn scan_ports(&mut self) -> bool {
        let base = self.base;
        if base == 0 || !self.controller_setup(base) {
            return false;
        }
        let max_ports = self.max_ports;
        for port in 1..=max_ports {
            let reg = self.op + 0x400 + ((port - 1) as usize) * 0x10;
            if r32(reg) & 1 == 0 {
                continue;
            }
            kprintln!("[usb] port {}: device connected, resetting...", port);
            if !self.reset_port(port) {
                kprintln!("[usb] port {}: reset failed", port);
                continue;
            }
            kprintln!("[usb] port {}: reset ok, enabled, speed {}", port, self.speed);
            match self.enumerate_port(port) {
                Ok(()) => {
                    self.port = port;
                    return true;
                }
                Err(e) => {
                    kprintln!("[usb] port {}: skipped ({})", port, e);
                    if !self.controller_setup(base) {
                        return false;
                    }
                }
            }
        }
        let _ = self.controller_setup(base);
        false
    }

    fn init(&mut self) -> bool {
        let Some(base) = find_xhci() else {
            kprintln!("[usb] no xHCI controller on PCI bus (run QEMU with -device qemu-xhci -device usb-kbd)");
            return false;
        };
        self.base = base;
        if !self.controller_setup(base) {
            return false;
        }
        if self.scan_ports() {
            return true;
        }
        kprintln!("[usb] no HID boot keyboard found on any port (hotplug polling enabled)");
        false
    }

    fn handle_report(&mut self, report: &[u8]) {
        if report.len() < 8 {
            return;
        }
        let shift = report[0] & 0x22 != 0;
        let mut keys = [0u8; 6];
        keys.copy_from_slice(&report[2..8]);
        let prev = self.prev_keys;
        let mut seen = [0u8; 6];
        let mut seen_n = 0usize;
        self.shift = shift;
        for &k in keys.iter() {
            if k < 0x04 || k > 0xE7 || prev.contains(&k) || seen[..seen_n].contains(&k) {
                continue;
            }
            seen[seen_n] = k;
            seen_n += 1;
            if k == 0x39 {
                self.caps = !self.caps;
                kprintln!("[usb] caps lock -> {}", self.caps);
                continue;
            }
            if let Some(ev) = usage_to_event(k, shift, self.caps) {
                let code = match ev {
                    KeyEv::Char(c) => {
                        crate::desktop::type_char(c);
                        c as u32
                    }
                    KeyEv::Enter => {
                        crate::desktop::press_enter();
                        0x0d
                    }
                    KeyEv::Backspace => {
                        crate::desktop::press_backspace();
                        0x08
                    }
                    KeyEv::Escape => {
                        crate::desktop::press_escape();
                        0x1b
                    }
                };
                self.keys_pressed += 1;
                kprintln!("[usb] key usage {:#04x} -> {:#x}", k, code);
            }
        }
        self.prev_keys = keys;
    }

    fn poll(&mut self) {
        if !self.controller_ok {
            return;
        }
        if !self.ready {
            let now = now_ms();
            if now.saturating_sub(self.last_scan) >= 500 {
                self.last_scan = now;
                if self.scan_ports() {
                    kprintln!("[usb] hotplug: keyboard attached and ready");
                }
            }
            return;
        }
        let port_reg = self.op + 0x400 + ((self.port.saturating_sub(1)) as usize) * 0x10;
        if r32(port_reg) & 1 == 0 {
            self.ready = false;
            self.last_scan = now_ms();
            kprintln!("[usb] keyboard disconnected (hotplug polling enabled)");
            return;
        }
        for _ in 0..8 {
            let Some(ev) = self.poll_event() else {
                break;
            };
            let dtype = (ev[3] >> 10) & 0x3F;
            if dtype != 32 {
                continue;
            }
            let slot = ev[3] >> 24;
            let ep = (ev[3] >> 16) & 0x1F;
            if slot != self.slot || ep != self.ep1_dci {
                continue;
            }
            let code = ev[2] >> 24;
            let ptr = ((ev[0] as u64) | ((ev[1] as u64) << 32)) as usize;
            let idx = ptr.saturating_sub(self.ep1_ring) / 16;
            let buf = self.report_buf + (idx & 3) * 8;
            let actual = 8usize.saturating_sub((ev[2] & 0xFFFFFF) as usize);
            self.reports += 1;
            if (code == 1 || code == 13) && actual >= 8 {
                let report = unsafe { core::slice::from_raw_parts(buf as *const u8, 8) };
                self.handle_report(report);
            }
            self.post_report_trb();
        }
    }
}

static mut XHCI: Xhci = Xhci::empty();

fn dev() -> &'static mut Xhci {
    unsafe { &mut *(&raw mut XHCI) }
}

pub(crate) fn init() -> bool {
    let x = dev();
    x.init()
}

pub(crate) fn poll() {
    let x = dev();
    x.poll();
}

pub(crate) fn ready() -> bool {
    dev().ready
}

pub(crate) fn summary() {
    let x = dev();
    if !x.ready {
        kprintln!("[usb] no USB keyboard (xHCI not ready)");
        return;
    }
    kprintln!(
        "[usb] xHCI at {:#x}: slot {}, port {}, speed {}, HID keyboard EP{:#04x} IN mps {}, {} reports, {} keys",
        x.base,
        x.slot,
        x.port,
        x.speed,
        x.ep_addr,
        x.ep_mps,
        x.reports,
        x.keys_pressed
    );
}
