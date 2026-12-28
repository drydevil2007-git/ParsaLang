//! ParsaOS kernel module: input (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Keyboard + pointer input via virtio-mmio — milestones 6 and 8.
//
// QEMU virt exposes 32 virtio-mmio transports at 0x0a000000, 0x200
// apart; INTID = 48 + transport index (SPI 16 + index). We scan for
// device ID 18 (input), initialise the modern (version 2) interface,
// set up the event virtqueue (queue 0) with 64 event buffers, and
// process evdev events from the IRQ handler, with a poll on every
// main-loop wakeup as a safety net (documented hybrid: IRQ is the
// fast path, polling guarantees no event is ever stuck). Milestone 8
// runs a second instance of the same transport for a tablet/mouse;
// the two are told apart by config-space EV_BITS (see input_probe),
// never by scan order.
//
// Decoding: evdev code -> USB HID usage -> character via Latin layout
// or the vendored Persian ISIRI 9147 tables (kernel/input/keymap_fa.rs).
// Alt+Shift toggles Fa/En, like justOS. Since milestone 11 decoded
// keys go into a ring buffer for the shell task (below), which owns
// echo and line editing; the GUI terminal window (milestone 13,
// gui.rs) renders the shell state, and pointer events dispatch
// straight to the window manager. This module kept the milestone
// 6/8 transport + decoding over the PR stack's unified event ring:
// the key ring + shell task already provided the decoupling.

pub(crate) const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
pub(crate) const VIRTIO_MMIO_STRIDE: usize = 0x200;
pub(crate) const VIRTIO_MMIO_COUNT: usize = 32;
pub(crate) const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"
pub(crate) const VIRTIO_DEV_INPUT: u32 = 18;

// virtio-mmio register offsets (modern, version 2)
pub(crate) const VMMIO_MAGIC: usize = 0x00;
pub(crate) const VMMIO_VERSION: usize = 0x04;
pub(crate) const VMMIO_DEVICE_ID: usize = 0x08;
pub(crate) const VMMIO_DEVICE_FEATURES: usize = 0x10;
pub(crate) const VMMIO_DEVICE_FEATURES_SEL: usize = 0x14;
pub(crate) const VMMIO_DRIVER_FEATURES: usize = 0x20;
pub(crate) const VMMIO_DRIVER_FEATURES_SEL: usize = 0x24;
pub(crate) const VMMIO_QUEUE_SEL: usize = 0x30;
pub(crate) const VMMIO_QUEUE_NUM_MAX: usize = 0x34;
pub(crate) const VMMIO_QUEUE_NUM: usize = 0x38;
pub(crate) const VMMIO_QUEUE_READY: usize = 0x44;
pub(crate) const VMMIO_QUEUE_NOTIFY: usize = 0x50;
pub(crate) const VMMIO_INTERRUPT_STATUS: usize = 0x60;
pub(crate) const VMMIO_INTERRUPT_ACK: usize = 0x64;
pub(crate) const VMMIO_STATUS: usize = 0x70;
pub(crate) const VMMIO_QUEUE_DESC_LOW: usize = 0x80;
pub(crate) const VMMIO_QUEUE_DESC_HIGH: usize = 0x84;
pub(crate) const VMMIO_QUEUE_DRIVER_LOW: usize = 0x90;
pub(crate) const VMMIO_QUEUE_DRIVER_HIGH: usize = 0x94;
pub(crate) const VMMIO_QUEUE_DEVICE_LOW: usize = 0xa0;
pub(crate) const VMMIO_QUEUE_DEVICE_HIGH: usize = 0xa4;

pub(crate) const VIRTIO_STATUS_ACKNOWLEDGE: u32 = 1;
pub(crate) const VIRTIO_STATUS_DRIVER: u32 = 2;
pub(crate) const VIRTIO_STATUS_DRIVER_OK: u32 = 4;
pub(crate) const VIRTIO_STATUS_FEATURES_OK: u32 = 8;

pub(crate) const VQ_SIZE: usize = 64;
pub(crate) const EV_BUF_SIZE: usize = 8; // virtio_input_event {u16 type, u16 code, u32 value}

// One virtio-input device (keyboard or pointer). Both roles share
// the transport/queue code; they are told apart by config space
// (see input_probe), not by scan order, so QEMU device order on the
// command line does not matter.
pub(crate) struct InputDev {
    pub(crate) base: usize,
    pub(crate) intid: u32,
    pub(crate) desc: usize,
    pub(crate) avail: usize,
    pub(crate) used: usize,
    pub(crate) buffers: usize,
    pub(crate) qsize: usize,
    pub(crate) last_used: u64,
    pub(crate) avail_idx: u64,
}

pub(crate) static mut KBD_DEV: Option<InputDev> = None;
pub(crate) static mut MOUSE_DEV: Option<InputDev> = None;

/// Pointer capabilities from config space (milestone 8), read by
/// the GUI mouse handler to scale absolute axes.
pub(crate) static mut MOUSE_PRESENT: bool = false;
pub(crate) static mut MOUSE_ABS: bool = true;
pub(crate) static mut MOUSE_ABS_X: (u32, u32) = (0, 32767);
pub(crate) static mut MOUSE_ABS_Y: (u32, u32) = (0, 32767);

/// Scale an absolute axis value from the device range to
/// `0..extent-1`, rounding to nearest so an injected (1000, 451)
/// lands on (1000, 451).
pub(crate) fn scale_abs(value: u32, range: (u32, u32), extent: i32) -> i32 {
    let (min, max) = range;
    let v = value.clamp(min, max) as u64;
    let span = (max - min) as u64;
    (((v - min as u64) * (extent as u64 - 1) + span / 2) / span) as i32
}

pub(crate) fn vmmio_read(base: usize, off: usize) -> u32 {
    unsafe { mmio_read(base + off) }
}
pub(crate) fn vmmio_write(base: usize, off: usize, val: u32) {
    unsafe { mmio_write(base + off, val) }
}

impl InputDev {
    /// Offer all event buffers to the device (avail ring) and notify.
    pub(crate) fn offer_buffers(&mut self) {
        for i in 0..self.qsize {
            let d = self.desc + i * 16;
            unsafe {
                write_volatile(d as *mut u64, (self.buffers + i * EV_BUF_SIZE) as u64);
                write_volatile((d + 8) as *mut u32, EV_BUF_SIZE as u32);
                write_volatile((d + 12) as *mut u16, 2); // VIRTQ_DESC_F_WRITE
                write_volatile((d + 14) as *mut u16, 0);
                // avail ring: flags(2) idx(2) ring[qsize]
                write_volatile((self.avail + 4 + i * 2) as *mut u16, i as u16);
            }
        }
        self.avail_idx += self.qsize as u64;
        unsafe { write_volatile((self.avail + 2) as *mut u16, self.avail_idx as u16) };
        cache_clean(self.desc, self.qsize * 16);
        cache_clean(self.avail, 4 + self.qsize * 2);
        unsafe { asm!("dsb sy") };
        vmmio_write(self.base, VMMIO_QUEUE_NOTIFY, 0);
    }

    /// Re-offer one consumed buffer to the device.
    pub(crate) fn requeue(&mut self, id: usize) {
        let idx = self.avail_idx;
        unsafe {
            write_volatile(
                (self.avail + 4 + (idx as usize % self.qsize) * 2) as *mut u16,
                id as u16,
            );
        }
        self.avail_idx = idx + 1;
        unsafe { write_volatile((self.avail + 2) as *mut u16, (idx + 1) as u16) };
        cache_clean(self.avail, 4 + self.qsize * 2);
        unsafe { asm!("dsb sy") };
        vmmio_write(self.base, VMMIO_QUEUE_NOTIFY, 0);
    }
}

// --- virtio-input config space (device-specific, at +0x100) --------
//
// struct virtio_input_config { u8 select; u8 subsel; u8 size;
//   u8 reserved[5]; union { char string[128]; u8 bitmap[128];
//   struct { u32 min, max, fuzz, flat, res; } abs; } }
// Writing select/subsel makes the device fill size + data. This is
// how keyboard vs tablet vs mouse (all device ID 18) are told apart:
// a pointer advertises EV_ABS (tablet) or EV_REL (mouse) axes plus
// BTN_LEFT in its EV_BITS bitmaps; a keyboard advertises only keys.
pub(crate) const VMMIO_CONFIG: usize = 0x100;
pub(crate) const CFG_ID_NAME: u8 = 0x01;
pub(crate) const CFG_EV_BITS: u8 = 0x11;
pub(crate) const CFG_ABS_INFO: u8 = 0x12;
pub(crate) const EV_SYN: u16 = 0;
pub(crate) const EV_KEY: u16 = 1;
pub(crate) const EV_REL: u16 = 2;
pub(crate) const EV_ABS: u16 = 3;
pub(crate) const BTN_LEFT: u16 = 0x110;
pub(crate) const BTN_RIGHT: u16 = 0x111;
pub(crate) const BTN_MIDDLE: u16 = 0x112;

/// Read one config item into `buf`; returns bytes valid (device size,
/// capped at buf len).
pub(crate) fn input_config_read(base: usize, select: u8, subsel: u8, buf: &mut [u8]) -> usize {
    unsafe {
        write_volatile((base + VMMIO_CONFIG) as *mut u8, select);
        write_volatile((base + VMMIO_CONFIG + 1) as *mut u8, subsel);
        asm!("dsb sy");
        let size = read_volatile((base + VMMIO_CONFIG + 2) as *const u8) as usize;
        let n = core::cmp::min(size, buf.len());
        for (i, b) in buf.iter_mut().take(n).enumerate() {
            *b = read_volatile((base + VMMIO_CONFIG + 8 + i) as *const u8);
        }
        n
    }
}

pub(crate) fn bitmap_has(bitmap: &[u8], n: usize, code: u16) -> bool {
    let byte = (code / 8) as usize;
    byte < n && bitmap[byte] & (1 << (code % 8)) != 0
}

pub(crate) struct InputCaps {
    pub(crate) name: [u8; 64],
    pub(crate) name_len: usize,
    pub(crate) is_pointer: bool,
    pub(crate) is_abs: bool, // tablet (absolute) vs mouse (relative)
    pub(crate) abs_x: (u32, u32),
    pub(crate) abs_y: (u32, u32),
}

pub(crate) fn input_probe(base: usize) -> InputCaps {
    let mut caps = InputCaps {
        name: [0; 64],
        name_len: 0,
        is_pointer: false,
        is_abs: false,
        abs_x: (0, 32767),
        abs_y: (0, 32767),
    };
    caps.name_len = input_config_read(base, CFG_ID_NAME, 0, &mut caps.name);
    // QEMU's ID_NAME ends with a newline; trim it (and any NULs).
    while caps.name_len > 0 && matches!(caps.name[caps.name_len - 1], 0 | b'\n' | b'\r') {
        caps.name_len -= 1;
    }
    let mut bits = [0u8; 128];
    let n_key = input_config_read(base, CFG_EV_BITS, EV_KEY as u8, &mut bits);
    let has_btn = bitmap_has(&bits, n_key, BTN_LEFT);
    let n_abs = input_config_read(base, CFG_EV_BITS, EV_ABS as u8, &mut bits);
    let has_abs = bitmap_has(&bits, n_abs, 0) && bitmap_has(&bits, n_abs, 1); // ABS_X/Y
    let n_rel = input_config_read(base, CFG_EV_BITS, EV_REL as u8, &mut bits);
    let has_rel = bitmap_has(&bits, n_rel, 0) && bitmap_has(&bits, n_rel, 1); // REL_X/Y
    caps.is_pointer = has_btn && (has_abs || has_rel);
    caps.is_abs = has_abs;
    if has_abs {
        for (axis, slot) in [(0u8, &mut caps.abs_x), (1u8, &mut caps.abs_y)] {
            let mut info = [0u8; 20];
            if input_config_read(base, CFG_ABS_INFO, axis, &mut info) >= 8 {
                let min = u32::from_le_bytes([info[0], info[1], info[2], info[3]]);
                let max = u32::from_le_bytes([info[4], info[5], info[6], info[7]]);
                if max > min {
                    *slot = (min, max);
                }
            }
        }
    }
    caps
}

/// Set up event queue 0 (modern v2 or legacy v1 transport).
/// Returns (desc, avail, used, buffers, qsize).
pub(crate) fn input_setup_queue(
    uart: &mut Uart,
    label: &str,
    base: usize,
    version: u32,
) -> Option<(usize, usize, usize, usize, usize)> {
    if version == 2 {
        // Modern: accept VIRTIO_F_VERSION_1 (bit 32) if offered.
        vmmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 1);
        let feat_hi = vmmio_read(base, VMMIO_DEVICE_FEATURES);
        vmmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 0);
        vmmio_write(base, VMMIO_DRIVER_FEATURES, 0);
        vmmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 1);
        vmmio_write(base, VMMIO_DRIVER_FEATURES, feat_hi & 1);
        vmmio_write(
            base,
            VMMIO_STATUS,
            VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_FEATURES_OK,
        );
        if vmmio_read(base, VMMIO_STATUS) & VIRTIO_STATUS_FEATURES_OK == 0 {
            let _ = writeln!(uart, "  {}: FEATURES_OK rejected by device", label);
            return None;
        }
        vmmio_write(base, VMMIO_QUEUE_SEL, 0);
        let num_max = vmmio_read(base, VMMIO_QUEUE_NUM_MAX);
        if num_max == 0 {
            let _ = writeln!(uart, "  {}: event queue unavailable", label);
            return None;
        }
        let qnum = core::cmp::min(VQ_SIZE as u32, num_max);
        vmmio_write(base, VMMIO_QUEUE_NUM, qnum);
        let desc = frame_alloc()?;
        let avail = frame_alloc()?;
        let used = frame_alloc()?;
        let buffers = frame_alloc()?;
        for page in [desc, avail, used, buffers] {
            unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
        }
        vmmio_write(base, VMMIO_QUEUE_DESC_LOW, desc as u32);
        vmmio_write(base, VMMIO_QUEUE_DESC_HIGH, (desc >> 32) as u32);
        vmmio_write(base, VMMIO_QUEUE_DRIVER_LOW, avail as u32);
        vmmio_write(base, VMMIO_QUEUE_DRIVER_HIGH, (avail >> 32) as u32);
        vmmio_write(base, VMMIO_QUEUE_DEVICE_LOW, used as u32);
        vmmio_write(base, VMMIO_QUEUE_DEVICE_HIGH, (used >> 32) as u32);
        vmmio_write(base, VMMIO_QUEUE_READY, 1);
        Some((desc, avail, used, buffers, qnum as usize))
    } else if version == 1 {
        // Legacy (QEMU virt default): 32-bit features, queue laid
        // out as desc table + avail ring, used ring page-aligned
        // after, addressed by QueuePFN. GuestPageSize/QueueAlign
        // registers only exist in this interface.
        const VMMIO_GUEST_PAGE_SIZE: usize = 0x28;
        const VMMIO_QUEUE_ALIGN: usize = 0x3c;
        const VMMIO_QUEUE_PFN: usize = 0x40;
        vmmio_write(base, VMMIO_DRIVER_FEATURES, 0);
        vmmio_write(base, VMMIO_GUEST_PAGE_SIZE, PAGE_SIZE as u32);
        vmmio_write(base, VMMIO_QUEUE_SEL, 0);
        let num_max = vmmio_read(base, VMMIO_QUEUE_NUM_MAX);
        if num_max == 0 {
            let _ = writeln!(uart, "  {}: event queue unavailable", label);
            return None;
        }
        let qnum = core::cmp::min(VQ_SIZE as u32, num_max);
        vmmio_write(base, VMMIO_QUEUE_NUM, qnum);
        // Two contiguous frames: [desc|avail][used], plus buffers.
        let desc = frame_alloc()?;
        let second = frame_alloc()?;
        if second != desc + PAGE_SIZE {
            let _ = writeln!(uart, "  {}: queue frames not contiguous", label);
            return None;
        }
        let avail = desc + qnum as usize * 16;
        let used = second;
        let buffers = frame_alloc()?;
        for page in [desc, second, buffers] {
            unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
        }
        vmmio_write(base, VMMIO_QUEUE_ALIGN, PAGE_SIZE as u32);
        vmmio_write(base, VMMIO_QUEUE_PFN, (desc >> 12) as u32);
        Some((desc, avail, used, buffers, qnum as usize))
    } else {
        let _ = writeln!(uart, "  {}: virtio-mmio v{} not supported", label, version);
        None
    }
}

/// Scan transports, initialise the first keyboard and the first
/// pointer (tablet preferred by QEMU command line; a relative mouse
/// works too). Missing devices are a graceful fallback, not a halt.
pub(crate) fn input_init(uart: &mut Uart) {
    for i in 0..VIRTIO_MMIO_COUNT {
        let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
        if vmmio_read(base, VMMIO_MAGIC) != VIRTIO_MAGIC {
            continue;
        }
        let version = vmmio_read(base, VMMIO_VERSION);
        if vmmio_read(base, VMMIO_DEVICE_ID) != VIRTIO_DEV_INPUT {
            continue;
        }
        // Reset, then ACKNOWLEDGE | DRIVER, then probe config space
        // to learn what this input device actually is.
        vmmio_write(base, VMMIO_STATUS, 0);
        vmmio_write(base, VMMIO_STATUS, VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER);
        let caps = input_probe(base);
        let name = core::str::from_utf8(&caps.name[..caps.name_len]).unwrap_or("?");
        let (label, slot_taken) = if caps.is_pointer {
            ("mouse", unsafe { (*(&raw const MOUSE_DEV)).is_some() })
        } else {
            ("keyboard", unsafe { (*(&raw const KBD_DEV)).is_some() })
        };
        if slot_taken {
            let _ = writeln!(uart, "  input: ignoring extra {} '{}' at {:#x}", label, name, base);
            vmmio_write(base, VMMIO_STATUS, 0);
            continue;
        }
        let Some((desc, avail, used, buffers, qsize)) =
            input_setup_queue(uart, label, base, version)
        else {
            vmmio_write(base, VMMIO_STATUS, 0);
            continue;
        };
        let intid = 48 + i as u32;
        let mut dev = InputDev {
            base,
            intid,
            desc,
            avail,
            used,
            buffers,
            qsize,
            last_used: 0,
            avail_idx: 0,
        };
        dev.offer_buffers();
        let status = if version == 2 {
            VIRTIO_STATUS_ACKNOWLEDGE
                | VIRTIO_STATUS_DRIVER
                | VIRTIO_STATUS_FEATURES_OK
                | VIRTIO_STATUS_DRIVER_OK
        } else {
            VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_DRIVER_OK
        };
        vmmio_write(base, VMMIO_STATUS, status);
        if caps.is_pointer {
            unsafe {
                MOUSE_ABS = caps.is_abs;
                MOUSE_ABS_X = caps.abs_x;
                MOUSE_ABS_Y = caps.abs_y;
                MOUSE_PRESENT = true;
                *(&raw mut MOUSE_DEV) = Some(dev);
            }
            if caps.is_abs {
                let _ = writeln!(
                    uart,
                    "  mouse: virtio-tablet '{}' at {:#x} (transport {}, INTID {}, queue {}, abs x {}..{} y {}..{})",
                    name, base, i, intid, qsize,
                    caps.abs_x.0, caps.abs_x.1, caps.abs_y.0, caps.abs_y.1
                );
            } else {
                let _ = writeln!(
                    uart,
                    "  mouse: virtio-mouse '{}' at {:#x} (transport {}, INTID {}, queue {}, relative)",
                    name, base, i, intid, qsize
                );
            }
        } else {
            unsafe { *(&raw mut KBD_DEV) = Some(dev) };
            let _ = writeln!(
                uart,
                "  keyboard: virtio-input '{}' at {:#x} (transport {}, INTID {}, queue {})",
                name, base, i, intid, qsize
            );
        }
    }
    unsafe {
        if (*(&raw const KBD_DEV)).is_none() {
            let _ = writeln!(uart, "  keyboard: no virtio-input keyboard (run QEMU with -device virtio-keyboard-device)");
        }
        if (*(&raw const MOUSE_DEV)).is_none() {
            let _ = writeln!(uart, "  mouse: no virtio tablet/mouse (run QEMU with -device virtio-tablet-device); cursor disabled");
        }
    }
}

/// Enable one SPI in the GIC distributor (priority + target CPU0).
pub(crate) fn gic_enable_spi(intid: u32) {
    unsafe {
        // Priority byte.
        write_volatile((GICD_IPRIORITYR + intid as usize) as *mut u8, 0x80);
        // Target: ITARGETSR at GICD+0x800, byte per INTID, CPU0 = 0x01.
        write_volatile((GICD + 0x800 + intid as usize) as *mut u8, 0x01);
        // Enable: ISENABLERn at GICD+0x100 + 4*(intid/32).
        mmio_write(GICD + 0x100 + 4 * (intid as usize / 32), 1 << (intid % 32));
    }
}

// --- Key decoding ---------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum KbdLayout {
    En,
    Fa,
}

pub(crate) static mut KBD_LAYOUT: KbdLayout = KbdLayout::En;
pub(crate) static mut KBD_SHIFT: bool = false;
pub(crate) static mut KBD_ALT: bool = false;
pub(crate) static mut KBD_ALTGR: bool = false;
pub(crate) static mut KBD_CAPS: bool = false;

/// evdev code -> USB HID usage (0 = unmapped / modifier handled apart).
pub(crate) fn evdev_to_hid(code: u16) -> u8 {
    match code {
        // Letters (evdev positions -> HID alphabetical usages 0x04..0x1D)
        30 => 0x04, // A
        48 => 0x05, // B
        46 => 0x06, // C
        32 => 0x07, // D
        18 => 0x08, // E
        33 => 0x09, // F
        34 => 0x0A, // G
        35 => 0x0B, // H
        23 => 0x0C, // I
        36 => 0x0D, // J
        37 => 0x0E, // K
        38 => 0x0F, // L
        50 => 0x10, // M
        49 => 0x11, // N
        24 => 0x12, // O
        25 => 0x13, // P
        16 => 0x14, // Q
        19 => 0x15, // R
        31 => 0x16, // S
        20 => 0x17, // T
        22 => 0x18, // U
        47 => 0x19, // V
        17 => 0x1A, // W
        45 => 0x1B, // X
        21 => 0x1C, // Y
        44 => 0x1D, // Z
        // Number row
        2..=10 => 0x1E + (code - 2) as u8, // 1..9
        11 => 0x27,                        // 0
        12 => 0x2D,                        // minus
        13 => 0x2E,                        // equal
        26 => 0x2F,                        // [
        27 => 0x30,                        // ]
        43 => 0x31,                        // backslash
        39 => 0x33,                        // ;
        40 => 0x34,                        // '
        41 => 0x35,                        // `
        51 => 0x36,                        // ,
        52 => 0x37,                        // .
        53 => 0x38,                        // /
        57 => 0x2C,                        // space
        _ => 0,
    }
}

pub(crate) fn latin_char(hid: u8, shift: bool, caps: bool) -> Option<char> {
    let upper = shift ^ caps;
    let c = match hid {
        0x04..=0x1D => {
            let base = if upper { b'A' } else { b'a' };
            (base + (hid - 0x04)) as char
        }
        0x1E..=0x27 => {
            let digits = b"1234567890";
            let shifted = b"!@#$%^&*()";
            if shift { shifted[(hid - 0x1E) as usize] as char } else { digits[(hid - 0x1E) as usize] as char }
        }
        0x2C => ' ',
        0x2D => if shift { '_' } else { '-' },
        0x2E => if shift { '+' } else { '=' },
        0x2F => if shift { '{' } else { '[' },
        0x30 => if shift { '}' } else { ']' },
        0x31 => if shift { '|' } else { '\\' },
        0x33 => if shift { ':' } else { ';' },
        0x34 => if shift { '"' } else { '\'' },
        0x35 => if shift { '~' } else { '`' },
        0x36 => if shift { '<' } else { ',' },
        0x37 => if shift { '>' } else { '.' },
        0x38 => if shift { '?' } else { '/' },
        _ => return None,
    };
    Some(c)
}

pub(crate) fn fa_char(hid: u8, shift: bool, altgr: bool) -> Option<char> {
    let pick = |e: keymap_fa::Entry| {
        let c = if altgr { e.3 } else if shift { e.2 } else { e.1 };
        if c == keymap_fa::N { None } else { Some(c) }
    };
    if (0x04..=0x1D).contains(&hid) {
        let (n, s, a) = keymap_fa::FA_LETTERS[(hid - 0x04) as usize];
        return pick((hid, n, s, a));
    }
    for &e in keymap_fa::FA.iter().chain(keymap_fa::COMMON.iter()) {
        if e.0 == hid {
            return pick(e);
        }
    }
    None
}

// --- Key event ring: IRQ decoder -> shell task (milestone 11) -----
//
// Before m11 the keyboard handler edited a line and redrew the
// framebuffer directly in IRQ context. Now it only decodes and
// pushes one u32 per key event into this ring; the shell task is
// the sole consumer and owns line editing, rendering and serial
// echo. Producer side runs with IRQs masked (IRQ handler, or the
// idle poll), consumer is a single task, so head/tail atomics with
// Acquire/Release are enough on one core. A full ring drops keys
// (counted) instead of blocking the IRQ handler.
pub(crate) const KEY_RING_SIZE: u64 = 256;
pub(crate) const KEY_BACKSPACE: u32 = 8;
pub(crate) const KEY_ENTER: u32 = 10;
pub(crate) const KEY_LAYOUT_EN: u32 = 0x20_0000;
pub(crate) const KEY_LAYOUT_FA: u32 = 0x20_0001;
pub(crate) static mut KEY_RING: [u32; KEY_RING_SIZE as usize] = [0; KEY_RING_SIZE as usize];
pub(crate) static KEY_HEAD: AtomicU64 = AtomicU64::new(0); // producer index
pub(crate) static KEY_TAIL: AtomicU64 = AtomicU64::new(0); // consumer index
pub(crate) static KEY_DROPPED: AtomicU64 = AtomicU64::new(0);

pub(crate) fn key_push(ev: u32) {
    let head = KEY_HEAD.load(Ordering::Relaxed);
    if head.wrapping_sub(KEY_TAIL.load(Ordering::Acquire)) >= KEY_RING_SIZE {
        KEY_DROPPED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    unsafe { (*(&raw mut KEY_RING))[(head % KEY_RING_SIZE) as usize] = ev };
    KEY_HEAD.store(head.wrapping_add(1), Ordering::Release);
}

pub(crate) fn key_pop() -> Option<u32> {
    let tail = KEY_TAIL.load(Ordering::Relaxed);
    if tail == KEY_HEAD.load(Ordering::Acquire) {
        return None;
    }
    let ev = unsafe { (*(&raw const KEY_RING))[(tail % KEY_RING_SIZE) as usize] };
    KEY_TAIL.store(tail.wrapping_add(1), Ordering::Release);
    Some(ev)
}

/// Handle one evdev event (type/code/value from virtio-input).
/// Decoding only (layouts, Alt+Shift, modifiers); every resulting
/// key event goes to the shell via the ring. No UART, no
/// framebuffer, no allocation in IRQ context anymore.
pub(crate) fn kbd_handle_event(ev_type: u16, code: u16, value: u32) {
    if ev_type != EV_KEY {
        return;
    }
    let pressed = value == 1;
    let repeated = value == 2;
    unsafe {
        // Alt+Shift completing the pair (either order) toggles layout.
        let toggle = (matches!(code, 42 | 54) && pressed && KBD_ALT)
            || (code == 56 && pressed && KBD_SHIFT);
        if toggle {
            KBD_LAYOUT = if KBD_LAYOUT == KbdLayout::En {
                KbdLayout::Fa
            } else {
                KbdLayout::En
            };
            key_push(if KBD_LAYOUT == KbdLayout::Fa {
                KEY_LAYOUT_FA
            } else {
                KEY_LAYOUT_EN
            });
        }
        match code {
            42 | 54 => KBD_SHIFT = pressed || repeated,
            56 => KBD_ALT = pressed || repeated,
            100 => KBD_ALTGR = pressed || repeated, // Right Alt = AltGr
            58 => {
                if pressed {
                    KBD_CAPS = !KBD_CAPS;
                }
            }
            14 => {
                if pressed || repeated {
                    key_push(KEY_BACKSPACE);
                }
            }
            28 => {
                if pressed {
                    key_push(KEY_ENTER);
                }
            }
            _ => {
                if !pressed && !repeated {
                    return;
                }
                let hid = evdev_to_hid(code);
                if hid == 0 {
                    return;
                }
                let c = match KBD_LAYOUT {
                    KbdLayout::En => latin_char(hid, KBD_SHIFT, KBD_CAPS),
                    KbdLayout::Fa => fa_char(hid, KBD_SHIFT, KBD_ALTGR),
                };
                if let Some(c) = c {
                    key_push(c as u32);
                }
            }
        }
    }
}


/// Drain completed event buffers from one device's used ring,
/// dispatch to its handler (keyboard decoder -> key ring, pointer
/// -> GUI window manager), re-offer the buffers. Called from the
/// IRQ handler and from the idle loop poll (IRQs masked there).
pub(crate) fn input_poll(mouse: bool) {
    let slot = if mouse {
        &raw mut MOUSE_DEV
    } else {
        &raw mut KBD_DEV
    };
    let Some(dev) = (unsafe { &mut *slot }) else {
        return;
    };
    // Acknowledge device interrupt if pending (also in IRQ path).
    let istatus = vmmio_read(dev.base, VMMIO_INTERRUPT_STATUS);
    if istatus != 0 {
        vmmio_write(dev.base, VMMIO_INTERRUPT_ACK, istatus);
    }
    cache_clean_invalidate(dev.used, PAGE_SIZE);
    cache_clean_invalidate(dev.buffers, PAGE_SIZE);
    let used_idx = unsafe { read_volatile((dev.used + 2) as *const u16) } as u64;
    let mut processed = 0usize;
    while dev.last_used != used_idx {
        let slot_idx = (dev.last_used as usize) % dev.qsize;
        // used ring entry: id u32, len u32 at used+4+slot*8
        let id = unsafe { read_volatile((dev.used + 4 + slot_idx * 8) as *const u32) } as usize;
        if id < dev.qsize {
            let buf = dev.buffers + id * EV_BUF_SIZE;
            let ev_type = unsafe { read_volatile(buf as *const u16) };
            let code = unsafe { read_volatile((buf + 2) as *const u16) };
            let value = unsafe { read_volatile((buf + 4) as *const u32) };
            if mouse {
                gui::on_mouse_event(ev_type, code, value);
            } else {
                kbd_handle_event(ev_type, code, value);
            }
            dev.requeue(id);
        }
        dev.last_used = dev.last_used.wrapping_add(1);
        processed += 1;
        if processed > dev.qsize * 4 {
            break; // safety: never spin forever on a corrupt ring
        }
    }
}
