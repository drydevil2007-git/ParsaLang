//! Milestone 29: virtio-snd driver + PCM playback (QEMU virt).
//!
//! A polled virtio-mmio sound driver (device id 25) using the control
//! virtqueue (queue 0) and the playback tx virtqueue (queue 2):
//! queries `VIRTIO_SND_R_PCM_INFO`, configures the first output stream
//! for stereo S16 44100 Hz (`SET_PARAMS`/`PREPARE`/`START`), submits
//! audio chunks as `virtio_snd_pcm_xfer` chains (header + data +
//! writable status) and stops/releases the stream. With QEMU's
//! `-audiodev wav` backend the played samples land in a WAV file, so
//! the QEMU test verifies real non-silent audio end to end.
//! Tone synthesis lives in `audio.rs` (host-tested).

use crate::audio;
use crate::{cache_clean, cache_clean_invalidate, frame_alloc, kprintln, uart_print_line, PAGE_SIZE, Uart};

use alloc::format;
use alloc::string::String;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_COUNT: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_DEV_SND: u32 = 25;

const VMMIO_MAGIC: usize = 0x00;
const VMMIO_VERSION: usize = 0x04;
const VMMIO_DEVICE_ID: usize = 0x08;
const VMMIO_DEVICE_FEATURES: usize = 0x10;
const VMMIO_DEVICE_FEATURES_SEL: usize = 0x14;
const VMMIO_DRIVER_FEATURES: usize = 0x20;
const VMMIO_DRIVER_FEATURES_SEL: usize = 0x24;
const VMMIO_GUEST_PAGE_SIZE: usize = 0x28;
const VMMIO_QUEUE_SEL: usize = 0x30;
const VMMIO_QUEUE_NUM_MAX: usize = 0x34;
const VMMIO_QUEUE_NUM: usize = 0x38;
const VMMIO_QUEUE_ALIGN: usize = 0x3c;
const VMMIO_QUEUE_PFN: usize = 0x40;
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

const STATUS_ACKNOWLEDGE: u32 = 1;
const STATUS_DRIVER: u32 = 2;
const STATUS_DRIVER_OK: u32 = 4;
const STATUS_FEATURES_OK: u32 = 8;
const STATUS_FAILED: u32 = 128;

const DESC_F_NEXT: u16 = 1;
const DESC_F_WRITE: u16 = 2;

const Q_SIZE: usize = 8;
const CTRL_REQ_OFF: usize = 0;
const CTRL_RESP_OFF: usize = 128;

const SND_R_PCM_INFO: u32 = 0x0100;
const SND_R_PCM_SET_PARAMS: u32 = 0x0101;
const SND_R_PCM_PREPARE: u32 = 0x0102;
const SND_R_PCM_RELEASE: u32 = 0x0103;
const SND_R_PCM_START: u32 = 0x0104;
const SND_R_PCM_STOP: u32 = 0x0105;
const SND_S_OK: u32 = 0x8000;

const FMT_S16: u64 = 1 << 5; // VIRTIO_SND_PCM_FMT_S16
const RATE_44100: u64 = 1 << 6; // VIRTIO_SND_PCM_RATE_44100

fn mmio_read(base: usize, off: usize) -> u32 {
    unsafe { read_volatile((base + off) as *const u32) }
}

fn mmio_write(base: usize, off: usize, val: u32) {
    unsafe { write_volatile((base + off) as *mut u32, val) }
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

fn le32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn put_le32(b: &mut [u8], v: u32) {
    b[..4].copy_from_slice(&v.to_le_bytes());
}

#[derive(Clone, Copy)]
struct Queue {
    desc: usize,
    avail: usize,
    used: usize,
    num: u16,
    avail_idx: u16,
    last_used: u16,
}

impl Queue {
    const EMPTY: Queue = Queue {
        desc: 0,
        avail: 0,
        used: 0,
        num: 0,
        avail_idx: 0,
        last_used: 0,
    };

    fn set_desc(&self, i: usize, addr: usize, len: u32, flags: u16, next: u16) {
        let d = self.desc + i * 16;
        unsafe {
            write_volatile(d as *mut u64, addr as u64);
            write_volatile((d + 8) as *mut u32, len);
            write_volatile((d + 12) as *mut u16, flags);
            write_volatile((d + 14) as *mut u16, next);
        }
    }

    fn push_avail(&mut self, id: u16) {
        let slot = (self.avail_idx as usize) % (self.num as usize);
        unsafe { write_volatile((self.avail + 4 + slot * 2) as *mut u16, id) };
        self.avail_idx = self.avail_idx.wrapping_add(1);
        unsafe { write_volatile((self.avail + 2) as *mut u16, self.avail_idx) };
        cache_clean(self.avail, 4 + self.num as usize * 2);
    }

    fn wait_used(&mut self, deadline: u64) -> Result<(), &'static str> {
        loop {
            cache_clean_invalidate(self.used, 4 + self.num as usize * 8);
            let u = unsafe { read_volatile((self.used + 2) as *const u16) };
            if u != self.last_used {
                self.last_used = u;
                return Ok(());
            }
            if now_ms() >= deadline {
                return Err("virtqueue timeout");
            }
            core::hint::spin_loop();
        }
    }
}

fn setup_queue(base: usize, qsel: u32, num_req: u16, version: u32) -> Option<Queue> {
    mmio_write(base, VMMIO_QUEUE_SEL, qsel);
    let num_max = mmio_read(base, VMMIO_QUEUE_NUM_MAX);
    if num_max == 0 {
        return None;
    }
    let num = core::cmp::min(num_req as u32, num_max) as u16;
    if num < 2 {
        return None;
    }
    mmio_write(base, VMMIO_QUEUE_NUM, num as u32);
    let (desc, avail, used);
    if version == 2 {
        desc = frame_alloc()?;
        avail = frame_alloc()?;
        used = frame_alloc()?;
        for p in [desc, avail, used] {
            unsafe { core::ptr::write_bytes(p as *mut u8, 0, PAGE_SIZE) };
        }
        mmio_write(base, VMMIO_QUEUE_DESC_LOW, desc as u32);
        mmio_write(base, VMMIO_QUEUE_DESC_HIGH, (desc >> 32) as u32);
        mmio_write(base, VMMIO_QUEUE_DRIVER_LOW, avail as u32);
        mmio_write(base, VMMIO_QUEUE_DRIVER_HIGH, (avail >> 32) as u32);
        mmio_write(base, VMMIO_QUEUE_DEVICE_LOW, used as u32);
        mmio_write(base, VMMIO_QUEUE_DEVICE_HIGH, (used >> 32) as u32);
        mmio_write(base, VMMIO_QUEUE_READY, 1);
    } else if version == 1 {
        desc = frame_alloc()?;
        let second = frame_alloc()?;
        if second != desc + PAGE_SIZE {
            return None;
        }
        for p in [desc, second] {
            unsafe { core::ptr::write_bytes(p as *mut u8, 0, PAGE_SIZE) };
        }
        avail = desc + num as usize * 16;
        used = second;
        mmio_write(base, VMMIO_QUEUE_ALIGN, PAGE_SIZE as u32);
        mmio_write(base, VMMIO_QUEUE_PFN, (desc >> 12) as u32);
    } else {
        return None;
    }
    Some(Queue {
        desc,
        avail,
        used,
        num,
        avail_idx: 0,
        last_used: 0,
    })
}

struct SndDev {
    ready: bool,
    base: usize,
    version: u32,
    streams: u32,
    out_stream: Option<u32>,
    ctrl: Queue,
    tx: Queue,
    ctrl_buf: usize, // req @0, resp @128
    tx_hdr: usize,
    tx_data: usize,
    tx_status: usize,
}

impl SndDev {
    const fn empty() -> Self {
        SndDev {
            ready: false,
            base: 0,
            version: 0,
            streams: 0,
            out_stream: None,
            ctrl: Queue::EMPTY,
            tx: Queue::EMPTY,
            ctrl_buf: 0,
            tx_hdr: 0,
            tx_data: 0,
            tx_status: 0,
        }
    }

    fn ack_irq(&self) {
        let istatus = mmio_read(self.base, VMMIO_INTERRUPT_STATUS);
        if istatus != 0 {
            mmio_write(self.base, VMMIO_INTERRUPT_ACK, istatus);
        }
    }

    /// Send one control request; response header at ctrl_buf+CTRL_RESP_OFF.
    fn ctrl_req(&mut self, req: &[u8], resp_len: usize) -> Result<(), &'static str> {
        if req.len() > CTRL_RESP_OFF {
            return Err("control request too large");
        }
        let req_addr = self.ctrl_buf + CTRL_REQ_OFF;
        let resp_addr = self.ctrl_buf + CTRL_RESP_OFF;
        unsafe {
            core::ptr::write_bytes(req_addr as *mut u8, 0, 128);
            core::ptr::write_bytes(resp_addr as *mut u8, 0, 384);
            core::ptr::copy_nonoverlapping(req.as_ptr(), req_addr as *mut u8, req.len());
        }
        self.ctrl.set_desc(0, req_addr, req.len() as u32, DESC_F_NEXT, 1);
        self.ctrl.set_desc(1, resp_addr, resp_len as u32, DESC_F_WRITE, 0);
        cache_clean(self.ctrl_buf, PAGE_SIZE);
        cache_clean(self.ctrl.desc, self.ctrl.num as usize * 16);
        self.ctrl.push_avail(0);
        unsafe { core::arch::asm!("dsb sy") };
        mmio_write(self.base, VMMIO_QUEUE_NOTIFY, 0);
        let deadline = now_ms() + 2000;
        self.ctrl.wait_used(deadline)?;
        self.ack_irq();
        cache_clean_invalidate(self.ctrl_buf, PAGE_SIZE);
        let status = le32(unsafe {
            core::slice::from_raw_parts(resp_addr as *const u8, 4)
        });
        if status != SND_S_OK {
            return Err(if status == 0x8001 {
                "sound: device rejected request (bad msg)"
            } else if status == 0x8002 {
                "sound: request not supported"
            } else if status == 0x8003 {
                "sound: device IO error"
            } else {
                "sound: control request failed"
            });
        }
        Ok(())
    }

    fn ctrl_stream(&mut self, code: u32, stream_id: u32) -> Result<(), &'static str> {
        let mut req = [0u8; 8];
        put_le32(&mut req[0..4], code);
        put_le32(&mut req[4..8], stream_id);
        self.ctrl_req(&req, 4)
    }

    fn tx_chunk(&mut self, stream_id: u32, data: &[u8]) -> Result<(), &'static str> {
        if data.len() > PAGE_SIZE {
            return Err("sound chunk too large");
        }
        unsafe {
            core::ptr::write_bytes(self.tx_hdr as *mut u8, 0, 16);
            core::ptr::write_bytes(self.tx_status as *mut u8, 0, 16);
            core::ptr::copy_nonoverlapping(data.as_ptr(), self.tx_data as *mut u8, data.len());
        }
        put_le32(
            unsafe { core::slice::from_raw_parts_mut(self.tx_hdr as *mut u8, 4) },
            stream_id,
        );
        self.tx.set_desc(0, self.tx_hdr, 4, DESC_F_NEXT, 1);
        self.tx.set_desc(1, self.tx_data, data.len() as u32, DESC_F_NEXT, 2);
        self.tx.set_desc(2, self.tx_status, 8, DESC_F_WRITE, 0);
        cache_clean(self.tx_hdr, 16);
        cache_clean(self.tx_data, data.len());
        cache_clean(self.tx_status, 16);
        cache_clean(self.tx.desc, self.tx.num as usize * 16);
        self.tx.push_avail(0);
        unsafe { core::arch::asm!("dsb sy") };
        mmio_write(self.base, VMMIO_QUEUE_NOTIFY, 2);
        let deadline = now_ms() + 3000;
        self.tx.wait_used(deadline)?;
        self.ack_irq();
        cache_clean_invalidate(self.tx_status, 16);
        let status = le32(unsafe { core::slice::from_raw_parts(self.tx_status as *const u8, 4) });
        if status != SND_S_OK {
            return Err("sound: PCM transfer failed");
        }
        Ok(())
    }

    fn init(&mut self, uart: &mut Uart) -> bool {
        for i in 0..VIRTIO_MMIO_COUNT {
            let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
            if mmio_read(base, VMMIO_MAGIC) != VIRTIO_MAGIC {
                continue;
            }
            if mmio_read(base, VMMIO_DEVICE_ID) != VIRTIO_DEV_SND {
                continue;
            }
            let version = mmio_read(base, VMMIO_VERSION);
            mmio_write(base, VMMIO_STATUS, 0);
            mmio_write(base, VMMIO_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
            if version == 2 {
                mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 0);
                let _feat_lo = mmio_read(base, VMMIO_DEVICE_FEATURES);
                mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 1);
                let feat_hi = mmio_read(base, VMMIO_DEVICE_FEATURES);
                mmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 0);
                mmio_write(base, VMMIO_DRIVER_FEATURES, 0);
                mmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 1);
                mmio_write(base, VMMIO_DRIVER_FEATURES, feat_hi & 1);
                mmio_write(
                    base,
                    VMMIO_STATUS,
                    STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
                );
                if mmio_read(base, VMMIO_STATUS) & STATUS_FEATURES_OK == 0 {
                    let _ = writeln!(uart, "  sound: FEATURES_OK rejected at {:#x}", base);
                    continue;
                }
            } else if version == 1 {
                mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 0);
                let _feat_lo = mmio_read(base, VMMIO_DEVICE_FEATURES);
                mmio_write(base, VMMIO_DRIVER_FEATURES, 0);
                mmio_write(base, VMMIO_GUEST_PAGE_SIZE, PAGE_SIZE as u32);
            } else {
                let _ = writeln!(uart, "  sound: virtio-mmio v{} not supported", version);
                continue;
            }
            let Some(ctrl) = setup_queue(base, 0, Q_SIZE as u16, version) else {
                let _ = writeln!(uart, "  sound: control queue setup failed");
                continue;
            };
            let Some(tx) = setup_queue(base, 2, Q_SIZE as u16, version) else {
                let _ = writeln!(uart, "  sound: tx queue setup failed");
                continue;
            };
            let ctrl_buf = match frame_alloc() {
                Some(p) => p,
                None => continue,
            };
            let tx_hdr = match frame_alloc() {
                Some(p) => p,
                None => continue,
            };
            let tx_data = match frame_alloc() {
                Some(p) => p,
                None => continue,
            };
            let tx_status = match frame_alloc() {
                Some(p) => p,
                None => continue,
            };
            for p in [ctrl_buf, tx_hdr, tx_data, tx_status] {
                unsafe { core::ptr::write_bytes(p as *mut u8, 0, PAGE_SIZE) };
            }
            let streams = mmio_read(base, VMMIO_CONFIG + 4);
            let status = if version == 2 {
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK
            } else {
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK
            };
            mmio_write(base, VMMIO_STATUS, status);
            if mmio_read(base, VMMIO_STATUS) & STATUS_FAILED != 0 {
                let _ = writeln!(uart, "  sound: device reported FAILED at {:#x}", base);
                continue;
            }
            *self = SndDev {
                ready: true,
                base,
                version,
                streams,
                out_stream: None,
                ctrl,
                tx,
                ctrl_buf,
                tx_hdr,
                tx_data,
                tx_status,
            };
            let _ = writeln!(
                uart,
                "  sound: virtio-snd at {:#x} (transport {}, {}, {} stream(s))",
                base,
                i,
                if version == 2 { "modern" } else { "legacy" },
                streams
            );
            // Query PCM stream info and pick the first stereo S16
            // 44100 Hz playback stream.
            let count = streams.min(8);
            if count > 0 {
                let mut req = [0u8; 16];
                put_le32(&mut req[0..4], SND_R_PCM_INFO);
                put_le32(&mut req[4..8], 0);
                put_le32(&mut req[8..12], count);
                put_le32(&mut req[12..16], 32); // sizeof(virtio_snd_pcm_info)
                let resp_len = 4 + 32 * count as usize;
                match self.ctrl_req(&req, resp_len) {
                    Ok(()) => {
                        let resp = unsafe {
                            core::slice::from_raw_parts(
                                (self.ctrl_buf + CTRL_RESP_OFF) as *const u8,
                                resp_len,
                            )
                        };
                        for s in 0..count {
                            let base_off = 4 + 32 * s as usize;
                            let formats = le64(&resp[base_off + 8..base_off + 16]);
                            let rates = le64(&resp[base_off + 16..base_off + 24]);
                            let direction = resp[base_off + 24];
                            let ch_max = resp[base_off + 26];
                            let _ = writeln!(
                                uart,
                                "  sound: stream {}: {}, S16={} 44100={} ch_max={}",
                                s,
                                if direction == 0 { "output" } else { "input" },
                                formats & FMT_S16 != 0,
                                rates & RATE_44100 != 0,
                                ch_max
                            );
                            if self.out_stream.is_none()
                                && direction == 0
                                && formats & FMT_S16 != 0
                                && rates & RATE_44100 != 0
                                && ch_max >= 2
                            {
                                self.out_stream = Some(s);
                            }
                        }
                    }
                    Err(e) => {
                        let _ = writeln!(uart, "  sound: PCM_INFO failed: {}", e);
                    }
                }
            }
            if let Some(s) = self.out_stream {
                let _ = writeln!(
                    uart,
                    "  sound: playback stream {} ready (stereo S16 44100 Hz)",
                    s
                );
            }
            return true;
        }
        let _ = writeln!(
            uart,
            "  sound: no virtio-snd device found (run QEMU with -audiodev wav,id=snd0,path=out.wav -device virtio-sound-device,audiodev=snd0)"
        );
        false
    }
}

static mut SND: SndDev = SndDev::empty();
static SND_READY: AtomicBool = AtomicBool::new(false);

fn dev() -> &'static mut SndDev {
    unsafe { &mut *(&raw mut SND) }
}

pub(crate) fn ready() -> bool {
    SND_READY.load(Ordering::Relaxed)
}

pub(crate) fn init(uart: &mut Uart) -> bool {
    let d = dev();
    if d.init(uart) {
        SND_READY.store(true, Ordering::Relaxed);
        true
    } else {
        false
    }
}

pub(crate) fn summary() -> String {
    let d = dev();
    if !d.ready {
        return String::from("no sound device");
    }
    format!(
        "virtio-snd at {:#x} ({}), {} stream(s), playback stream {}",
        d.base,
        if d.version == 2 { "modern" } else { "legacy" },
        d.streams,
        d.out_stream.map_or(String::from("none"), |s| format!("{}", s))
    )
}

pub(crate) struct PlayStats {
    pub frames: u32,
    pub bytes: usize,
    pub chunks: u32,
    pub freq_hz: u32,
    pub duration_ms: u32,
}

/// Play a sine tone on the first output stream (stereo S16 44100 Hz).
pub(crate) fn play_tone(freq_hz: u32, duration_ms: u32) -> Result<PlayStats, &'static str> {
    if !ready() {
        return Err("no sound device");
    }
    let d = dev();
    let stream = d.out_stream.ok_or("no playback stream")?;
    let mut req = [0u8; 24];
    put_le32(&mut req[0..4], SND_R_PCM_SET_PARAMS);
    put_le32(&mut req[4..8], stream);
    put_le32(&mut req[8..12], 16384); // buffer_bytes
    put_le32(&mut req[12..16], 4096); // period_bytes
    put_le32(&mut req[16..20], 0); // features
    req[20] = 2; // channels
    req[21] = 5; // VIRTIO_SND_PCM_FMT_S16
    req[22] = 6; // VIRTIO_SND_PCM_RATE_44100
    req[23] = 0;
    d.ctrl_req(&req, 4)?;
    d.ctrl_stream(SND_R_PCM_PREPARE, stream)?;
    d.ctrl_stream(SND_R_PCM_START, stream)?;
    let pcm = audio::render_tone(freq_hz, duration_ms);
    let mut chunks = 0u32;
    for chunk in pcm.chunks(4096) {
        d.tx_chunk(stream, chunk)?;
        chunks += 1;
    }
    let stop_res = d.ctrl_stream(SND_R_PCM_STOP, stream);
    let rel_res = d.ctrl_stream(SND_R_PCM_RELEASE, stream);
    stop_res?;
    rel_res?;
    Ok(PlayStats {
        frames: (pcm.len() / audio::BYTES_PER_FRAME) as u32,
        bytes: pcm.len(),
        chunks,
        freq_hz,
        duration_ms,
    })
}
