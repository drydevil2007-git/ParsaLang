//! Milestone 14: virtio-blk storage driver + ParsaFS snapshot layer.
//!
//! A synchronous, polled virtio-mmio block driver for QEMU virt
//! (`-device virtio-blk-device,drive=hd0 -drive if=none,file=...,if=raw,id=hd0`
//! style). Supports the modern (version 2) and legacy (version 1)
//! transports, 512-byte sector read/write requests, and the optional
//! VIRTIO_BLK_F_FLUSH feature for durability.
//!
//! On top of the block device sits a tiny whole-ramfs snapshot format
//! ("ParsaFS1") so shell files survive QEMU reboots: the `sync` shell
//! command serialises the ramfs (paths + bytes + FNV-1a checksum) into
//! sectors 1..N of the disk, and boot loads a valid snapshot back into
//! ramfs after seeding.

use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::ramfs::Ramfs;
use super::{frame_alloc, PAGE_SIZE, Uart};

const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_COUNT: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_DEV_BLK: u32 = 2;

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
const VMMIO_QUEUE_PFN: usize = 0x40;
const VMMIO_GUEST_PAGE_SIZE: usize = 0x28;
const VMMIO_QUEUE_ALIGN: usize = 0x3c;
const VMMIO_CONFIG: usize = 0x100;

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;

const VIRTIO_BLK_F_RO: u32 = 1 << 5;
const VIRTIO_BLK_F_FLUSH: u32 = 1 << 9;

const BLK_T_IN: u32 = 0;
const BLK_T_OUT: u32 = 1;
const BLK_T_FLUSH: u32 = 4;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

const BQ_SIZE: usize = 16;
const SECTOR: usize = 512;

// Request page layout: header @0, data @512, status @1024.
const REQ_HDR_OFF: usize = 0;
const REQ_DATA_OFF: usize = 512;
const REQ_STATUS_OFF: usize = 1024;

struct BlkDev {
    ready: bool,
    base: usize,
    intid: u32,
    version: u32,
    desc: usize,
    avail: usize,
    used: usize,
    req: usize,
    avail_idx: u32,
    last_used: u32,
    capacity: u64, // 512-byte sectors
    has_flush: bool,
    read_only: bool,
}

impl BlkDev {
    const fn empty() -> Self {
        BlkDev {
            ready: false,
            base: 0,
            intid: 0,
            version: 0,
            desc: 0,
            avail: 0,
            used: 0,
            req: 0,
            avail_idx: 0,
            last_used: 0,
            capacity: 0,
            has_flush: false,
            read_only: false,
        }
    }
}

static mut BLK: BlkDev = BlkDev::empty();
static BLK_READY: AtomicBool = AtomicBool::new(false);
static BLK_CAPACITY: AtomicU64 = AtomicU64::new(0);

fn mmio_read(base: usize, off: usize) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}

fn mmio_write(base: usize, off: usize, val: u32) {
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

pub fn ready() -> bool {
    BLK_READY.load(Ordering::Relaxed)
}

pub fn capacity_sectors() -> u64 {
    BLK_CAPACITY.load(Ordering::Relaxed)
}

pub fn intid() -> u32 {
    unsafe { (*core::ptr::addr_of!(BLK)).intid }
}

/// Scan virtio-mmio transports and initialise the first block device.
pub fn init(uart: &mut Uart) -> bool {
    for i in 0..VIRTIO_MMIO_COUNT {
        let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
        if mmio_read(base, VMMIO_MAGIC) != VIRTIO_MAGIC {
            continue;
        }
        if mmio_read(base, VMMIO_DEVICE_ID) != VIRTIO_DEV_BLK {
            continue;
        }
        let version = mmio_read(base, VMMIO_VERSION);
        mmio_write(base, VMMIO_STATUS, 0);
        mmio_write(base, VMMIO_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

        let mut has_flush = false;
        let mut read_only = false;
        let (desc, avail, used, req, qnum);
        if version == 2 {
            mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 0);
            let feat_lo = mmio_read(base, VMMIO_DEVICE_FEATURES);
            mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 1);
            let feat_hi = mmio_read(base, VMMIO_DEVICE_FEATURES);
            has_flush = feat_lo & VIRTIO_BLK_F_FLUSH != 0;
            read_only = feat_lo & VIRTIO_BLK_F_RO != 0;
            mmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 0);
            mmio_write(base, VMMIO_DRIVER_FEATURES, if has_flush { VIRTIO_BLK_F_FLUSH } else { 0 });
            mmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 1);
            mmio_write(base, VMMIO_DRIVER_FEATURES, feat_hi & 1); // VIRTIO_F_VERSION_1
            mmio_write(
                base,
                VMMIO_STATUS,
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
            );
            if mmio_read(base, VMMIO_STATUS) & STATUS_FEATURES_OK == 0 {
                let _ = writeln!(uart, "  blk: FEATURES_OK rejected at {:#x}", base);
                continue;
            }
            mmio_write(base, VMMIO_QUEUE_SEL, 0);
            let num_max = mmio_read(base, VMMIO_QUEUE_NUM_MAX);
            if num_max == 0 {
                let _ = writeln!(uart, "  blk: request queue unavailable");
                continue;
            }
            qnum = core::cmp::min(BQ_SIZE as u32, num_max);
            mmio_write(base, VMMIO_QUEUE_NUM, qnum);
            desc = match frame_alloc() { Some(p) => p, None => continue };
            avail = match frame_alloc() { Some(p) => p, None => continue };
            used = match frame_alloc() { Some(p) => p, None => continue };
            req = match frame_alloc() { Some(p) => p, None => continue };
            for page in [desc, avail, used, req] {
                unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
            }
            mmio_write(base, VMMIO_QUEUE_DESC_LOW, desc as u32);
            mmio_write(base, VMMIO_QUEUE_DESC_HIGH, (desc >> 32) as u32);
            mmio_write(base, VMMIO_QUEUE_DRIVER_LOW, avail as u32);
            mmio_write(base, VMMIO_QUEUE_DRIVER_HIGH, (avail >> 32) as u32);
            mmio_write(base, VMMIO_QUEUE_DEVICE_LOW, used as u32);
            mmio_write(base, VMMIO_QUEUE_DEVICE_HIGH, (used >> 32) as u32);
            mmio_write(base, VMMIO_QUEUE_READY, 1);
        } else if version == 1 {
            mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 0);
            let feat_lo = mmio_read(base, VMMIO_DEVICE_FEATURES);
            has_flush = feat_lo & VIRTIO_BLK_F_FLUSH != 0;
            read_only = feat_lo & VIRTIO_BLK_F_RO != 0;
            mmio_write(
                base,
                VMMIO_DRIVER_FEATURES,
                if has_flush { VIRTIO_BLK_F_FLUSH } else { 0 },
            );
            mmio_write(base, VMMIO_GUEST_PAGE_SIZE, PAGE_SIZE as u32);
            mmio_write(base, VMMIO_QUEUE_SEL, 0);
            let num_max = mmio_read(base, VMMIO_QUEUE_NUM_MAX);
            if num_max == 0 {
                let _ = writeln!(uart, "  blk: request queue unavailable");
                continue;
            }
            qnum = core::cmp::min(BQ_SIZE as u32, num_max);
            mmio_write(base, VMMIO_QUEUE_NUM, qnum);
            desc = match frame_alloc() { Some(p) => p, None => continue };
            let second = match frame_alloc() { Some(p) => p, None => continue };
            if second != desc + PAGE_SIZE {
                let _ = writeln!(uart, "  blk: legacy queue frames not contiguous");
                continue;
            }
            avail = desc + qnum as usize * 16;
            used = second;
            req = match frame_alloc() { Some(p) => p, None => continue };
            for page in [desc, second, req] {
                unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
            }
            mmio_write(base, VMMIO_QUEUE_ALIGN, PAGE_SIZE as u32);
            mmio_write(base, VMMIO_QUEUE_PFN, (desc >> 12) as u32);
        } else {
            let _ = writeln!(uart, "  blk: virtio-mmio v{} not supported", version);
            continue;
        }

        // Capacity is a little-endian u64 at offset 0 of the device config.
        let cap_lo = mmio_read(base, VMMIO_CONFIG) as u64;
        let cap_hi = mmio_read(base, VMMIO_CONFIG + 4) as u64;
        let capacity = cap_lo | (cap_hi << 32);
        let dev = BlkDev {
            ready: true,
            base,
            intid: 48 + i as u32,
            version,
            desc,
            avail,
            used,
            req,
            avail_idx: 0,
            last_used: 0,
            capacity,
            has_flush,
            read_only,
        };
        unsafe {
            *core::ptr::addr_of_mut!(BLK) = dev;
        }
        let status = if version == 2 {
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK
        } else {
            STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK
        };
        mmio_write(base, VMMIO_STATUS, status);
        BLK_CAPACITY.store(capacity, Ordering::Relaxed);
        BLK_READY.store(true, Ordering::Relaxed);

        let _ = writeln!(
            uart,
            "  blk: virtio-blk at {:#x} (transport {}, INTID {}, {}, {} sectors = {} KiB{}, {})",
            base,
            i,
            48 + i,
            if version == 2 { "modern" } else { "legacy" },
            capacity,
            capacity * 512 / 1024,
            if has_flush { ", flush" } else { "" },
            if read_only { "read-only" } else { "read/write" }
        );

        // Quick read/write/restore self-test on the last sector.
        if capacity >= 2 {
            let lba = capacity - 1;
            let mut orig = [0u8; SECTOR];
            let mut pattern = [0u8; SECTOR];
            let mut got = [0u8; SECTOR];
            for i in 0..SECTOR {
                pattern[i] = if i % 2 == 0 { 0xA5 } else { 0x5A };
            }
            let pass = read_sector(lba, &mut orig).is_ok()
                && (!read_only && write_sector(lba, &pattern).is_ok())
                && read_sector(lba, &mut got).is_ok()
                && got == pattern
                && (!read_only && write_sector(lba, &orig).is_ok());
            let _ = writeln!(
                uart,
                "  blk: sector read/write self-test: {} (lba {})",
                if pass { "PASS" } else { "FAIL" },
                lba
            );
        }
        return true;
    }
    let _ = writeln!(
        uart,
        "  blk: no virtio-blk device found (run QEMU with -device virtio-blk-device)"
    );
    false
}

/// One synchronous request: `data` is Some(sector) for IN/OUT, None for FLUSH.
fn submit(req_type: u32, lba: u64, write_buf: Option<&[u8; SECTOR]>, read_buf: Option<&mut [u8; SECTOR]>) -> Result<(), &'static str> {
    let dev = unsafe { &mut *core::ptr::addr_of_mut!(BLK) };
    if !dev.ready {
        return Err("no block device");
    }
    if req_type != BLK_T_FLUSH && lba >= dev.capacity {
        return Err("sector out of range");
    }
    if (req_type == BLK_T_OUT) && dev.read_only {
        return Err("read-only device");
    }
    let hdr = dev.req + REQ_HDR_OFF;
    let data = dev.req + REQ_DATA_OFF;
    let status = dev.req + REQ_STATUS_OFF;
    // Header: type u32, reserved u32, sector u64 (little-endian).
    unsafe {
        write_volatile(hdr as *mut u32, req_type);
        write_volatile((hdr + 4) as *mut u32, 0);
        write_volatile((hdr + 8) as *mut u64, lba);
        write_volatile(status as *mut u8, 0xFF);
    }
    let has_data = req_type != BLK_T_FLUSH;
    if has_data {
        if let Some(buf) = write_buf {
            unsafe { core::ptr::copy_nonoverlapping(buf.as_ptr(), data as *mut u8, SECTOR) };
        }
        // Descriptor 0: header (device-readable) -> descriptor 1.
        unsafe {
            write_volatile((dev.desc) as *mut u64, hdr as u64);
            write_volatile((dev.desc + 8) as *mut u32, 16);
            write_volatile((dev.desc + 12) as *mut u16, DESC_F_NEXT);
            write_volatile((dev.desc + 14) as *mut u16, 1);
            // Descriptor 1: data (device-readable for OUT, writable for IN) -> 2.
            write_volatile((dev.desc + 16) as *mut u64, data as u64);
            write_volatile((dev.desc + 24) as *mut u32, SECTOR as u32);
            write_volatile(
                (dev.desc + 28) as *mut u16,
                if req_type == BLK_T_IN {
                    DESC_F_WRITE | DESC_F_NEXT
                } else {
                    DESC_F_NEXT
                },
            );
            write_volatile((dev.desc + 30) as *mut u16, 2);
        }
    } else {
        // FLUSH: descriptor 0 (header) -> descriptor 2 (status).
        unsafe {
            write_volatile((dev.desc) as *mut u64, hdr as u64);
            write_volatile((dev.desc + 8) as *mut u32, 16);
            write_volatile((dev.desc + 12) as *mut u16, DESC_F_NEXT);
            write_volatile((dev.desc + 14) as *mut u16, 2);
        }
    }
    // Last descriptor (index 2): status byte, device writes it.
    unsafe {
        write_volatile((dev.desc + 32) as *mut u64, status as u64);
        write_volatile((dev.desc + 40) as *mut u32, 1);
        write_volatile((dev.desc + 44) as *mut u16, DESC_F_WRITE);
        write_volatile((dev.desc + 46) as *mut u16, 0);
    }
    cache_clean(dev.desc, BQ_SIZE * 16);
    cache_clean(dev.req, PAGE_SIZE);
    // Push descriptor head 0 to the avail ring.
    let idx = dev.avail_idx;
    unsafe {
        write_volatile((dev.avail + 4 + (idx as usize % BQ_SIZE) * 2) as *mut u16, 0);
    }
    let next = idx.wrapping_add(1);
    dev.avail_idx = next;
    unsafe { write_volatile((dev.avail + 2) as *mut u16, next as u16) };
    cache_clean(dev.avail, 4 + BQ_SIZE * 2);
    unsafe { core::arch::asm!("dsb sy") };
    mmio_write(dev.base, VMMIO_QUEUE_NOTIFY, 0);

    // Poll the used ring until this request completes.
    let mut spins: u64 = 0;
    let completed = loop {
        cache_clean_invalidate(dev.used, PAGE_SIZE);
        let used_idx = unsafe { read_volatile((dev.used + 2) as *const u16) } as u32;
        if used_idx != dev.last_used {
            dev.last_used = used_idx;
            break true;
        }
        spins += 1;
        if spins > 200_000_000 {
            break false;
        }
        core::hint::spin_loop();
    };
    let istatus = mmio_read(dev.base, VMMIO_INTERRUPT_STATUS);
    if istatus != 0 {
        mmio_write(dev.base, VMMIO_INTERRUPT_ACK, istatus);
    }
    if !completed {
        return Err("virtio-blk request timed out");
    }
    cache_clean_invalidate(dev.req, PAGE_SIZE);
    let st = unsafe { read_volatile(status as *const u8) };
    if st != 0 {
        return Err(if st == 1 { "virtio-blk IO error" } else { "virtio-blk unsupported request" });
    }
    if let Some(buf) = read_buf {
        unsafe { core::ptr::copy_nonoverlapping(data as *const u8, buf.as_mut_ptr(), SECTOR) };
    }
    Ok(())
}

pub fn read_sector(lba: u64, buf: &mut [u8; SECTOR]) -> Result<(), &'static str> {
    submit(BLK_T_IN, lba, None, Some(buf))
}

pub fn write_sector(lba: u64, buf: &[u8; SECTOR]) -> Result<(), &'static str> {
    submit(BLK_T_OUT, lba, Some(buf), None)
}

pub fn flush() -> Result<(), &'static str> {
    let dev = unsafe { &*core::ptr::addr_of!(BLK) };
    if !dev.has_flush {
        return Ok(());
    }
    submit(BLK_T_FLUSH, 0, None, None)
}

// ---------------------------------------------------------------------
// ParsaFS1: whole-ramfs snapshot over sectors.

const PFS_MAGIC: &[u8; 8] = b"PARSAFS1";
const PFS_TOTAL_SECTORS: usize = 128; // 64 KiB snapshot area incl. header
const PFS_MAX_PAYLOAD: usize = (PFS_TOTAL_SECTORS - 1) * SECTOR;

fn fnv1a(data: &[u8]) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in data {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

fn put_u16(buf: &mut [u8], off: usize, v: u16) {
    buf[off..off + 2].copy_from_slice(&v.to_le_bytes());
}

fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

fn get_u16(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

fn get_u32(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

/// Persist the whole ramfs as a ParsaFS1 snapshot. Returns (files, payload_bytes).
pub fn save_ramfs(ramfs: &Ramfs) -> Result<(usize, usize), &'static str> {
    if !ready() {
        return Err("no block device");
    }
    if ramfs.len() > u32::MAX as usize {
        return Err("too many files");
    }
    let mut payload: Vec<u8> = Vec::new();
    let mut count = 0usize;
    for (path, data) in ramfs.iter() {
        if path.len() > u16::MAX as usize {
            return Err("path too long");
        }
        if data.len() > u32::MAX as usize {
            return Err("file too large");
        }
        if payload.len() + 6 + path.len() + data.len() > PFS_MAX_PAYLOAD {
            return Err("ramfs larger than ParsaFS snapshot area");
        }
        payload.extend_from_slice(&(path.len() as u16).to_le_bytes());
        payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
        payload.extend_from_slice(path.as_bytes());
        payload.extend_from_slice(data);
        count += 1;
    }
    let checksum = fnv1a(&payload);
    let mut hdr = [0u8; SECTOR];
    hdr[0..8].copy_from_slice(PFS_MAGIC);
    put_u32(&mut hdr, 8, 1); // version
    put_u32(&mut hdr, 12, count as u32);
    put_u32(&mut hdr, 16, payload.len() as u32);
    put_u32(&mut hdr, 20, checksum);
    write_sector(0, &hdr)?;
    let sectors = (payload.len() + SECTOR - 1) / SECTOR;
    let mut sector_buf = [0u8; SECTOR];
    for s in 0..sectors {
        sector_buf.fill(0);
        let start = s * SECTOR;
        let end = core::cmp::min(start + SECTOR, payload.len());
        sector_buf[..end - start].copy_from_slice(&payload[start..end]);
        write_sector(1 + s as u64, &sector_buf)?;
    }
    flush()?;
    Ok((count, payload.len()))
}

/// Load a ParsaFS1 snapshot into `ramfs` if a valid one exists.
/// Returns (files_loaded, payload_bytes); Err("empty") means no snapshot.
pub fn load_ramfs(ramfs: &mut Ramfs) -> Result<(usize, usize), &'static str> {
    if !ready() {
        return Err("no block device");
    }
    let mut hdr = [0u8; SECTOR];
    read_sector(0, &mut hdr)?;
    if &hdr[0..8] != PFS_MAGIC {
        return Err("empty");
    }
    let version = get_u32(&hdr, 8);
    if version != 1 {
        return Err("unsupported ParsaFS version");
    }
    let count = get_u32(&hdr, 12) as usize;
    let len = get_u32(&hdr, 16) as usize;
    let checksum = get_u32(&hdr, 20);
    if len > PFS_MAX_PAYLOAD {
        return Err("ParsaFS payload too large");
    }
    let sectors = (len + SECTOR - 1) / SECTOR;
    if sectors + 1 > PFS_TOTAL_SECTORS {
        return Err("snapshot exceeds ParsaFS area");
    }
    let mut payload: Vec<u8> = Vec::with_capacity(len);
    let mut sector_buf = [0u8; SECTOR];
    for s in 0..sectors {
        read_sector(1 + s as u64, &mut sector_buf)?;
        let remain = len - payload.len();
        let take = core::cmp::min(remain, SECTOR);
        payload.extend_from_slice(&sector_buf[..take]);
    }
    if fnv1a(&payload) != checksum {
        return Err("ParsaFS checksum mismatch");
    }
    // Parse into a temporary list first so a malformed snapshot does not
    // partially overwrite the seeded ramfs.
    let mut entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(count);
    let mut off = 0usize;
    for _ in 0..count {
        if off + 6 > payload.len() {
            return Err("truncated ParsaFS entry header");
        }
        let path_len = get_u16(&payload, off) as usize;
        let data_len = get_u32(&payload, off + 2) as usize;
        off += 6;
        if off + path_len + data_len > payload.len() {
            return Err("truncated ParsaFS entry data");
        }
        let path = core::str::from_utf8(&payload[off..off + path_len])
            .map_err(|_| "invalid UTF-8 path in ParsaFS")?
            .to_string();
        off += path_len;
        let data = payload[off..off + data_len].to_vec();
        off += data_len;
        entries.push((path, data));
    }
    if entries.len() != count {
        return Err("ParsaFS file count mismatch");
    }
    ramfs.clear();
    for (path, data) in &entries {
        ramfs.put(path, data);
    }
    Ok((count, len))
}
