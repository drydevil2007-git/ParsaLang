//! Intel High Definition Audio (HDA) controller driver (x86_64).
//!
//! Finds the HDA PCI function (class 04:03), brings the controller out
//! of reset, talks to the first codec through the immediate command
//! registers (IC/IR/IRS), discovers the audio function group, an audio
//! output converter (DAC) and an output-capable pin complex, routes the
//! pin to the DAC, unmutes both amplifiers and configures the DAC for
//! stereo S16 44.1 kHz. Playback uses the first output stream
//! descriptor with a one-entry buffer descriptor list pointing at a
//! static PCM buffer (the kernel runs identity-mapped, so virtual
//! addresses are DMA addresses).
//!
//! The boot self-test synthesizes a 440 Hz stereo tone and plays it
//! through the stream; with QEMU's `-audiodev wav` backend the samples
//! land in a WAV file and `hda_test.py` verifies format, level and
//! frequency. On real PCs the controller/codec discovery is generic
//! (BIOS-assigned BAR, codec node walk), not tied to QEMU's topology.

use core::fmt::Write;
use core::sync::atomic::Ordering;

use crate::{inl, outl, kprintln, TICKS};

const PCI_ADDR: u16 = 0xCF8;
const PCI_DATA: u16 = 0xCFC;

// HDA controller registers (offsets from BAR0).
const REG_GCAP: usize = 0x00;
const REG_VMIN: usize = 0x02;
const REG_VMAJ: usize = 0x03;
const REG_GCTL: usize = 0x08;
const REG_STATESTS: usize = 0x0e;
const REG_IC: usize = 0x60;
const REG_IR: usize = 0x64;
const REG_IRS: usize = 0x68;

// Stream descriptors 0..3 are input streams at 0x80..0xff; output
// stream 0 is descriptor 4 at 0x100.
const SD_BASE: usize = 0x100;
const SD_CTL: usize = 0x00;
const SD_LPIB: usize = 0x04;
const SD_CBL: usize = 0x08;
const SD_LVI: usize = 0x0c;
const SD_FORMAT: usize = 0x12;
const SD_BDLPL: usize = 0x18;
const SD_BDLPU: usize = 0x1c;

// HDA codec verbs.
const VERB_PARAMETERS: u32 = 0xf00;
const VERB_GET_CONN_LIST: u32 = 0xf02;
const VERB_SET_STREAM_FORMAT: u32 = 0x200;
const VERB_SET_AMP_GAIN_MUTE: u32 = 0x300;
const VERB_SET_CONNECT_SEL: u32 = 0x701;
const VERB_SET_POWER_STATE: u32 = 0x705;
const VERB_SET_CHANNEL_STREAMID: u32 = 0x706;
const VERB_SET_PIN_WIDGET_CONTROL: u32 = 0x707;
const VERB_SET_EAPD_BTLENABLE: u32 = 0x70c;

const PARAM_NODE_COUNT: u32 = 0x04;
const PARAM_FUNCTION_TYPE: u32 = 0x05;
const PARAM_AUDIO_WIDGET_CAP: u32 = 0x09;
const PARAM_PIN_CAP: u32 = 0x0c;
const PARAM_CONNLIST_LEN: u32 = 0x0e;
const PARAM_AMP_OUT_CAP: u32 = 0x12;

const WIDGET_AUDIO_OUT: u32 = 0;
const WIDGET_PIN: u32 = 4;
const PIN_CAP_OUT: u32 = 1 << 4;
const PIN_CAP_EAPD: u32 = 1 << 16;
const PIN_CTL_OUT_EN: u32 = 0x40;
const PIN_CTL_HP_EN: u32 = 0x80;

// Format: 2 channels, 16-bit, 44.1 kHz base (no multiplier/divider).
const FMT_44100_S16_STEREO: u32 = 0x4011;

const RATE: usize = 44100;
const FRAMES: usize = 22050; // 500 ms
const BYTES: usize = FRAMES * 4;

static SINE: [i16; 64] = [
    0, 1176, 2341, 3483, 4592, 5657, 6667, 7613, 8485, 9276, 9978, 10583, 11087, 11483, 11769,
    11942, 12000, 11942, 11769, 11483, 11087, 10583, 9978, 9276, 8485, 7613, 6667, 5657, 4592,
    3483, 2341, 1176, 0, -1176, -2341, -3483, -4592, -5657, -6667, -7613, -8485, -9276, -9978,
    -10583, -11087, -11483, -11769, -11942, -12000, -11942, -11769, -11483, -11087, -10583, -9978,
    -9276, -8485, -7613, -6667, -5657, -4592, -3483, -2341, -1176,
];

#[repr(align(128))]
struct Samples([u8; BYTES]);
static mut SAMPLES: Samples = Samples([0; BYTES]);

#[repr(align(128))]
struct BdlEntry([u32; 4]);
static mut BDL: BdlEntry = BdlEntry([0; 4]);

fn r8(base: usize, off: usize) -> u8 {
    unsafe { core::ptr::read_volatile((base + off) as *const u8) }
}
fn r16(base: usize, off: usize) -> u16 {
    unsafe { core::ptr::read_volatile((base + off) as *const u16) }
}
fn r32(base: usize, off: usize) -> u32 {
    unsafe { core::ptr::read_volatile((base + off) as *const u32) }
}
fn w16(base: usize, off: usize, v: u16) {
    unsafe { core::ptr::write_volatile((base + off) as *mut u16, v) }
}
fn w32(base: usize, off: usize, v: u32) {
    unsafe { core::ptr::write_volatile((base + off) as *mut u32, v) }
}

fn delay(loops: u32) {
    for _ in 0..loops {
        unsafe { core::arch::asm!("pause", options(nomem, nostack)) };
    }
}

fn pci_read(bus: u32, dev: u32, func: u32, off: u32) -> u32 {
    let addr = 0x8000_0000 | (bus << 16) | (dev << 11) | (func << 8) | (off & 0xFC);
    unsafe {
        outl(PCI_ADDR, addr);
        inl(PCI_DATA)
    }
}

fn pci_write(bus: u32, dev: u32, func: u32, off: u32, val: u32) {
    let addr = 0x8000_0000 | (bus << 16) | (dev << 11) | (func << 8) | (off & 0xFC);
    unsafe {
        outl(PCI_ADDR, addr);
        outl(PCI_DATA, val);
    }
}

/// Find an HDA controller and return (dev, func, BAR0 base). Prefers a
/// chipset HDA function (Intel/AMD PCH) over a GPU's HDMI/DP audio
/// function, which often enumerates first on a desktop but is not wired
/// to the analog jacks.
fn find_hda() -> Option<(u32, u32, usize)> {
    let mut best: Option<(u32, u32, u32, u32, u32)> = None; // score, dev, func, id, class
    for dev in 0..32u32 {
        for func in 0..8u32 {
            let id = pci_read(0, dev, func, 0x00);
            if id == 0xFFFF_FFFF {
                if func == 0 {
                    break;
                }
                continue;
            }
            let class = pci_read(0, dev, func, 0x08);
            let base_class = (class >> 24) & 0xFF;
            let sub_class = (class >> 16) & 0xFF;
            let is_hda = (base_class == 0x04 && sub_class == 0x03)
                || id == 0x2668_8086
                || id == 0x293E_8086;
            if !is_hda {
                continue;
            }
            let vendor = id & 0xffff;
            let score = match vendor {
                0x8086 => 40u32,       // Intel PCH HDA
                0x1022 => 35,          // AMD chipset HDA
                0x1002 | 0x10de => 10, // GPU HDMI/DP audio
                _ => 20,
            };
            let take = match best {
                None => true,
                Some((s, ..)) => score > s,
            };
            if take {
                best = Some((score, dev, func, id, class));
            }
        }
    }
    let (_, dev, func, id, class) = best?;
    let cmd = pci_read(0, dev, func, 0x04);
    pci_write(0, dev, func, 0x04, cmd | 0x6); // memory space + bus master
    let bar0 = pci_read(0, dev, func, 0x10);
    if bar0 & 1 != 0 {
        kprintln!("[hda] pci 00:{:02x}.{} has an I/O BAR0, not supported", dev, func);
        return None;
    }
    let is64 = (bar0 & 0x6) == 0x4;
    let orig_hi = if is64 { pci_read(0, dev, func, 0x14) } else { 0 };
    // Size the BAR.
    pci_write(0, dev, func, 0x10, 0xFFFF_FFFF);
    if is64 {
        pci_write(0, dev, func, 0x14, 0xFFFF_FFFF);
    }
    let mask_lo = pci_read(0, dev, func, 0x10);
    let mask_hi = if is64 { pci_read(0, dev, func, 0x14) } else { 0 };
    pci_write(0, dev, func, 0x10, bar0);
    if is64 {
        pci_write(0, dev, func, 0x14, orig_hi);
    }
    let mask = ((mask_hi as u64) << 32) | ((mask_lo & !0xF) as u64);
    let mut size = (!mask).wrapping_add(1);
    if size == 0 || size > 0x1000_0000 {
        size = 0x4000;
    }
    let size = size as usize;
    let mut addr = ((orig_hi as u64) << 32) | (bar0 & !0xF) as u64;
    let fw_ok = addr >= 0x1000 && (addr & (size as u64 - 1)) == 0;
    let mut assigned = false;
    if fw_ok && crate::map_mmio_2m(addr, size as u64) {
        assigned = true;
    }
    if !assigned {
        let align = size.max(0x4000);
        addr = (0xFEBC_0000u64 + align as u64 - 1) & !(align as u64 - 1);
        if addr + size as u64 > 0x1_0000_0000 {
            kprintln!("[hda] cannot assign BAR0 below 4 GiB (size {:#x})", size);
            return None;
        }
        pci_write(0, dev, func, 0x10, addr as u32);
        if is64 {
            pci_write(0, dev, func, 0x14, (addr >> 32) as u32);
        }
        if !crate::map_mmio_2m(addr, size as u64) {
            kprintln!("[hda] cannot map assigned BAR0 {:#x}", addr);
            return None;
        }
    }
    kprintln!(
        "[hda] pci 00:{:02x}.{} id {:08x} class {:06x}: BAR0 {:#x} size {:#x} {} {:#x}",
        dev,
        func,
        id,
        class >> 8,
        bar0,
        size,
        if assigned { "using firmware BAR" } else { "assigned" },
        addr
    );
    Some((dev, func, addr as usize))
}

struct Codec {
    base: usize,
    cad: u32,
}

impl Codec {
    /// Send one immediate codec command (12/8 or 4/16 verb) and return
    /// the 32-bit response.
    fn cmd(&self, nid: u32, verb: u32, payload: u32) -> u32 {
        let word = (self.cad << 28) | ((nid & 0x7f) << 20) | ((verb & 0xfff) << 8) | (payload & 0xffff);
        w32(self.base, REG_IC, word);
        w16(self.base, REG_IRS, 1);
        let mut n = 0u32;
        while r16(self.base, REG_IRS) & 2 == 0 {
            n += 1;
            if n > 200_000 {
                break;
            }
            core::hint::spin_loop();
        }
        let resp = r32(self.base, REG_IR);
        w16(self.base, REG_IRS, 2);
        resp
    }
}

fn build_tone(freq: u32) {
    let buf = unsafe { &mut *(&raw mut SAMPLES.0) };
    let step = ((freq as u64) << 32) / RATE as u64;
    let mut phase = 0u64;
    let fade = (RATE / 100) as u64; // 10 ms
    for i in 0..FRAMES {
        let idx = ((phase >> 26) & 63) as usize;
        let mut v = SINE[idx] as i64;
        let edge = (i as u64).min((FRAMES - 1 - i) as u64);
        if edge < fade {
            v = v * edge as i64 / fade as i64;
        }
        let s = (v as i16).to_le_bytes();
        buf[i * 4] = s[0];
        buf[i * 4 + 1] = s[1];
        buf[i * 4 + 2] = s[0];
        buf[i * 4 + 3] = s[1];
        phase = phase.wrapping_add(step);
    }
}

/// Probe for an HDA controller, configure the codec and play a 440 Hz
/// test tone. Returns true when a controller was found and the stream
/// was started.
pub(crate) fn init_and_test() -> bool {
    let (dev, func, base) = match find_hda() {
        Some(v) => v,
        None => {
            kprintln!("[hda] no Intel HDA controller");
            return false;
        }
    };
    let gcap = r16(base, REG_GCAP);
    let vmin = r8(base, REG_VMIN);
    let vmaj = r8(base, REG_VMAJ);
    let oss = (gcap >> 12) & 0xF;
    kprintln!(
        "[hda] Intel HDA at {:#x}: version {}.{}, {} output stream(s), GCAP {:#06x}",
        base,
        vmaj,
        vmin,
        oss,
        gcap
    );
    if oss == 0 {
        kprintln!("[hda] controller reports no output streams");
        return false;
    }

    // Controller reset: GCTL.CRST 0 then 1.
    w32(base, REG_GCTL, 0);
    delay(20_000);
    w32(base, REG_GCTL, 1);
    delay(20_000);
    let statests = r16(base, REG_STATESTS);
    let mut codec = Codec { base, cad: 0 };
    let mut vendor = 0u32;
    let mut best_codec_score = 0u32;
    for i in 0..15u32 {
        if statests != 0 && statests & (1 << i) == 0 {
            continue;
        }
        let c = Codec { base, cad: i };
        let v = c.cmd(0, VERB_PARAMETERS, 0x00);
        if v == 0 {
            continue;
        }
        let ven = v >> 16;
        let score = match ven {
            0x10ec => 3u32,                    // Realtek analog codecs (ALC8xx/ALC2xx)
            0x14f1 | 0x11d4 | 0x8384 => 2,     // Conexant / ADI / SigmaTel
            _ => 1,
        };
        if score > best_codec_score {
            best_codec_score = score;
            vendor = v;
            codec = c;
        }
    }
    if vendor == 0 {
        kprintln!("[hda] no responding codec (STATESTS {:#06x})", statests);
        return false;
    }
    let cad = codec.cad;
    kprintln!(
        "[hda] codec cad {} (STATESTS {:#06x}) vendor {:04x}:{:04x}",
        cad,
        statests,
        vendor >> 16,
        vendor & 0xffff
    );

    // Root node: function groups.
    let nc = codec.cmd(0, VERB_PARAMETERS, PARAM_NODE_COUNT);
    let mut fg_start = (nc >> 16) & 0xff;
    let mut fg_count = nc & 0xff;
    if fg_count == 0 {
        fg_start = 1;
        fg_count = 1;
    }
    let mut afg = fg_start;
    for nid in fg_start..fg_start + fg_count {
        let ft = codec.cmd(nid, VERB_PARAMETERS, PARAM_FUNCTION_TYPE);
        if ft & 0xff == 0x01 {
            afg = nid;
            break;
        }
    }
    let wc = codec.cmd(afg, VERB_PARAMETERS, PARAM_NODE_COUNT);
    let mut w_start = (wc >> 16) & 0xff;
    let mut w_count = wc & 0xff;
    if w_count == 0 {
        w_start = 2;
        w_count = 8;
    }
    kprintln!(
        "[hda] audio function group nid {}: widgets {}..{}",
        afg,
        w_start,
        w_start + w_count - 1
    );

    let mut dac = 0u32;
    let mut pin = 0u32;
    let mut pin_cap = 0u32;
    let mut pin_device = 0u32;
    let mut pin_best = 0u32;
    for nid in w_start..w_start + w_count {
        let cap = codec.cmd(nid, VERB_PARAMETERS, PARAM_AUDIO_WIDGET_CAP);
        let ty = (cap >> 20) & 0xf;
        if ty == WIDGET_AUDIO_OUT && dac == 0 {
            let pcm = codec.cmd(nid, VERB_PARAMETERS, 0x0a);
            if pcm != 0 {
                dac = nid;
            }
        } else if ty == WIDGET_PIN {
            let pc = codec.cmd(nid, VERB_PARAMETERS, PARAM_PIN_CAP);
            if pc & PIN_CAP_OUT != 0 {
                let cfg = codec.cmd(nid, VERB_PARAMETERS, 0x1c);
                let device = (cfg >> 20) & 0xf;
                let score = match device {
                    0 => 4u32, // line out: the rear analog jack on a desktop
                    1 => 3,    // speaker
                    2 => 2,    // headphone out
                    _ => 1,    // SPDIF/HDMI/other digital
                };
                if pin == 0 || score > pin_best {
                    pin = nid;
                    pin_cap = pc;
                    pin_device = device;
                    pin_best = score;
                }
            }
        }
    }
    if dac == 0 || pin == 0 {
        kprintln!("[hda] no output converter/pin found (dac {}, pin {})", dac, pin);
        return false;
    }
    kprintln!(
        "[hda] DAC nid {} (amp out cap {:#x}), pin nid {} (pin cap {:#x})",
        dac,
        codec.cmd(dac, VERB_PARAMETERS, PARAM_AMP_OUT_CAP),
        pin,
        pin_cap
    );

    // Route the pin to the DAC when it has a connection list.
    let conn_len = codec.cmd(pin, VERB_PARAMETERS, PARAM_CONNLIST_LEN) & 0xff;
    if conn_len > 0 {
        for idx in 0..conn_len.min(32) {
            let list = codec.cmd(pin, VERB_GET_CONN_LIST, idx);
            if list & 0xff == dac {
                codec.cmd(pin, VERB_SET_CONNECT_SEL, idx);
                break;
            }
        }
    }

    // Power up, unmute/max gain both amplifiers, enable the pin.
    codec.cmd(dac, VERB_SET_POWER_STATE, 0);
    codec.cmd(pin, VERB_SET_POWER_STATE, 0);
    let dac_amp = codec.cmd(dac, VERB_PARAMETERS, PARAM_AMP_OUT_CAP);
    if dac_amp != 0 {
        let steps = (dac_amp >> 8) & 0x7f;
        let payload = (1 << 15) | (1 << 13) | (1 << 12) | steps;
        codec.cmd(dac, VERB_SET_AMP_GAIN_MUTE, payload);
    }
    let pin_amp = codec.cmd(pin, VERB_PARAMETERS, PARAM_AMP_OUT_CAP);
    if pin_amp != 0 {
        let steps = (pin_amp >> 8) & 0x7f;
        let payload = (1 << 15) | (1 << 13) | (1 << 12) | steps;
        codec.cmd(pin, VERB_SET_AMP_GAIN_MUTE, payload);
    }
    let pin_ctl = if pin_device == 2 { PIN_CTL_OUT_EN | PIN_CTL_HP_EN } else { PIN_CTL_OUT_EN };
    codec.cmd(pin, VERB_SET_PIN_WIDGET_CONTROL, pin_ctl);
    if pin_cap & PIN_CAP_EAPD != 0 {
        codec.cmd(pin, VERB_SET_EAPD_BTLENABLE, 0x2);
    }

    // Converter format + stream tag 1 / channel 0.
    codec.cmd(dac, VERB_SET_STREAM_FORMAT, FMT_44100_S16_STEREO);
    codec.cmd(dac, VERB_SET_CHANNEL_STREAMID, 0x10);

    build_tone(440);
    let bdl_addr = core::ptr::addr_of!(BDL) as u64;
    let buf_addr = unsafe { core::ptr::addr_of!(SAMPLES.0) as u64 };
    unsafe {
        BDL.0[0] = buf_addr as u32;
        BDL.0[1] = (buf_addr >> 32) as u32;
        BDL.0[2] = BYTES as u32;
        BDL.0[3] = 0;
    }

    // Stream descriptor 0: reset, program, start.
    w32(base, SD_BASE + SD_CTL, 1);
    delay(10_000);
    w32(base, SD_BASE + SD_CTL, 1 << 20);
    w32(base, SD_BASE + SD_CBL, BYTES as u32);
    w16(base, SD_BASE + SD_LVI, 0);
    w16(base, SD_BASE + SD_FORMAT, FMT_44100_S16_STEREO as u16);
    w32(base, SD_BASE + SD_BDLPL, bdl_addr as u32);
    w32(base, SD_BASE + SD_BDLPU, (bdl_addr >> 32) as u32);
    w32(base, SD_BASE + SD_CTL, (1 << 20) | 0x02);

    // Wait until the controller has pulled the whole buffer once. The
    // link position wraps to 0 when the single BDL entry completes, so
    // watch for the wrap (or a bounded timeout) and stop right away.
    let deadline = TICKS.load(Ordering::Relaxed) + 100;
    let mut prev = r32(base, SD_BASE + SD_LPIB);
    let mut pos = prev;
    loop {
        let cur = r32(base, SD_BASE + SD_LPIB);
        pos = cur;
        if cur < prev || TICKS.load(Ordering::Relaxed) >= deadline {
            break;
        }
        prev = cur;
        core::hint::spin_loop();
    }
    w32(base, SD_BASE + SD_CTL, 1 << 20);
    w32(base, SD_BASE + SD_CTL, 1);
    delay(10_000);
    kprintln!(
        "[hda] played {} frames ({} bytes, 440 Hz, stereo S16 44100 Hz, 500 ms, LPIB {}, hw {:#x} at 00:{:02x}.{})",
        FRAMES,
        BYTES,
        pos,
        base,
        dev,
        func
    );
    true
}
