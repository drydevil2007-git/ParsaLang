//! Virtio-mmio input devices: keyboard + pointer (tablet/mouse).
//!
//! QEMU virt exposes 32 virtio-mmio transports at 0x0a000000, 0x200
//! apart (INTID = 48 + transport index). Devices are told apart by the
//! virtio-input config-space EV_BITS query, not by command-line order:
//! a device advertising EV_ABS or EV_REL is the pointer, otherwise it
//! is the keyboard.
//!
//! Both the modern (version 2) and legacy (version 1) transports are
//! supported, matching the original milestone-6 keyboard driver. The
//! IRQ handler only drains the virtqueues into a single-producer /
//! single-consumer event ring; decoding and GUI updates run in the
//! main loop, so rendering never happens inside an IRQ.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use super::{frame_alloc, PAGE_SIZE};

pub const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_COUNT: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976; // "virt"
const VIRTIO_DEV_INPUT: u32 = 18;

const VMMIO_MAGIC: usize = 0x00;
const VMMIO_VERSION: usize = 0x04;
const VMMIO_DEVICE_ID: usize = 0x08;
const VMMIO_DEVICE_FEATURES: usize = 0x10;
const VMMIO_DEVICE_FEATURES_SEL: usize = 0x14;
const VMMIO_DRIVER_FEATURES: usize = 0x20;
const VMMIO_DRIVER_FEATURES_SEL: usize = 0x24;
const VMMIO_QUEUE_SEL: usize = 0x30;
const VMMIO_QUEUE_NUM_MAX: usize = 0x34;
const VMMIO_QUEUE_NUM: usize = 0x38;
const VMMIO_QUEUE_READY: usize = 0x44;
const VMMIO_QUEUE_NOTIFY: usize = 0x50;
const VMMIO_INTERRUPT_STATUS: usize = 0x60;
const VMMIO_INTERRUPT_ACK: usize = 0x64;
const VMMIO_STATUS: usize = 0x70;
const VMMIO_QUEUE_DESC_LOW: usize = 0x80;
const VMMIO_QUEUE_DESC_HIGH: usize = 0x84;
const VMMIO_QUEUE_DRIVER_LOW: usize = 0x90;
const VMMIO_QUEUE_DRIVER_HIGH: usize = 0x94;
const VMMIO_QUEUE_DEVICE_LOW: usize = 0xa0;
const VMMIO_QUEUE_DEVICE_HIGH: usize = 0xa4;
const VMMIO_CONFIG: usize = 0x100;

const VIRTIO_STATUS_ACKNOWLEDGE: u32 = 1;
const VIRTIO_STATUS_DRIVER: u32 = 2;
const VIRTIO_STATUS_DRIVER_OK: u32 = 4;
const VIRTIO_STATUS_FEATURES_OK: u32 = 8;

const VQ_SIZE: usize = 64;
const EV_BUF_SIZE: usize = 8; // virtio_input_event {u16 type, u16 code, u32 value}

#[derive(Clone, Copy)]
pub enum InputEvent {
    Key { ev_type: u16, code: u16, value: u32 },
    MouseAbs { axis: u8, value: i32 },
    MouseRel { axis: u8, value: i32 },
    MouseBtn { down: bool },
    MouseSyn,
}

const RING_LEN: usize = 512;
struct RingCell(core::cell::UnsafeCell<InputEvent>);
unsafe impl Sync for RingCell {}
static RING: [RingCell; RING_LEN] =
    [const { RingCell(core::cell::UnsafeCell::new(InputEvent::MouseSyn)) }; RING_LEN];
static RING_HEAD: AtomicU32 = AtomicU32::new(0); // producer (IRQ/poll)
static RING_TAIL: AtomicU32 = AtomicU32::new(0); // consumer (main loop)

fn ring_push(ev: InputEvent) {
    let head = RING_HEAD.load(Ordering::Relaxed);
    let tail = RING_TAIL.load(Ordering::Acquire);
    if head.wrapping_sub(tail) as usize >= RING_LEN {
        return; // drop when full; tests pace events far slower than this
    }
    unsafe {
        *RING[(head as usize) % RING_LEN].0.get() = ev;
    }
    RING_HEAD.store(head.wrapping_add(1), Ordering::Release);
}

pub fn pop_event() -> Option<InputEvent> {
    let tail = RING_TAIL.load(Ordering::Relaxed);
    let head = RING_HEAD.load(Ordering::Acquire);
    if tail == head {
        return None;
    }
    let ev = unsafe { *RING[(tail as usize) % RING_LEN].0.get() };
    RING_TAIL.store(tail.wrapping_add(1), Ordering::Release);
    Some(ev)
}

fn vmmio_read(base: usize, off: usize) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}

fn vmmio_write(base: usize, off: usize, val: u32) {
    unsafe { write_volatile((base + off) as *mut u32, val) }
}

fn cache_clean(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { core::arch::asm!("dc cvac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { core::arch::asm!("dsb sy") };
}

fn cache_clean_invalidate(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { core::arch::asm!("dc civac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { core::arch::asm!("dsb sy") };
}

struct InputDev {
    active: bool,
    is_mouse: bool,
    base: usize,
    intid: u32,
    desc: usize,
    avail: usize,
    used: usize,
    buffers: usize,
    avail_idx: u32,
    last_used: u32,
}

impl InputDev {
    const fn empty() -> Self {
        InputDev {
            active: false,
            is_mouse: false,
            base: 0,
            intid: 0,
            desc: 0,
            avail: 0,
            used: 0,
            buffers: 0,
            avail_idx: 0,
            last_used: 0,
        }
    }

    fn offer_all(&mut self) {
        for i in 0..VQ_SIZE {
            let d = self.desc + i * 16;
            unsafe {
                write_volatile(d as *mut u64, (self.buffers + i * EV_BUF_SIZE) as u64);
                write_volatile((d + 8) as *mut u32, EV_BUF_SIZE as u32);
                write_volatile((d + 12) as *mut u16, 2); // VIRTQ_DESC_F_WRITE
                write_volatile((d + 14) as *mut u16, 0);
                write_volatile((self.avail + 4 + i * 2) as *mut u16, i as u16);
            }
        }
        let idx = self.avail_idx.wrapping_add(VQ_SIZE as u32);
        self.avail_idx = idx;
        unsafe { write_volatile((self.avail + 2) as *mut u16, idx as u16) };
        cache_clean(self.desc, VQ_SIZE * 16);
        cache_clean(self.avail, 4 + VQ_SIZE * 2);
        vmmio_write(self.base, VMMIO_QUEUE_NOTIFY, 0);
    }

    fn requeue(&mut self, id: usize) {
        let idx = self.avail_idx;
        unsafe {
            write_volatile(
                (self.avail + 4 + (idx as usize % VQ_SIZE) * 2) as *mut u16,
                id as u16,
            );
        }
        let next = idx.wrapping_add(1);
        self.avail_idx = next;
        unsafe { write_volatile((self.avail + 2) as *mut u16, next as u16) };
        cache_clean(self.avail, 4 + VQ_SIZE * 2);
        vmmio_write(self.base, VMMIO_QUEUE_NOTIFY, 0);
    }

    fn poll(&mut self) {
        if !self.active {
            return;
        }
        let istatus = vmmio_read(self.base, VMMIO_INTERRUPT_STATUS);
        if istatus != 0 {
            vmmio_write(self.base, VMMIO_INTERRUPT_ACK, istatus);
        }
        cache_clean_invalidate(self.used, PAGE_SIZE);
        cache_clean_invalidate(self.buffers, PAGE_SIZE);
        let used_idx = unsafe { read_volatile((self.used + 2) as *const u16) } as u32;
        let mut last = self.last_used;
        let mut processed = 0usize;
        while last != used_idx {
            let slot = (last as usize) % VQ_SIZE;
            let id = unsafe { read_volatile((self.used + 4 + slot * 8) as *const u32) } as usize;
            if id < VQ_SIZE {
                let buf = self.buffers + id * EV_BUF_SIZE;
                let ev_type = unsafe { read_volatile(buf as *const u16) };
                let code = unsafe { read_volatile((buf + 2) as *const u16) };
                let value = unsafe { read_volatile((buf + 4) as *const u32) };
                if self.is_mouse {
                    dispatch_mouse(ev_type, code, value);
                } else if ev_type == 1 {
                    // EV_KEY only: keyboard drivers do not need SYN/ABS noise.
                    ring_push(InputEvent::Key { ev_type, code, value });
                }
                self.requeue(id);
            }
            last = last.wrapping_add(1);
            processed += 1;
            if processed > VQ_SIZE * 4 {
                break;
            }
        }
        self.last_used = last;
    }
}

fn dispatch_mouse(ev_type: u16, code: u16, value: u32) {
    match ev_type {
        0 => {
            // EV_SYN
            ring_push(InputEvent::MouseSyn);
        }
        2 => {
            // EV_REL
            ring_push(InputEvent::MouseRel { axis: code as u8, value: value as i32 });
        }
        3 => {
            // EV_ABS
            ring_push(InputEvent::MouseAbs { axis: code as u8, value: value as i32 });
        }
        1 => {
            // EV_KEY: BTN_LEFT (0x110), BTN_TOUCH (0x14a), BTN_TOOL_PEN (0x145),
            // BTN_TOOL_FINGER (0x14b). All mean pointer press/release.
            if matches!(code, 0x110 | 0x145 | 0x14a | 0x14b) {
                ring_push(InputEvent::MouseBtn { down: value != 0 });
            }
        }
        _ => {}
    }
}

static mut KBD_DEV: InputDev = InputDev::empty();
static mut MOUSE_DEV: InputDev = InputDev::empty();
static INPUT_READY: AtomicBool = AtomicBool::new(false);
static KBD_INTID_FLAG: AtomicU64 = AtomicU64::new(0);
static MOUSE_INTID_FLAG: AtomicU64 = AtomicU64::new(0);

pub fn kbd_intid() -> u32 {
    KBD_INTID_FLAG.load(Ordering::Relaxed) as u32
}

pub fn mouse_intid() -> u32 {
    MOUSE_INTID_FLAG.load(Ordering::Relaxed) as u32
}

/// True if the virtio-input config space advertises EV_ABS or EV_REL.
fn config_is_pointer(base: usize) -> bool {
    let cfg = base + VMMIO_CONFIG;
    for subsel in [2u8, 3u8] {
        // VIRTIO_INPUT_CFG_EV_BITS = 0x11, subsel = EV_REL(2) / EV_ABS(3).
        unsafe {
            write_volatile((cfg) as *mut u8, 0x11);
            write_volatile((cfg + 1) as *mut u8, subsel);
            let size = read_volatile((cfg + 2) as *const u8);
            if size > 0 {
                return true;
            }
        }
    }
    false
}

/// Scan all virtio-mmio transports and initialise one keyboard and one
/// pointer. Returns the number of devices found.
pub fn init(uart: &mut crate::Uart) -> usize {
    let mut found = 0usize;
    let mut kbd_done = false;
    let mut mouse_done = false;
    for i in 0..VIRTIO_MMIO_COUNT {
        let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
        if vmmio_read(base, VMMIO_MAGIC) != VIRTIO_MAGIC {
            continue;
        }
        if vmmio_read(base, VMMIO_DEVICE_ID) != VIRTIO_DEV_INPUT {
            continue;
        }
        let is_mouse = config_is_pointer(base);
        if is_mouse && mouse_done {
            continue;
        }
        if !is_mouse && kbd_done {
            continue;
        }
        let version = vmmio_read(base, VMMIO_VERSION);
        // Reset, then ACKNOWLEDGE | DRIVER.
        vmmio_write(base, VMMIO_STATUS, 0);
        vmmio_write(
            base,
            VMMIO_STATUS,
            VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER,
        );
        let (desc, avail, used, buffers, qnum);
        if version == 2 {
            vmmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 1);
            let feat_hi = vmmio_read(base, VMMIO_DEVICE_FEATURES);
            vmmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 0);
            vmmio_write(base, VMMIO_DRIVER_FEATURES, 0);
            vmmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 1);
            vmmio_write(base, VMMIO_DRIVER_FEATURES, feat_hi & 1); // VIRTIO_F_VERSION_1
            vmmio_write(
                base,
                VMMIO_STATUS,
                VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_FEATURES_OK,
            );
            if vmmio_read(base, VMMIO_STATUS) & VIRTIO_STATUS_FEATURES_OK == 0 {
                let _ = core::fmt::Write::write_fmt(
                    uart,
                    format_args!("  input: FEATURES_OK rejected at {:#x}\n", base),
                );
                continue;
            }
            vmmio_write(base, VMMIO_QUEUE_SEL, 0);
            let num_max = vmmio_read(base, VMMIO_QUEUE_NUM_MAX);
            if num_max == 0 {
                continue;
            }
            qnum = core::cmp::min(VQ_SIZE as u32, num_max);
            vmmio_write(base, VMMIO_QUEUE_NUM, qnum);
            desc = match frame_alloc() { Some(p) => p, None => continue };
            avail = match frame_alloc() { Some(p) => p, None => continue };
            used = match frame_alloc() { Some(p) => p, None => continue };
            buffers = match frame_alloc() { Some(p) => p, None => continue };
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
        } else if version == 1 {
            const VMMIO_GUEST_PAGE_SIZE: usize = 0x28;
            const VMMIO_QUEUE_ALIGN: usize = 0x3c;
            const VMMIO_QUEUE_PFN: usize = 0x40;
            vmmio_write(base, VMMIO_DRIVER_FEATURES, 0);
            vmmio_write(base, VMMIO_GUEST_PAGE_SIZE, PAGE_SIZE as u32);
            vmmio_write(base, VMMIO_QUEUE_SEL, 0);
            let num_max = vmmio_read(base, VMMIO_QUEUE_NUM_MAX);
            if num_max == 0 {
                continue;
            }
            qnum = core::cmp::min(VQ_SIZE as u32, num_max);
            vmmio_write(base, VMMIO_QUEUE_NUM, qnum);
            desc = match frame_alloc() { Some(p) => p, None => continue };
            let second = match frame_alloc() { Some(p) => p, None => continue };
            if second != desc + PAGE_SIZE {
                let _ = core::fmt::Write::write_fmt(
                    uart,
                    format_args!("  input: legacy queue frames not contiguous\n"),
                );
                continue;
            }
            avail = desc + qnum as usize * 16;
            used = second;
            buffers = match frame_alloc() { Some(p) => p, None => continue };
            for page in [desc, second, buffers] {
                unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
            }
            vmmio_write(base, VMMIO_QUEUE_ALIGN, PAGE_SIZE as u32);
            vmmio_write(base, VMMIO_QUEUE_PFN, (desc >> 12) as u32);
        } else {
            let _ = core::fmt::Write::write_fmt(
                uart,
                format_args!("  input: virtio-mmio v{} not supported\n", version),
            );
            continue;
        }

        let dev = InputDev {
            active: true,
            is_mouse,
            base,
            intid: 48 + i as u32,
            desc,
            avail,
            used,
            buffers,
            avail_idx: 0,
            last_used: 0,
        };
        unsafe {
            if is_mouse {
                MOUSE_DEV = dev;
                MOUSE_INTID_FLAG.store(48 + i as u64, Ordering::Relaxed);
            } else {
                KBD_DEV = dev;
                KBD_INTID_FLAG.store(48 + i as u64, Ordering::Relaxed);
            }
        }
        let status = if version == 2 {
            VIRTIO_STATUS_ACKNOWLEDGE
                | VIRTIO_STATUS_DRIVER
                | VIRTIO_STATUS_FEATURES_OK
                | VIRTIO_STATUS_DRIVER_OK
        } else {
            VIRTIO_STATUS_ACKNOWLEDGE | VIRTIO_STATUS_DRIVER | VIRTIO_STATUS_DRIVER_OK
        };
        vmmio_write(base, VMMIO_STATUS, status);
        unsafe {
            if is_mouse {
                (&mut *core::ptr::addr_of_mut!(MOUSE_DEV)).offer_all();
            } else {
                (&mut *core::ptr::addr_of_mut!(KBD_DEV)).offer_all();
            }
        }
        if is_mouse {
            mouse_done = true;
            let _ = core::fmt::Write::write_fmt(
                uart,
                format_args!(
                    "  mouse: virtio-tablet at {:#x} (transport {}, INTID {}, abs 0..32767)\n",
                    base, i, 48 + i
                ),
            );
        } else {
            kbd_done = true;
            let _ = core::fmt::Write::write_fmt(
                uart,
                format_args!(
                    "  keyboard: virtio-keyboard at {:#x} (transport {}, INTID {}, queue {})\n",
                    base, i, 48 + i, qnum
                ),
            );
        }
        found += 1;
        if kbd_done && mouse_done {
            break;
        }
    }
    if !kbd_done {
        let _ = core::fmt::Write::write_fmt(
            uart,
            format_args!("  keyboard: no virtio-input keyboard device found\n"),
        );
    }
    if !mouse_done {
        let _ = core::fmt::Write::write_fmt(
            uart,
            format_args!("  mouse: no virtio-tablet/mouse device found\n"),
        );
    }
    INPUT_READY.store(true, Ordering::Relaxed);
    found
}

/// Drain both virtqueues (IRQ fast path + safety poll in main loop).
pub fn poll_all() {
    if !INPUT_READY.load(Ordering::Relaxed) {
        return;
    }
    unsafe {
        (&mut *core::ptr::addr_of_mut!(KBD_DEV)).poll();
        (&mut *core::ptr::addr_of_mut!(MOUSE_DEV)).poll();
    }
}
