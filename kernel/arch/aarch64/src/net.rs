//! Milestone 28: virtio-net-mmio driver + polled IPv4 stack.
//!
//! A synchronous, polled virtio-net driver for QEMU virt
//! (`-netdev user,id=n0 -device virtio-net-device,netdev=n0`),
//! modeled on `blk.rs`: modern (v2) and legacy (v1) virtio-mmio
//! transports, RX and TX virtqueues, MAC read from config space.
//! No interrupts are used — the shell runs with IRQs masked and the
//! stack polls the used rings inside bounded `cntvct_el0` deadlines.
//!
//! On top sits a small IPv4 stack: static configuration
//! (10.0.2.15/24, gateway 10.0.2.2, DNS 10.0.2.3 — QEMU user
//! networking defaults), ARP cache/resolution, ICMP echo (ping),
//! UDP + DNS A-record lookup, and a single-connection TCP client
//! (active open, in-order receive with duplicate-ACK handling,
//! graceful FIN close) that carries HTTP/1.0 GET. Protocol
//! encode/decode lives in `netstack.rs` (host-tested); this module
//! owns the device and the connection state machines.

use crate::netstack::*;
use crate::{cache_clean, cache_clean_invalidate, frame_alloc, PAGE_SIZE, Uart};

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, Ordering};

const VIRTIO_MMIO_BASE: usize = 0x0a00_0000;
const VIRTIO_MMIO_STRIDE: usize = 0x200;
const VIRTIO_MMIO_COUNT: usize = 32;
const VIRTIO_MAGIC: u32 = 0x7472_6976;
const VIRTIO_DEV_NET: u32 = 1;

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

const VIRTIO_NET_F_MAC: u32 = 1 << 5;
const VIRTIO_F_VERSION_1_HI: u32 = 1;

const DESC_F_WRITE: u16 = 2;

const RXQ: usize = 16;
const TXQ: usize = 16;
const BUF_SIZE: usize = 2048;

pub(crate) const DEFAULT_IP: [u8; 4] = [10, 0, 2, 15];
pub(crate) const DEFAULT_GATEWAY: [u8; 4] = [10, 0, 2, 2];
pub(crate) const DEFAULT_DNS: [u8; 4] = [10, 0, 2, 3];
pub(crate) const DEFAULT_PREFIX: u8 = 24;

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

    fn used_idx(&self) -> u16 {
        cache_clean_invalidate(self.used, 4 + self.num as usize * 8);
        unsafe { read_volatile((self.used + 2) as *const u16) }
    }

    fn used_entry(&self, slot: usize) -> (u32, u32) {
        unsafe {
            let id = read_volatile((self.used + 4 + slot * 8) as *const u32);
            let len = read_volatile((self.used + 4 + slot * 8 + 4) as *const u32);
            (id, len)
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

struct NetDev {
    ready: bool,
    base: usize,
    version: u32,
    hdr_len: usize,
    mac: [u8; 6],
    rx: Queue,
    tx: Queue,
    rx_bufs: [usize; RXQ],
    tx_buf: usize,
}

impl NetDev {
    const fn empty() -> Self {
        NetDev {
            ready: false,
            base: 0,
            version: 0,
            hdr_len: 0,
            mac: [0; 6],
            rx: Queue::EMPTY,
            tx: Queue::EMPTY,
            rx_bufs: [0; RXQ],
            tx_buf: 0,
        }
    }

    fn init(&mut self, uart: &mut Uart) -> bool {
        for i in 0..VIRTIO_MMIO_COUNT {
            let base = VIRTIO_MMIO_BASE + i * VIRTIO_MMIO_STRIDE;
            if mmio_read(base, VMMIO_MAGIC) != VIRTIO_MAGIC {
                continue;
            }
            if mmio_read(base, VMMIO_DEVICE_ID) != VIRTIO_DEV_NET {
                continue;
            }
            let version = mmio_read(base, VMMIO_VERSION);
            mmio_write(base, VMMIO_STATUS, 0);
            mmio_write(base, VMMIO_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
            if version == 2 {
                mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 0);
                let feat_lo = mmio_read(base, VMMIO_DEVICE_FEATURES);
                mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 1);
                let feat_hi = mmio_read(base, VMMIO_DEVICE_FEATURES);
                mmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 0);
                mmio_write(base, VMMIO_DRIVER_FEATURES, feat_lo & VIRTIO_NET_F_MAC);
                mmio_write(base, VMMIO_DRIVER_FEATURES_SEL, 1);
                mmio_write(base, VMMIO_DRIVER_FEATURES, feat_hi & VIRTIO_F_VERSION_1_HI);
                mmio_write(
                    base,
                    VMMIO_STATUS,
                    STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
                );
                if mmio_read(base, VMMIO_STATUS) & STATUS_FEATURES_OK == 0 {
                    let _ = writeln!(uart, "  net: FEATURES_OK rejected at {:#x}", base);
                    continue;
                }
            } else if version == 1 {
                mmio_write(base, VMMIO_DEVICE_FEATURES_SEL, 0);
                let feat_lo = mmio_read(base, VMMIO_DEVICE_FEATURES);
                mmio_write(base, VMMIO_DRIVER_FEATURES, feat_lo & VIRTIO_NET_F_MAC);
                mmio_write(base, VMMIO_GUEST_PAGE_SIZE, PAGE_SIZE as u32);
            } else {
                let _ = writeln!(uart, "  net: virtio-mmio v{} not supported", version);
                continue;
            }
            let Some(mut rx) = setup_queue(base, 0, RXQ as u16, version) else {
                let _ = writeln!(uart, "  net: rx queue setup failed at {:#x}", base);
                continue;
            };
            let Some(tx) = setup_queue(base, 1, TXQ as u16, version) else {
                let _ = writeln!(uart, "  net: tx queue setup failed at {:#x}", base);
                continue;
            };
            let lo = mmio_read(base, VMMIO_CONFIG);
            let hi = mmio_read(base, VMMIO_CONFIG + 4);
            let mut mac = [
                (lo & 0xFF) as u8,
                ((lo >> 8) & 0xFF) as u8,
                ((lo >> 16) & 0xFF) as u8,
                ((lo >> 24) & 0xFF) as u8,
                (hi & 0xFF) as u8,
                ((hi >> 8) & 0xFF) as u8,
            ];
            if mac == [0; 6] {
                mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
            }
            let status = if version == 2 {
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK
            } else {
                STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK
            };
            mmio_write(base, VMMIO_STATUS, status);
            if mmio_read(base, VMMIO_STATUS) & STATUS_FAILED != 0 {
                let _ = writeln!(uart, "  net: device reported FAILED at {:#x}", base);
                continue;
            }
            // Prefill the receive queue: one 2 KiB frame per descriptor.
            let mut rx_bufs = [0usize; RXQ];
            let mut prefilled = true;
            for i in 0..rx.num as usize {
                let Some(p) = frame_alloc() else {
                    prefilled = false;
                    break;
                };
                unsafe { core::ptr::write_bytes(p as *mut u8, 0, BUF_SIZE) };
                cache_clean(p, BUF_SIZE);
                rx_bufs[i] = p;
                rx.set_desc(i, p, BUF_SIZE as u32, DESC_F_WRITE, 0);
            }
            if !prefilled {
                let _ = writeln!(uart, "  net: out of frames for rx buffers");
                continue;
            }
            let Some(tx_buf) = frame_alloc() else {
                let _ = writeln!(uart, "  net: out of frames for tx buffer");
                continue;
            };
            unsafe { core::ptr::write_bytes(tx_buf as *mut u8, 0, BUF_SIZE) };
            cache_clean(rx.desc, rx.num as usize * 16);
            for i in 0..rx.num {
                rx.push_avail(i);
            }
            unsafe { core::arch::asm!("dsb sy") };
            mmio_write(base, VMMIO_QUEUE_NOTIFY, 0);
            *self = NetDev {
                ready: true,
                base,
                version,
                hdr_len: if version == 2 { 12 } else { 10 },
                mac,
                rx,
                tx,
                rx_bufs,
                tx_buf,
            };
            let _ = writeln!(
                uart,
                "  net: virtio-net at {:#x} (transport {}, {}, mac {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, ip {}/{} gw {} dns {})",
                base,
                i,
                if version == 2 { "modern" } else { "legacy" },
                mac[0], mac[1], mac[2], mac[3], mac[4], mac[5],
                format_ipv4(DEFAULT_IP), DEFAULT_PREFIX, format_ipv4(DEFAULT_GATEWAY), format_ipv4(DEFAULT_DNS)
            );
            return true;
        }
        let _ = writeln!(
            uart,
            "  net: no virtio-net device found (run QEMU with -netdev user,id=n0 -device virtio-net-device,netdev=n0)"
        );
        false
    }

    fn tx_frame(&mut self, frame: &[u8]) -> Result<(), &'static str> {
        if !self.ready {
            return Err("no network device");
        }
        let total = self.hdr_len + frame.len();
        if total > BUF_SIZE {
            return Err("frame too large");
        }
        unsafe {
            core::ptr::write_bytes(self.tx_buf as *mut u8, 0, self.hdr_len);
            core::ptr::copy_nonoverlapping(
                frame.as_ptr(),
                (self.tx_buf + self.hdr_len) as *mut u8,
                frame.len(),
            );
        }
        self.tx.set_desc(0, self.tx_buf, total as u32, 0, 0);
        cache_clean(self.tx_buf, total);
        cache_clean(self.tx.desc, self.tx.num as usize * 16);
        self.tx.push_avail(0);
        unsafe { core::arch::asm!("dsb sy") };
        mmio_write(self.base, VMMIO_QUEUE_NOTIFY, 1);
        let mut spins: u64 = 0;
        loop {
            let u = self.tx.used_idx();
            if u != self.tx.last_used {
                self.tx.last_used = u;
                break;
            }
            spins += 1;
            if spins > 50_000_000 {
                return Err("virtio-net tx timeout");
            }
            core::hint::spin_loop();
        }
        let istatus = mmio_read(self.base, VMMIO_INTERRUPT_STATUS);
        if istatus != 0 {
            mmio_write(self.base, VMMIO_INTERRUPT_ACK, istatus);
        }
        Ok(())
    }

    fn rx_frame(&mut self) -> Option<Vec<u8>> {
        if !self.ready {
            return None;
        }
        let u = self.rx.used_idx();
        if u == self.rx.last_used {
            return None;
        }
        let slot = (self.rx.last_used as usize) % (self.rx.num as usize);
        let (id, len) = self.rx.used_entry(slot);
        self.rx.last_used = self.rx.last_used.wrapping_add(1);
        let idx = id as usize;
        if idx >= self.rx.num as usize || (len as usize) <= self.hdr_len {
            return None;
        }
        let buf = self.rx_bufs[idx];
        let plen = (len as usize).min(BUF_SIZE);
        cache_clean_invalidate(buf, plen);
        let payload = unsafe {
            core::slice::from_raw_parts((buf + self.hdr_len) as *const u8, plen - self.hdr_len)
        };
        let frame = payload.to_vec();
        // Return the descriptor to the device.
        self.rx.push_avail(id as u16);
        unsafe { core::arch::asm!("dsb sy") };
        mmio_write(self.base, VMMIO_QUEUE_NOTIFY, 0);
        let istatus = mmio_read(self.base, VMMIO_INTERRUPT_STATUS);
        if istatus != 0 {
            mmio_write(self.base, VMMIO_INTERRUPT_ACK, istatus);
        }
        Some(frame)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TcpState {
    SynSent,
    Established,
    FinWait,
    Reset,
}

struct TcpConn {
    remote_ip: [u8; 4],
    remote_port: u16,
    local_port: u16,
    state: TcpState,
    seq: u32,
    ack: u32,
    rx: Vec<u8>,
    peer_fin: bool,
}

pub(crate) struct LeaseInfo {
    pub ip: [u8; 4],
    pub prefix: u8,
    pub gateway: [u8; 4],
    pub dns: [u8; 4],
    pub lease_secs: u32,
}

struct NetState {
    dev: NetDev,
    arp: Vec<([u8; 4], [u8; 6])>,
    ip: [u8; 4],
    gateway: [u8; 4],
    dns: [u8; 4],
    prefix: u8,
    lease_secs: u32,
    ip_id: u16,
    dns_pending: Option<(u16, u16)>,
    dns_result: Option<Result<[u8; 4], &'static str>>,
    ping_pending: Option<(u16, u16)>,
    ping_result: Option<Vec<u8>>,
    dhcp_pending: Option<u32>,
    dhcp_result: Option<Result<DhcpReply, &'static str>>,
    tcp: Vec<TcpConn>,
    rx_packets: u64,
    tx_packets: u64,
}

impl NetState {
    const fn empty() -> Self {
        NetState {
            dev: NetDev::empty(),
            arp: Vec::new(),
            ip: DEFAULT_IP,
            gateway: DEFAULT_GATEWAY,
            dns: DEFAULT_DNS,
            prefix: DEFAULT_PREFIX,
            lease_secs: 0,
            ip_id: 1,
            dns_pending: None,
            dns_result: None,
            ping_pending: None,
            ping_result: None,
            dhcp_pending: None,
            dhcp_result: None,
            tcp: Vec::new(),
            rx_packets: 0,
            tx_packets: 0,
        }
    }

    fn next_ip_id(&mut self) -> u16 {
        self.ip_id = self.ip_id.wrapping_add(1);
        self.ip_id
    }

    fn arp_lookup(&self, ip: [u8; 4]) -> Option<[u8; 6]> {
        self.arp.iter().find(|(i, _)| *i == ip).map(|(_, m)| *m)
    }

    fn arp_learn(&mut self, ip: [u8; 4], mac: [u8; 6]) {
        if ip == [0, 0, 0, 0] || mac == [0; 6] {
            return;
        }
        if let Some(e) = self.arp.iter_mut().find(|(i, _)| *i == ip) {
            e.1 = mac;
        } else {
            if self.arp.len() >= 16 {
                self.arp.remove(0);
            }
            self.arp.push((ip, mac));
        }
    }
}

static mut NET: Option<NetState> = None;
static NET_READY: AtomicBool = AtomicBool::new(false);

fn state() -> &'static mut NetState {
    unsafe { (&mut *(&raw mut NET)).get_or_insert_with(NetState::empty) }
}

pub(crate) fn ready() -> bool {
    NET_READY.load(Ordering::Relaxed)
}

/// Initialise the first virtio-net device found on the virtio-mmio bus.
pub(crate) fn init(uart: &mut Uart) -> bool {
    let ns = state();
    if ns.dev.init(uart) {
        NET_READY.store(true, Ordering::Relaxed);
        true
    } else {
        false
    }
}

pub(crate) fn mac_string() -> String {
    let m = state().dev.mac;
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

pub(crate) fn ip_string() -> String {
    let ns = state();
    format!("{}/{}", format_ipv4(ns.ip), ns.prefix)
}

pub(crate) fn gateway_string() -> String {
    format_ipv4(state().gateway)
}

pub(crate) fn dns_string() -> String {
    format_ipv4(state().dns)
}

pub(crate) fn lease_secs() -> u32 {
    state().lease_secs
}

pub(crate) fn tcp_connections() -> usize {
    state().tcp.len()
}

pub(crate) fn device_string() -> String {
    let d = &state().dev;
    if d.ready {
        format!(
            "virtio-net at {:#x} ({})",
            d.base,
            if d.version == 2 { "modern" } else { "legacy" }
        )
    } else {
        String::from("none")
    }
}

pub(crate) fn rx_packets() -> u64 {
    state().rx_packets
}

pub(crate) fn tx_packets() -> u64 {
    state().tx_packets
}

// ---------------------------------------------------------------------
// Frame processing

fn send_tcp(
    ns: &mut NetState,
    remote_ip: [u8; 4],
    remote_port: u16,
    local_port: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    payload: &[u8],
) {
    let Some(mac) = ns.arp_lookup(remote_ip) else {
        return;
    };
    let seg = build_tcp(
        ns.ip,
        remote_ip,
        local_port,
        remote_port,
        seq,
        ack,
        flags,
        64240,
        payload,
    );
    let id = ns.next_ip_id();
    let pkt = build_ipv4(ns.ip, remote_ip, IP_PROTO_TCP, &seg, id);
    let frame = build_eth(mac, ns.dev.mac, ETH_IPV4, &pkt);
    if ns.dev.tx_frame(&frame).is_ok() {
        ns.tx_packets += 1;
    }
}

fn send_udp(
    ns: &mut NetState,
    dst_ip: [u8; 4],
    sport: u16,
    dport: u16,
    payload: &[u8],
) -> Result<(), &'static str> {
    let mac = ns
        .arp_lookup(dst_ip)
        .ok_or("no ARP entry for destination")?;
    let seg = build_udp(ns.ip, dst_ip, sport, dport, payload);
    let id = ns.next_ip_id();
    let pkt = build_ipv4(ns.ip, dst_ip, IP_PROTO_UDP, &seg, id);
    let frame = build_eth(mac, ns.dev.mac, ETH_IPV4, &pkt);
    ns.dev.tx_frame(&frame)?;
    ns.tx_packets += 1;
    Ok(())
}

fn handle_icmp(ns: &mut NetState, ip: &Ipv4Packet) {
    let Some(icmp) = parse_icmp(ip.payload) else {
        return;
    };
    if icmp.icmp_type == 8 {
        if let Some(mac) = ns.arp_lookup(ip.src) {
            let reply_icmp = build_icmp_echo(0, icmp.id, icmp.seq, icmp.payload);
            let id = ns.next_ip_id();
            let reply_ip = build_ipv4(ns.ip, ip.src, IP_PROTO_ICMP, &reply_icmp, id);
            let frame = build_eth(mac, ns.dev.mac, ETH_IPV4, &reply_ip);
            if ns.dev.tx_frame(&frame).is_ok() {
                ns.tx_packets += 1;
            }
        }
    } else if icmp.icmp_type == 0 {
        if let Some((id, seq)) = ns.ping_pending {
            if icmp.id == id && icmp.seq == seq {
                ns.ping_result = Some(icmp.payload.to_vec());
                ns.ping_pending = None;
            }
        }
    }
}

fn handle_udp(ns: &mut NetState, ip: &Ipv4Packet) {
    let Some(udp) = parse_udp(ip.payload) else {
        return;
    };
    if udp.dport == 68 && udp.sport == 67 {
        if let Some(xid) = ns.dhcp_pending {
            if let Some(reply) = parse_dhcp_reply(udp.payload) {
                if reply.xid == xid {
                    ns.dhcp_result = Some(Ok(reply));
                    ns.dhcp_pending = None;
                }
            }
        }
        return;
    }
    if let Some((txid, lport)) = ns.dns_pending {
        if udp.dport == lport && udp.sport == 53 && ip.src == ns.dns {
            let res = parse_dns_a_response(udp.payload, txid)
                .and_then(|r| r.ok_or("DNS response has no A record"));
            ns.dns_result = Some(res);
            ns.dns_pending = None;
        }
    }
}

fn handle_tcp(ns: &mut NetState, ip: &Ipv4Packet) {
    let Some(seg) = parse_tcp(ip.payload) else {
        return;
    };
    let Some(ci) = ns.tcp.iter().position(|c| {
        c.local_port == seg.dport && c.remote_port == seg.sport && c.remote_ip == ip.src
    }) else {
        return;
    };
    let (remote_ip, remote_port, local_port) = {
        let c = &ns.tcp[ci];
        (c.remote_ip, c.remote_port, c.local_port)
    };
    let (state, seq, ack, peer_fin) = {
        let c = &ns.tcp[ci];
        (c.state, c.seq, c.ack, c.peer_fin)
    };
    let mut new_state = state;
    let mut new_ack = ack;
    let mut new_peer_fin = peer_fin;
    let mut add: Vec<u8> = Vec::new();
    let mut need_ack = false;
    let mut fin_now = false;
    if seg.flags & TCP_RST != 0 {
        new_state = TcpState::Reset;
        new_peer_fin = true;
    } else {
        match state {
            TcpState::SynSent => {
                if seg.flags & (TCP_SYN | TCP_ACK) == (TCP_SYN | TCP_ACK) && seg.ack == seq {
                    new_ack = seg.seq.wrapping_add(1);
                    new_state = TcpState::Established;
                    need_ack = true;
                }
            }
            TcpState::Established | TcpState::FinWait => {
                let orig_seq = seg.seq;
                let orig_len = seg.payload.len() as u32;
                let orig_end = orig_seq.wrapping_add(orig_len);
                let mut payload = seg.payload;
                if orig_seq < new_ack {
                    let skip = new_ack.wrapping_sub(orig_seq) as usize;
                    payload = if skip >= payload.len() {
                        &[]
                    } else {
                        &payload[skip..]
                    };
                }
                if orig_seq <= new_ack {
                    if !payload.is_empty() {
                        add.extend_from_slice(payload);
                        new_ack = new_ack.wrapping_add(payload.len() as u32);
                        need_ack = true;
                    }
                    if seg.flags & TCP_FIN != 0 && orig_end == new_ack {
                        new_ack = new_ack.wrapping_add(1);
                        new_peer_fin = true;
                        need_ack = true;
                        if state == TcpState::Established {
                            fin_now = true;
                        }
                    }
                } else {
                    // Out-of-order segment: duplicate ACK prompts a retransmit.
                    need_ack = true;
                }
            }
            TcpState::Reset => {}
        }
    }
    let mut new_seq = seq;
    {
        let c = &mut ns.tcp[ci];
        c.state = new_state;
        c.ack = new_ack;
        c.peer_fin = new_peer_fin;
        if !add.is_empty() {
            c.rx.extend_from_slice(&add);
        }
    }
    if need_ack {
        send_tcp(
            ns,
            remote_ip,
            remote_port,
            local_port,
            new_seq,
            new_ack,
            TCP_ACK,
            &[],
        );
    }
    if fin_now {
        send_tcp(
            ns,
            remote_ip,
            remote_port,
            local_port,
            new_seq,
            new_ack,
            TCP_FIN | TCP_ACK,
            &[],
        );
        new_seq = new_seq.wrapping_add(1);
        let c = &mut ns.tcp[ci];
        c.seq = new_seq;
        c.state = TcpState::FinWait;
    }
}

fn handle_frame(ns: &mut NetState, frame: &[u8]) {
    let Some(eth) = parse_eth(frame) else {
        return;
    };
    match eth.ethertype {
        ETH_ARP => {
            let Some(arp) = parse_arp(eth.payload) else {
                return;
            };
            ns.arp_learn(arp.sender_ip, arp.sender_mac);
            if arp.op == 1 && arp.target_ip == ns.ip {
                let reply =
                    build_arp_reply(ns.dev.mac, ns.ip, arp.sender_mac, arp.sender_ip);
                if ns.dev.tx_frame(&reply).is_ok() {
                    ns.tx_packets += 1;
                }
            }
        }
        ETH_IPV4 => {
            let Some(ip) = parse_ipv4_packet(eth.payload) else {
                return;
            };
            let dhcp = ip.proto == IP_PROTO_UDP && ns.dhcp_pending.is_some();
            if ip.dst != ns.ip && ip.dst != [255, 255, 255, 255] && !dhcp {
                return;
            }
            match ip.proto {
                IP_PROTO_ICMP => handle_icmp(ns, &ip),
                IP_PROTO_UDP => handle_udp(ns, &ip),
                IP_PROTO_TCP => handle_tcp(ns, &ip),
                _ => {}
            }
        }
        _ => {}
    }
}

fn poll_once(ns: &mut NetState) -> bool {
    let Some(frame) = ns.dev.rx_frame() else {
        return false;
    };
    ns.rx_packets += 1;
    handle_frame(ns, &frame);
    true
}

/// Drain incoming frames for `ms` milliseconds.
#[allow(dead_code)] // diagnostic helper, used by future background polling
pub(crate) fn poll(ms: u64) {
    if !NET_READY.load(Ordering::Relaxed) {
        return;
    }
    let ns = state();
    let end = now_ms() + ms;
    while now_ms() < end {
        if !poll_once(ns) {
            core::hint::spin_loop();
        }
    }
}

fn arp_resolve(ns: &mut NetState, ip: [u8; 4], deadline: u64) -> Result<[u8; 6], &'static str> {
    if ip == ns.ip {
        return Ok(ns.dev.mac);
    }
    if ip == [255, 255, 255, 255] {
        return Ok(BROADCAST_MAC);
    }
    if let Some(mac) = ns.arp_lookup(ip) {
        return Ok(mac);
    }
    let req = build_arp_request(ns.dev.mac, ns.ip, ip);
    ns.dev.tx_frame(&req)?;
    ns.tx_packets += 1;
    let mut last_resend = now_ms();
    loop {
        while poll_once(ns) {}
        if let Some(mac) = ns.arp_lookup(ip) {
            return Ok(mac);
        }
        let now = now_ms();
        if now >= deadline {
            return Err("ARP timeout");
        }
        if now.saturating_sub(last_resend) >= 400 {
            let _ = ns.dev.tx_frame(&req);
            ns.tx_packets += 1;
            last_resend = now;
        }
        core::hint::spin_loop();
    }
}

/// ICMP echo `ip`; returns the round-trip time in milliseconds.
pub(crate) fn ping(ip: [u8; 4], timeout_ms: u64) -> Result<u64, &'static str> {
    if !NET_READY.load(Ordering::Relaxed) {
        return Err("no network device");
    }
    let ns = state();
    let start = now_ms();
    let deadline = start + timeout_ms;
    let mac = arp_resolve(ns, ip, deadline.min(start + 1000))?;
    let id = 0x5053u16;
    let seq = 1u16;
    ns.ping_pending = Some((id, seq));
    ns.ping_result = None;
    let icmp = build_icmp_echo(8, id, seq, b"ParsaOS ping");
    let ip_id = ns.next_ip_id();
    let pkt = build_ipv4(ns.ip, ip, IP_PROTO_ICMP, &icmp, ip_id);
    let frame = build_eth(mac, ns.dev.mac, ETH_IPV4, &pkt);
    ns.dev.tx_frame(&frame)?;
    ns.tx_packets += 1;
    let sent = now_ms();
    loop {
        while poll_once(ns) {}
        if ns.ping_result.take().is_some() {
            return Ok(now_ms().saturating_sub(sent));
        }
        if now_ms() >= deadline {
            ns.ping_pending = None;
            return Err("ping timeout");
        }
        core::hint::spin_loop();
    }
}

/// Resolve a host name to IPv4: literals pass through, names use an
/// A-record query to the configured DNS server (10.0.2.3).
pub(crate) fn resolve(host: &str, timeout_ms: u64) -> Result<[u8; 4], &'static str> {
    if let Some(ip) = parse_ipv4(host) {
        return Ok(ip);
    }
    if !NET_READY.load(Ordering::Relaxed) {
        return Err("no network device");
    }
    let ns = state();
    let start = now_ms();
    let deadline = start + timeout_ms;
    let dns = ns.dns;
    let _mac = arp_resolve(ns, dns, deadline)?;
    let txid = ns.next_ip_id();
    let lport = 53000 + (txid & 0x0FFF);
    let query = build_dns_query(txid, host)?;
    ns.dns_pending = Some((txid, lport));
    ns.dns_result = None;
    send_udp(ns, dns, lport, 53, &query)?;
    let mut last_resend = now_ms();
    loop {
        while poll_once(ns) {}
        if let Some(res) = ns.dns_result.take() {
            ns.dns_pending = None;
            return res;
        }
        let now = now_ms();
        if now >= deadline {
            ns.dns_pending = None;
            return Err("DNS timeout");
        }
        if now.saturating_sub(last_resend) >= 1000 {
            let _ = send_udp(ns, dns, lport, 53, &query);
            last_resend = now;
        }
        core::hint::spin_loop();
    }
}

fn send_dhcp(ns: &mut NetState, payload: &[u8]) -> Result<(), &'static str> {
    let seg = build_udp([0, 0, 0, 0], [255, 255, 255, 255], 68, 67, payload);
    let id = ns.next_ip_id();
    let pkt = build_ipv4([0, 0, 0, 0], [255, 255, 255, 255], IP_PROTO_UDP, &seg, id);
    let frame = build_eth(BROADCAST_MAC, ns.dev.mac, ETH_IPV4, &pkt);
    ns.dev.tx_frame(&frame)?;
    ns.tx_packets += 1;
    Ok(())
}

fn prefix_from_mask(mask: [u8; 4]) -> u8 {
    let mut bits = 0u8;
    for b in mask {
        bits += b.count_ones() as u8;
    }
    bits
}

/// DHCPv4 DORA: discover, offer, request, ack. Updates the stack's
/// IP/prefix/gateway/DNS configuration on success.
pub(crate) fn dhcp(timeout_ms: u64) -> Result<LeaseInfo, &'static str> {
    if !NET_READY.load(Ordering::Relaxed) {
        return Err("no network device");
    }
    let ns = state();
    let deadline = now_ms() + timeout_ms;
    let mac = ns.dev.mac;
    let xid = (now_ms() as u32).wrapping_mul(0x9E37_79B1) ^ 0x5041_5253;
    let discover = build_dhcp_discover(xid, mac);
    ns.dhcp_pending = Some(xid);
    ns.dhcp_result = None;
    send_dhcp(ns, &discover)?;
    let mut last = now_ms();
    let offer = loop {
        while poll_once(ns) {}
        if let Some(res) = ns.dhcp_result.take() {
            break res?;
        }
        let now = now_ms();
        if now >= deadline {
            ns.dhcp_pending = None;
            return Err("DHCP discover timeout");
        }
        if now.saturating_sub(last) >= 1000 {
            let _ = send_dhcp(ns, &discover);
            last = now;
        }
        core::hint::spin_loop();
    };
    if offer.msg_type != DHCP_OFFER {
        return Err("DHCP server did not offer an address");
    }
    let offered = offer.yiaddr;
    let server = offer.server.unwrap_or(offer.router.unwrap_or([10, 0, 2, 2]));
    let request = build_dhcp_request(xid, mac, offered, server);
    ns.dhcp_pending = Some(xid);
    ns.dhcp_result = None;
    send_dhcp(ns, &request)?;
    last = now_ms();
    let ack = loop {
        while poll_once(ns) {}
        if let Some(res) = ns.dhcp_result.take() {
            break res?;
        }
        let now = now_ms();
        if now >= deadline {
            ns.dhcp_pending = None;
            return Err("DHCP request timeout");
        }
        if now.saturating_sub(last) >= 1000 {
            let _ = send_dhcp(ns, &request);
            last = now;
        }
        core::hint::spin_loop();
    };
    if ack.msg_type == DHCP_NAK {
        return Err("DHCP request rejected (NAK)");
    }
    if ack.msg_type != DHCP_ACK {
        return Err("DHCP server did not acknowledge");
    }
    let ip = if ack.yiaddr != [0; 4] { ack.yiaddr } else { offered };
    ns.ip = ip;
    ns.prefix = prefix_from_mask(ack.subnet.unwrap_or([255, 255, 255, 0]));
    ns.gateway = ack.router.unwrap_or(server);
    ns.dns = ack.dns.unwrap_or(ns.gateway);
    ns.lease_secs = ack.lease.unwrap_or(0);
    Ok(LeaseInfo {
        ip: ns.ip,
        prefix: ns.prefix,
        gateway: ns.gateway,
        dns: ns.dns,
        lease_secs: ns.lease_secs,
    })
}

/// HTTP/1.0 GET over a fresh TCP connection. Returns the parsed URL
/// and the response once the server finishes (FIN) or the body is
/// complete per Content-Length / chunked framing.
pub(crate) fn http_get(
    url_str: &str,
    timeout_ms: u64,
) -> Result<(Url, HttpResponse), &'static str> {
    let url = parse_url(url_str)?;
    if !NET_READY.load(Ordering::Relaxed) {
        return Err("no network device");
    }
    let start = now_ms();
    let deadline = start + timeout_ms;
    let ip = resolve(&url.host, timeout_ms)?;
    let ns = state();
    let mac = arp_resolve(ns, ip, deadline)?;
    let lport = 40000 + ((ns.next_ip_id() as u32 * 7) % 20000) as u16;
    let iss = 0x1000_0000u32
        .wrapping_add((now_ms() as u32).wrapping_mul(64_000))
        .wrapping_add(lport as u32);
    ns.tcp.push(TcpConn {
        remote_ip: ip,
        remote_port: url.port,
        local_port: lport,
        state: TcpState::SynSent,
        seq: iss.wrapping_add(1),
        ack: 0,
        rx: Vec::new(),
        peer_fin: false,
    });
    let syn_seg = build_tcp(ns.ip, ip, lport, url.port, iss, 0, TCP_SYN, 64240, &[]);
    let ip_id = ns.next_ip_id();
    let syn_ip = build_ipv4(ns.ip, ip, IP_PROTO_TCP, &syn_seg, ip_id);
    let syn_frame = build_eth(mac, ns.dev.mac, ETH_IPV4, &syn_ip);
    ns.dev.tx_frame(&syn_frame)?;
    ns.tx_packets += 1;
    let mut last_syn = now_ms();
    loop {
        while poll_once(ns) {}
        let st = ns.tcp.iter().find(|c| c.local_port == lport).map(|c| c.state);
        let Some(st) = st else {
            return Err("TCP connection vanished");
        };
        if st == TcpState::Established {
            break;
        }
        if st == TcpState::Reset {
            ns.tcp.retain(|c| c.local_port != lport);
            return Err("TCP connection reset");
        }
        let now = now_ms();
        if now >= deadline {
            ns.tcp.retain(|c| c.local_port != lport);
            return Err("TCP connect timeout");
        }
        if now.saturating_sub(last_syn) >= 1000 {
            let _ = ns.dev.tx_frame(&syn_frame);
            ns.tx_packets += 1;
            last_syn = now;
        }
        core::hint::spin_loop();
    }
    let host_hdr = if url.port == 80 {
        url.host.clone()
    } else {
        format!("{}:{}", url.host, url.port)
    };
    let req = format!(
        "GET {} HTTP/1.0\r\nHost: {}\r\nUser-Agent: ParsaOS/0.28\r\nAccept: */*\r\nConnection: close\r\n\r\n",
        url.path, host_hdr
    );
    let (seq, ack) = {
        let Some(c) = ns.tcp.iter().find(|c| c.local_port == lport) else {
            return Err("TCP connection vanished");
        };
        (c.seq, c.ack)
    };
    send_tcp(
        ns,
        ip,
        url.port,
        lport,
        seq,
        ack,
        TCP_PSH | TCP_ACK,
        req.as_bytes(),
    );
    if let Some(c) = ns.tcp.iter_mut().find(|c| c.local_port == lport) {
        c.seq = c.seq.wrapping_add(req.len() as u32);
    }
    loop {
        while poll_once(ns) {}
        let Some(c) = ns.tcp.iter().find(|c| c.local_port == lport) else {
            return Err("TCP connection vanished");
        };
        let done = c.peer_fin || http_response_complete(&c.rx);
        let reset = c.state == TcpState::Reset;
        if reset {
            ns.tcp.retain(|c| c.local_port != lport);
            return Err("TCP connection reset");
        }
        if done {
            break;
        }
        if now_ms() >= deadline {
            ns.tcp.retain(|c| c.local_port != lport);
            return Err("HTTP response timeout");
        }
        core::hint::spin_loop();
    }
    let (rx, seq, ack, fin_sent) = {
        let Some(c) = ns.tcp.iter().find(|c| c.local_port == lport) else {
            return Err("TCP connection vanished");
        };
        (c.rx.clone(), c.seq, c.ack, c.state == TcpState::FinWait)
    };
    if !fin_sent {
        send_tcp(ns, ip, url.port, lport, seq, ack, TCP_FIN | TCP_ACK, &[]);
        let end = now_ms() + 120;
        while now_ms() < end {
            if !poll_once(ns) {
                core::hint::spin_loop();
            }
        }
    }
    ns.tcp.retain(|c| c.local_port != lport);
    let resp = parse_http(&rx)?;
    Ok((url, resp))
}

/// `format_ipv4` re-export for the shell.
pub(crate) fn ip_to_string(ip: [u8; 4]) -> String {
    format_ipv4(ip)
}
