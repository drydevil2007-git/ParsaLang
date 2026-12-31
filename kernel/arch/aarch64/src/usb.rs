//! Milestone 29: PCIe ECAM enumeration + xHCI controller + USB HID
//! keyboard on the aarch64 virt machine (QEMU `-device qemu-xhci
//! -device usb-kbd`).
//!
//! Everything is polled (no PCIe/xHCI interrupts): the kernel's idle
//! loop calls `usb::poll()` on every wakeup, which drains the xHCI
//! event ring, decodes boot-protocol keyboard reports (via `usbhid.rs`)
//! and pushes decoded keys into the shared key ring — so a USB
//! keyboard drives the same shell/GUI path as the virtio keyboard.
//!
//! Bring-up: scan PCIe ECAM (0x3f000000) for class 0C:03:30, enable
//! memory space + bus mastering, map BAR0, reset the controller,
//! allocate DCBAA / command ring / event ring / ERST, reset the port
//! with a connected device, Enable Slot, Address Device (EP0 context),
//! GET_DESCRIPTOR (device + configuration), SET_CONFIGURATION,
//! HID SET_PROTOCOL(boot), Configure Endpoint for the interrupt-IN
//! endpoint and then keep interrupt-IN TRBs posted while polling
//! transfer events.

use crate::usbhid::{KeyEvent, parse_report, newly_pressed, usage_to_event};
use crate::{cache_clean, cache_clean_invalidate, frame_alloc, kprintln, uart_print_line, PAGE_SIZE, Uart};

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

const ECAM_BASE: usize = 0x40_1000_0000;

fn r8(a: usize) -> u8 {
    unsafe { read_volatile(a as *const u8) }
}
fn r32(a: usize) -> u32 {
    unsafe { read_volatile(a as *const u32) }
}
fn w8(a: usize, v: u8) {
    unsafe { write_volatile(a as *mut u8, v) }
}
fn w32(a: usize, v: u32) {
    unsafe { write_volatile(a as *mut u32, v) }
}
fn w64(a: usize, v: u64) {
    unsafe { write_volatile(a as *mut u64, v) }
}
fn barrier() {
    unsafe { core::arch::asm!("dsb sy") };
}

fn now_ms() -> u64 {
    let cnt: u64;
    let frq: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) cnt);
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) frq);
    }
    cnt / (frq / 1000).max(1)
}

fn pci_addr(dev: usize, func: usize, off: usize) -> usize {
    ECAM_BASE + (dev << 15) + (func << 12) + (off & 0xFFC)
}

/// Scan PCIe bus 0 for the xHCI controller (class 0C:03:30), enable
/// memory space + bus mastering and return its MMIO base address.
fn find_xhci() -> Option<usize> {
    for dev in 0..32 {
        let id = r32(pci_addr(dev, 0, 0x00));
        if id == 0xFFFF_FFFF {
            continue;
        }
        let class = r32(pci_addr(dev, 0, 0x08));
        let base_class = (class >> 24) & 0xFF;
        let sub_class = (class >> 16) & 0xFF;
        let prog_if = (class >> 8) & 0xFF;
        if base_class == 0x0C && sub_class == 0x03 && prog_if == 0x30 {
            let cmd = r32(pci_addr(dev, 0, 0x04));
            w32(pci_addr(dev, 0, 0x04), cmd | 0x6); // memory space + bus master
            let bar0 = r32(pci_addr(dev, 0, 0x10));
            let is64 = (bar0 & 0x6) == 0x4;
            let orig1 = if is64 { r32(pci_addr(dev, 0, 0x14)) } else { 0 };
            // Size the BAR by writing all ones, then assign it inside
            // QEMU virt's PCIe MMIO window (0x10000000..) — no firmware
            // has programmed it on a direct-kernel boot.
            w32(pci_addr(dev, 0, 0x10), 0xFFFF_FFFF);
            let mask_lo = r32(pci_addr(dev, 0, 0x10));
            let mask_hi = if is64 {
                w32(pci_addr(dev, 0, 0x14), 0xFFFF_FFFF);
                r32(pci_addr(dev, 0, 0x14))
            } else {
                0
            };
            w32(pci_addr(dev, 0, 0x10), bar0);
            if is64 {
                w32(pci_addr(dev, 0, 0x14), orig1);
            }
            let mask = ((mask_hi as u64) << 32) | ((mask_lo & !0xF) as u64);
            let size = (!mask).wrapping_add(1);
            let size = if size == 0 || size > 0x1000_0000 { 0x1_0000 } else { size } as usize;
            let align = size.max(0x1000);
            let addr = (0x1000_0000usize + align - 1) & !(align - 1);
            w32(pci_addr(dev, 0, 0x10), addr as u32);
            if is64 {
                w32(pci_addr(dev, 0, 0x14), (addr >> 32) as u32);
            }
            let readback = r32(pci_addr(dev, 0, 0x10));
            kprintln!(
                "[usb] pci 00:{:02x}.0 id {:08x} class {:06x}: BAR0 {:#x} size {:#x} -> assigned {:#x} (readback {:#x})",
                dev, id, class >> 8, bar0, size, addr, readback
            );
            return Some(addr);
        }
    }
    None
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
    ep2_ring: usize,
    ep2_enq: usize,
    ep2_cycle: u32,
    report_buf: usize,
    slot: u32,
    port: u32,
    speed: u32,
    ep1_dci: u32,
    ep_out_dci: u32,
    ep_addr: u8,
    ep_mps: u16,
    ep_interval: u8,
    mode: u8,
    dongle: Vec<u8>,
    prev_keys: [u8; 6],
    shift: bool,
    caps: bool,
    keys_pressed: u32,
    reports: u32,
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
            ep2_ring: 0,
            ep2_enq: 0,
            ep2_cycle: 1,
            report_buf: 0,
            slot: 0,
            port: 0,
            speed: 0,
            ep1_dci: 0,
            ep_out_dci: 0,
            ep_addr: 0,
            ep_mps: 0,
            ep_interval: 0,
            mode: 0,
            dongle: Vec::new(),
            prev_keys: [0; 6],
            shift: false,
            caps: false,
            keys_pressed: 0,
            reports: 0,
        }
    }

    fn alloc_page(&self) -> Option<usize> {
        let p = frame_alloc()?;
        unsafe { core::ptr::write_bytes(p as *mut u8, 0, PAGE_SIZE) };
        Some(p)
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
        cache_clean(self.cmd_ring, PAGE_SIZE);
        barrier();
        w32(self.db, 0);
    }

    /// Pop one event TRB if the event ring has a new entry.
    fn poll_event(&mut self) -> Option<[u32; 4]> {
        cache_clean_invalidate(self.evt_ring, PAGE_SIZE);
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
        barrier();
        w64(self.rt + 0x38, ((self.evt_ring + self.evt_deq * 16) as u64) | 0x8);
        Some(ev)
    }

    /// Wait for an event of `trb_type`, discarding unrelated events.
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
        cache_clean(self.dcbaa, PAGE_SIZE);
        unsafe { core::ptr::write_bytes(self.input_ctx as *mut u8, 0, PAGE_SIZE) };
        w32(self.input_ctx, 0); // drop flags
        w32(self.input_ctx + 4, 0x3); // add: slot + EP0
        let slot_ctx = self.input_ctx + self.ctx_size;
        let ep0_ctx = self.input_ctx + 2 * self.ctx_size;
        let mps: u32 = if self.speed >= 3 { 64 } else { 8 };
        w32(slot_ctx, (self.speed << 20) | (1 << 27));
        w32(slot_ctx + 4, self.port << 16);
        w32(ep0_ctx, 1); // EP0 running
        w32(ep0_ctx + 4, (3 << 1) | (4 << 3) | (mps << 16)); // CErr=3, Control, MPS
        w64(ep0_ctx + 8, (self.ep0_ring as u64) | 1); // DCS=1
        w32(ep0_ctx + 16, 8); // average TRB length
        cache_clean(self.input_ctx, PAGE_SIZE);
        barrier();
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

    /// Control transfer on EP0. Returns the number of data-stage bytes.
    fn ep0_transfer(
        &mut self,
        setup: [u8; 8],
        w_length: u16,
        data_in: bool,
    ) -> Result<usize, &'static str> {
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
        cache_clean(self.ep0_ring, PAGE_SIZE);
        barrier();
        w32(self.db + (self.slot as usize) * 4, 1); // DCI 1 = EP0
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
        let dci = ep_num * 2 + 1; // IN endpoints are odd DCIs
        self.ep1_dci = dci;
        unsafe { core::ptr::write_bytes(self.input_ctx as *mut u8, 0, PAGE_SIZE) };
        w32(self.input_ctx, 0);
        w32(self.input_ctx + 4, (1 << 0) | (1 << dci));
        let slot_ctx = self.input_ctx + self.ctx_size;
        w32(slot_ctx, (self.speed << 20) | (dci << 27)); // Context Entries = last DCI
        w32(slot_ctx + 4, self.port << 16);
        let ep_ctx = self.input_ctx + self.ctx_size * (1 + dci as usize);
        let interval = if self.speed >= 3 {
            (self.ep_interval.saturating_sub(1)).min(15) as u32
        } else {
            (self.ep_interval as u32).clamp(1, 16)
        };
        w32(ep_ctx, 1 | (interval << 16));
        w32(
            ep_ctx + 4,
            (3 << 1) | (7 << 3) | ((self.ep_mps as u32) << 16), // CErr=3, Interrupt IN, MPS
        );
        w64(ep_ctx + 8, (self.ep1_ring as u64) | 1);
        w32(ep_ctx + 16, self.ep_mps as u32);
        cache_clean(self.input_ctx, PAGE_SIZE);
        barrier();
        let ctx = self.input_ctx;
        self.ring_cmd(12, ctx as u32, (ctx >> 32) as u32, 0, self.slot);
        let ev = self.wait_event(33, 1000)?;
        if (ev[2] >> 24) != 1 {
            return Err("Configure Endpoint failed");
        }
        Ok(())
    }

    fn configure_bulk_endpoints(
        &mut self,
        ep_in: (u8, u16),
        ep_out: (u8, u16),
    ) -> Result<(), &'static str> {
        let dci_in = ((ep_in.0 & 0x0F) as u32) * 2 + 1;
        let dci_out = ((ep_out.0 & 0x0F) as u32) * 2;
        self.ep1_dci = dci_in;
        self.ep_out_dci = dci_out;
        let max_dci = dci_in.max(dci_out);
        unsafe { core::ptr::write_bytes(self.input_ctx as *mut u8, 0, PAGE_SIZE) };
        w32(self.input_ctx, 0);
        w32(
            self.input_ctx + 4,
            (1 << 0) | (1 << dci_in) | (1 << dci_out),
        );
        let slot_ctx = self.input_ctx + self.ctx_size;
        w32(slot_ctx, (self.speed << 20) | (max_dci << 27));
        w32(slot_ctx + 4, self.port << 16);
        let in_ctx = self.input_ctx + self.ctx_size * (1 + dci_in as usize);
        w32(in_ctx, 1);
        w32(
            in_ctx + 4,
            (3 << 1) | (6 << 3) | ((ep_in.1 as u32) << 16),
        );
        w64(in_ctx + 8, (self.ep1_ring as u64) | 1);
        w32(in_ctx + 16, ep_in.1 as u32);
        let out_ctx = self.input_ctx + self.ctx_size * (1 + dci_out as usize);
        w32(out_ctx, 1);
        w32(
            out_ctx + 4,
            (3 << 1) | (2 << 3) | ((ep_out.1 as u32) << 16),
        );
        w64(out_ctx + 8, (self.ep2_ring as u64) | 1);
        w32(out_ctx + 16, ep_out.1 as u32);
        cache_clean(self.input_ctx, PAGE_SIZE);
        barrier();
        let ctx = self.input_ctx;
        self.ring_cmd(12, ctx as u32, (ctx >> 32) as u32, 0, self.slot);
        let ev = self.wait_event(33, 1000)?;
        if (ev[2] >> 24) != 1 {
            return Err("Configure Bulk Endpoints failed");
        }
        Ok(())
    }

    fn bulk_transfer(
        &mut self,
        dci: u32,
        buf: usize,
        len: usize,
        data_in: bool,
        ep1: bool,
    ) -> Result<usize, &'static str> {
        let (ring, mut enq, mut cycle) = if ep1 {
            (self.ep1_ring, self.ep1_enq, self.ep1_cycle)
        } else {
            (self.ep2_ring, self.ep2_enq, self.ep2_cycle)
        };
        let addr = ring + enq * 16;
        w32(addr, buf as u32);
        w32(addr + 4, (buf >> 32) as u32);
        w32(addr + 8, len as u32);
        let flags = (1 << 10) | (1 << 5) | if data_in { 1 << 16 } else { 0 };
        w32(addr + 12, cycle | flags);
        enq += 1;
        if enq >= 256 {
            enq = 0;
            cycle ^= 1;
        }
        if ep1 {
            self.ep1_enq = enq;
            self.ep1_cycle = cycle;
        } else {
            self.ep2_enq = enq;
            self.ep2_cycle = cycle;
        }
        cache_clean(ring, PAGE_SIZE);
        barrier();
        w32(self.db + (self.slot as usize) * 4, dci);
        let deadline = now_ms() + 1500;
        loop {
            while let Some(ev) = self.poll_event() {
                let dtype = (ev[3] >> 10) & 0x3F;
                if dtype != 32 {
                    continue;
                }
                let slot = ev[3] >> 24;
                let ep = (ev[3] >> 16) & 0x1F;
                if slot != self.slot || ep != dci {
                    continue;
                }
                let code = ev[2] >> 24;
                if code != 1 && code != 13 {
                    return Err("bulk transfer failed");
                }
                let residual = (ev[2] & 0xFFFFFF) as usize;
                return Ok(len.saturating_sub(residual));
            }
            if now_ms() >= deadline {
                return Err("bulk transfer timeout");
            }
            core::hint::spin_loop();
        }
    }

    fn read_dongle_token(&mut self) -> Result<(), &'static str> {
        let cbw = self.ctrl_buf;
        let data = self.ctrl_buf + 64;
        let csw = self.ctrl_buf + 1024;
        unsafe { core::ptr::write_bytes(self.ctrl_buf as *mut u8, 0, PAGE_SIZE) };
        // TEST UNIT READY first (some devices report UNIT ATTENTION on
        // the first command after reset).
        w32(cbw, 0x4342_5355);
        w32(cbw + 4, 0x5041_5252);
        w8(cbw + 14, 6);
        w8(cbw + 15, 0x00);
        cache_clean(self.ctrl_buf, PAGE_SIZE);
        barrier();
        self.bulk_transfer(self.ep_out_dci, cbw, 31, false, false)?;
        self.bulk_transfer(self.ep1_dci, csw, 13, true, true)?;
        cache_clean_invalidate(self.ctrl_buf, PAGE_SIZE);
        unsafe { core::ptr::write_bytes(self.ctrl_buf as *mut u8, 0, PAGE_SIZE) };
        w32(cbw, 0x4342_5355); // "USBC"
        w32(cbw + 4, 0x5041_5253); // tag
        w32(cbw + 8, 512); // dCBWDataTransferLength
        w8(cbw + 12, 0x80); // IN
        w8(cbw + 13, 0); // LUN
        w8(cbw + 14, 10); // CB length
        w8(cbw + 15, 0x28); // READ(10)
        w8(cbw + 16, 0);
        w8(cbw + 17, 0);
        w8(cbw + 18, 0);
        w8(cbw + 19, 0); // LBA 0
        w8(cbw + 20, 0);
        w8(cbw + 21, 0);
        w8(cbw + 22, 0);
        w8(cbw + 23, 1); // one 512-byte block
        w8(cbw + 24, 0);
        cache_clean(self.ctrl_buf, PAGE_SIZE);
        barrier();
        let _ = self.bulk_transfer(self.ep_out_dci, cbw, 31, false, false)?;
        let n = self.bulk_transfer(self.ep1_dci, data, 512, true, true)?;
        let _ = self.bulk_transfer(self.ep1_dci, csw, 13, true, true)?;
        cache_clean_invalidate(self.ctrl_buf, PAGE_SIZE);
        if r32(csw) != 0x5342_5355 {
            return Err("bad BOT CSW signature");
        }
        if r8(csw + 12) != 0 {
            return Err("SCSI READ(10) failed");
        }
        let slice = unsafe { core::slice::from_raw_parts(data as *const u8, n.min(512)) };
        let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        self.dongle = slice[..end].to_vec();
        Ok(())
    }

    fn post_report_trb(&mut self) {
        let idx = self.ep1_enq;
        let addr = self.ep1_ring + idx * 16;
        let buf = self.report_buf + (idx & 3) * 8;
        w32(addr, buf as u32);
        w32(addr + 4, (buf >> 32) as u32);
        w32(addr + 8, 8);
        w32(addr + 12, self.ep1_cycle | (1 << 10) | (1 << 5)); // Normal, IOC
        self.ep1_enq += 1;
        if self.ep1_enq >= 256 {
            self.ep1_enq = 0;
            self.ep1_cycle ^= 1;
        }
        cache_clean(self.ep1_ring, PAGE_SIZE);
        barrier();
        w32(self.db + (self.slot as usize) * 4, self.ep1_dci);
    }

    fn reset_port(&mut self, port: u32) -> bool {
        let reg = self.op + 0x400 + ((port - 1) as usize) * 0x10;
        let portsc = r32(reg);
        if portsc & 1 == 0 {
            return false;
        }
        // Clear all change bits, keep power, set PR (port reset).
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
        // Acknowledge the reset change bit.
        w32(reg, (v & !0xFE_0000) | 0xFE_0000);
        let v2 = r32(reg);
        let enabled = v2 & (1 << 1) != 0;
        self.speed = (v2 >> 10) & 0xF;
        enabled
    }

    fn init(&mut self, uart: &mut Uart) -> bool {
        let Some(base) = find_xhci() else {
            let _ = writeln!(
                uart,
                "  usb: no xHCI controller on PCIe bus (run QEMU with -device qemu-xhci -device usb-kbd)"
            );
            return false;
        };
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
        let _ = writeln!(
            uart,
            "  usb: xHCI at {:#x} (version {:#x}, {} slots, {} ports, context {} bytes)",
            base, version, max_slots, max_ports, ctx_size
        );
        if !self.wait_bits(op + 0x04, 1 << 11, false, 500) {
            let _ = writeln!(uart, "  usb: controller not ready (CNR stuck)");
            return false;
        }
        w32(op + 0x00, 0);
        let _ = self.wait_bits(op + 0x04, 1, true, 200);
        w32(op + 0x00, 2); // HCRST
        if !self.wait_bits(op + 0x00, 2, false, 500) || !self.wait_bits(op + 0x04, 1 << 11, false, 500) {
            let _ = writeln!(uart, "  usb: controller reset failed");
            return false;
        }
        self.base = base;
        self.op = op;
        self.rt = rt;
        self.db = db;
        self.ctx_size = ctx_size;
        self.max_slots = max_slots;
        self.max_ports = max_ports;
        let Some(dcbaa) = self.alloc_page() else { return false };
        let Some(cmd_ring) = self.alloc_page() else { return false };
        let Some(evt_ring) = self.alloc_page() else { return false };
        let Some(erst) = self.alloc_page() else { return false };
        let Some(input_ctx) = self.alloc_page() else { return false };
        let Some(ctrl_buf) = self.alloc_page() else { return false };
        let Some(ep0_ring) = self.alloc_page() else { return false };
        let Some(ep1_ring) = self.alloc_page() else { return false };
        let Some(ep2_ring) = self.alloc_page() else { return false };
        let Some(report_buf) = self.alloc_page() else { return false };
        let Some(dev_ctx) = self.alloc_page() else { return false };
        self.dcbaa = dcbaa;
        self.dev_ctx = dev_ctx;
        self.cmd_ring = cmd_ring;
        self.evt_ring = evt_ring;
        self.erst = erst;
        self.input_ctx = input_ctx;
        self.ctrl_buf = ctrl_buf;
        self.ep0_ring = ep0_ring;
        self.ep1_ring = ep1_ring;
        self.ep2_ring = ep2_ring;
        self.report_buf = report_buf;
        w32(op + 0x08, 1); // PAGESIZE = 4 KiB
        w64(op + 0x30, dcbaa as u64); // DCBAAP
        w32(op + 0x38, max_slots.min(32)); // CONFIG: MaxSlotsEn
        w64(op + 0x18, (cmd_ring as u64) | 1); // CRCR: RCS=1
        // Event ring segment table: one segment of 256 TRBs.
        w64(erst, evt_ring as u64);
        w32(erst + 8, 256);
        w32(erst + 12, 0);
        w32(rt + 0x28, 1); // ERSTSZ
        w64(rt + 0x30, erst as u64); // ERSTBA
        w64(rt + 0x38, evt_ring as u64); // ERDP
        w32(rt + 0x20, 0); // IMAN: interrupts off, polled
        cache_clean(erst, PAGE_SIZE);
        cache_clean(dcbaa, PAGE_SIZE);
        cache_clean(cmd_ring, PAGE_SIZE);
        cache_clean(evt_ring, PAGE_SIZE);
        barrier();
        w32(op + 0x00, 1); // USBCMD: RS
        if !self.wait_bits(op + 0x04, 1 << 11, false, 500) {
            let _ = writeln!(uart, "  usb: controller did not start");
            return false;
        }
        let _ = writeln!(uart, "  usb: xHCI running (polled, interrupts off)");

        // Find a port with a connected device and reset it.
        let mut found_port = 0u32;
        for port in 1..=max_ports {
            let reg = op + 0x400 + ((port - 1) as usize) * 0x10;
            if r32(reg) & 1 == 0 {
                continue;
            }
            let _ = writeln!(
                uart,
                "  usb: port {}: device connected, resetting...",
                port
            );
            if self.reset_port(port) {
                found_port = port;
                let _ = writeln!(
                    uart,
                    "  usb: port {}: reset ok, enabled, speed {}",
                    port, self.speed
                );
                break;
            } else {
                let _ = writeln!(uart, "  usb: port {}: reset failed", port);
            }
        }
        if found_port == 0 {
            let _ = writeln!(uart, "  usb: no enabled device on any port");
            return false;
        }
        self.port = found_port;
        // Drain port status change events produced by the reset.
        while self.poll_event().is_some() {}
        let slot = match self.enable_slot() {
            Ok(s) => s,
            Err(e) => {
                let _ = writeln!(uart, "  usb: {}", e);
                return false;
            }
        };
        self.slot = slot;
        if let Err(e) = self.address_device() {
            let _ = writeln!(uart, "  usb: {}", e);
            return false;
        }
        let _ = writeln!(uart, "  usb: slot {} addressed (EP0 ready)", slot);
        // Device descriptor.
        let n = match self.get_descriptor(1, 0, 18) {
            Ok(n) => n,
            Err(e) => {
                let _ = writeln!(uart, "  usb: GET_DESCRIPTOR(device): {}", e);
                return false;
            }
        };
        if n < 18 {
            let _ = writeln!(uart, "  usb: short device descriptor ({} bytes)", n);
            return false;
        }
        let (vid, pid, mps0) = (
            u16::from_le_bytes([r8(self.ctrl_buf + 8), r8(self.ctrl_buf + 9)]),
            u16::from_le_bytes([r8(self.ctrl_buf + 10), r8(self.ctrl_buf + 11)]),
            r8(self.ctrl_buf + 7),
        );
        let _ = writeln!(
            uart,
            "  usb: device {:04x}:{:04x} (bMaxPacketSize0 {})",
            vid, pid, mps0
        );
        // Configuration descriptor: header first, then full length.
        if let Err(e) = self.get_descriptor(2, 0, 9) {
            let _ = writeln!(uart, "  usb: GET_DESCRIPTOR(config head): {}", e);
            return false;
        }
        let total_len = (r8(self.ctrl_buf + 2) as usize) | ((r8(self.ctrl_buf + 3) as usize) << 8);
        if total_len < 9 || total_len > 512 {
            let _ = writeln!(uart, "  usb: bad config descriptor length {}", total_len);
            return false;
        }
        if let Err(e) = self.get_descriptor(2, 0, total_len as u16) {
            let _ = writeln!(uart, "  usb: GET_DESCRIPTOR(config): {}", e);
            return false;
        }
        let cfg = unsafe { core::slice::from_raw_parts(self.ctrl_buf as *const u8, total_len) };
        let cfg_value = cfg[5];
        let mut iface_class = 0u8;
        let mut iface_sub = 0u8;
        let mut iface_proto = 0u8;
        let mut ep_in: Option<(u8, u16, u8)> = None;
        let mut ep_bulk_in: Option<(u8, u16)> = None;
        let mut ep_bulk_out: Option<(u8, u16)> = None;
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
                    if attr & 0x03 == 2 {
                        if addr & 0x80 != 0 && ep_bulk_in.is_none() {
                            ep_bulk_in = Some((addr, mps));
                        } else if addr & 0x80 == 0 && ep_bulk_out.is_none() {
                            ep_bulk_out = Some((addr, mps));
                        }
                    }
                }
                _ => {}
            }
            i += blen;
        }
        let _ = writeln!(
            uart,
            "  usb: interface class {} subclass {} protocol {} (HID boot keyboard = 3/1/1)",
            iface_class, iface_sub, iface_proto
        );
        if iface_class == 8 && iface_sub == 6 && iface_proto == 0x50 {
            let (Some(bin), Some(bout)) = (ep_bulk_in, ep_bulk_out) else {
                let _ = writeln!(uart, "  usb: mass-storage device without bulk endpoints");
                return false;
            };
            if let Err(e) = self.set_configuration(cfg_value) {
                let _ = writeln!(uart, "  usb: SET_CONFIGURATION({}): {}", cfg_value, e);
                return false;
            }
            if let Err(e) = self.configure_bulk_endpoints(bin, bout) {
                let _ = writeln!(uart, "  usb: {}", e);
                return false;
            }
            match self.read_dongle_token() {
                Ok(()) => {
                    self.mode = 2;
                    self.ready = true;
                    let _ = writeln!(
                        uart,
                        "  usb: dongle token ready ({} bytes from USB mass-storage LBA 0)",
                        self.dongle.len()
                    );
                    return true;
                }
                Err(e) => {
                    let _ = writeln!(uart, "  usb: dongle token read failed: {}", e);
                    return false;
                }
            }
        }
        let Some((ep_addr, ep_mps, ep_interval)) = ep_in else {
            let _ = writeln!(uart, "  usb: no interrupt-IN endpoint in configuration");
            return false;
        };
        self.ep_addr = ep_addr;
        self.ep_mps = ep_mps;
        self.ep_interval = ep_interval;
        if let Err(e) = self.set_configuration(cfg_value) {
            let _ = writeln!(uart, "  usb: SET_CONFIGURATION({}): {}", cfg_value, e);
            return false;
        }
        if let Err(e) = self.set_boot_protocol() {
            let _ = writeln!(uart, "  usb: HID SET_PROTOCOL(boot) failed: {}", e);
        }
        if let Err(e) = self.configure_endpoint() {
            let _ = writeln!(uart, "  usb: {}", e);
            return false;
        }
        // Keep four interrupt-IN TRBs posted.
        for _ in 0..4 {
            self.post_report_trb();
        }
        self.mode = 1;
        self.ready = true;
        let _ = writeln!(
            uart,
            "  usb: HID keyboard ready: EP{:#04x} IN, mps {}, interval {} ms (boot protocol)",
            ep_addr, ep_mps, ep_interval
        );
        true
    }

    fn handle_report(&mut self, report: &[u8]) {
        let Some((keys, shift)) = parse_report(report) else {
            return;
        };
        let new_keys = newly_pressed(&self.prev_keys, &keys);
        self.shift = shift;
        for usage in new_keys {
            if usage == 0x39 {
                self.caps = !self.caps;
                kprintln!("[usb] caps lock -> {}", self.caps);
                continue;
            }
            if let Some(ev) = usage_to_event(usage, shift, self.caps) {
                let code = match ev {
                    KeyEvent::Char(c) => c as u32,
                    KeyEvent::Enter => crate::input::KEY_ENTER,
                    KeyEvent::Backspace => crate::input::KEY_BACKSPACE,
                };
                crate::input::key_push(code);
                self.keys_pressed += 1;
                kprintln!("[usb] key usage {:#04x} -> {:#x}", usage, code);
            }
        }
        self.prev_keys = keys;
    }

    fn poll(&mut self) {
        if !self.ready || self.mode != 1 {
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
                let report =
                    unsafe { core::slice::from_raw_parts(buf as *const u8, 8) };
                self.handle_report(report);
            }
            self.post_report_trb();
        }
    }
}

static mut XHCI: Xhci = Xhci::empty();
static USB_READY: AtomicBool = AtomicBool::new(false);

fn dev() -> &'static mut Xhci {
    unsafe { &mut *(&raw mut XHCI) }
}

pub(crate) fn init(uart: &mut Uart) -> bool {
    let x = dev();
    if x.init(uart) {
        USB_READY.store(true, Ordering::Relaxed);
        true
    } else {
        false
    }
}

pub(crate) fn poll() {
    if !USB_READY.load(Ordering::Relaxed) {
        return;
    }
    dev().poll();
}

pub(crate) fn dongle_token() -> Option<String> {
    let x = dev();
    if x.mode != 2 || x.dongle.is_empty() {
        return None;
    }
    let end = x.dongle.iter().position(|&b| b == 0).unwrap_or(x.dongle.len());
    String::from_utf8(x.dongle[..end].to_vec()).ok()
}

pub(crate) fn summary() -> String {
    let x = dev();
    if !x.ready {
        return String::from("no USB keyboard (xHCI not ready)");
    }
    if x.mode == 2 {
        return format!(
            "xHCI at {:#x}: slot {}, port {}, speed {}, USB dongle token ({} bytes)",
            x.base, x.slot, x.port, x.speed, x.dongle.len()
        );
    }
    format!(
        "xHCI at {:#x}: slot {}, port {}, speed {}, HID keyboard EP{:#04x} IN mps {}, {} reports, {} keys",
        x.base, x.slot, x.port, x.speed, x.ep_addr, x.ep_mps, x.reports, x.keys_pressed
    )
}
