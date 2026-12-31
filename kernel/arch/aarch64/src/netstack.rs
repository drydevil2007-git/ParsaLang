//! Milestone 28: pure network protocol helpers (no hardware, no
//! globals). Ethernet/ARP/IPv4/ICMP/UDP/DNS/TCP/HTTP/URL encode and
//! decode over byte slices, so the same code runs in the kernel
//! driver (`net.rs`) and in host tests (`tools/test_m28_host.sh`).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const ETH_ARP: u16 = 0x0806;
pub const ETH_IPV4: u16 = 0x0800;
pub const BROADCAST_MAC: [u8; 6] = [0xFF; 6];

pub const IP_PROTO_ICMP: u8 = 1;
pub const IP_PROTO_TCP: u8 = 6;
pub const IP_PROTO_UDP: u8 = 17;

pub const TCP_FIN: u8 = 0x01;
pub const TCP_SYN: u8 = 0x02;
pub const TCP_RST: u8 = 0x04;
pub const TCP_PSH: u8 = 0x08;
pub const TCP_ACK: u8 = 0x10;

pub fn be16(b: &[u8]) -> u16 {
    ((b[0] as u16) << 8) | b[1] as u16
}

pub fn be32(b: &[u8]) -> u32 {
    ((b[0] as u32) << 24) | ((b[1] as u32) << 16) | ((b[2] as u32) << 8) | b[3] as u32
}

pub fn push_be16(out: &mut Vec<u8>, v: u16) {
    out.push((v >> 8) as u8);
    out.push(v as u8);
}

pub fn push_be32(out: &mut Vec<u8>, v: u32) {
    out.push((v >> 24) as u8);
    out.push((v >> 16) as u8);
    out.push((v >> 8) as u8);
    out.push(v as u8);
}

/// One's-complement Internet checksum (RFC 1071). When the checksum
/// field itself is included in `data`, a valid packet yields 0.
pub fn checksum(data: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    let mut i = 0;
    while i + 1 < data.len() {
        sum += ((data[i] as u32) << 8) | data[i + 1] as u32;
        i += 2;
    }
    if i < data.len() {
        sum += (data[i] as u32) << 8;
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

pub fn transport_checksum(src: [u8; 4], dst: [u8; 4], proto: u8, seg: &[u8]) -> u16 {
    let mut buf = Vec::with_capacity(12 + seg.len());
    buf.extend_from_slice(&src);
    buf.extend_from_slice(&dst);
    buf.push(0);
    buf.push(proto);
    push_be16(&mut buf, seg.len() as u16);
    buf.extend_from_slice(seg);
    checksum(&buf)
}

// ---------------------------------------------------------------------
// Ethernet

pub fn build_eth(dst: [u8; 6], src: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + payload.len());
    out.extend_from_slice(&dst);
    out.extend_from_slice(&src);
    push_be16(&mut out, ethertype);
    out.extend_from_slice(payload);
    out
}

pub struct EthFrame<'a> {
    pub dst: [u8; 6],
    pub src: [u8; 6],
    pub ethertype: u16,
    pub payload: &'a [u8],
}

pub fn parse_eth(frame: &[u8]) -> Option<EthFrame<'_>> {
    if frame.len() < 14 {
        return None;
    }
    let mut dst = [0u8; 6];
    let mut src = [0u8; 6];
    dst.copy_from_slice(&frame[0..6]);
    src.copy_from_slice(&frame[6..12]);
    Some(EthFrame {
        dst,
        src,
        ethertype: be16(&frame[12..14]),
        payload: &frame[14..],
    })
}

// ---------------------------------------------------------------------
// ARP

pub struct ArpPacket {
    pub op: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ip: [u8; 4],
}

fn build_arp_frame(
    op: u16,
    eth_dst: [u8; 6],
    sender_mac: [u8; 6],
    sender_ip: [u8; 4],
    target_mac: [u8; 6],
    target_ip: [u8; 4],
) -> Vec<u8> {
    let mut p = Vec::with_capacity(28);
    push_be16(&mut p, 1); // HTYPE ethernet
    push_be16(&mut p, ETH_IPV4); // PTYPE IPv4
    p.push(6); // HLEN
    p.push(4); // PLEN
    push_be16(&mut p, op);
    p.extend_from_slice(&sender_mac);
    p.extend_from_slice(&sender_ip);
    p.extend_from_slice(&target_mac);
    p.extend_from_slice(&target_ip);
    build_eth(eth_dst, sender_mac, ETH_ARP, &p)
}

pub fn build_arp_request(src_mac: [u8; 6], src_ip: [u8; 4], target_ip: [u8; 4]) -> Vec<u8> {
    build_arp_frame(1, BROADCAST_MAC, src_mac, src_ip, [0; 6], target_ip)
}

pub fn build_arp_reply(
    src_mac: [u8; 6],
    src_ip: [u8; 4],
    target_mac: [u8; 6],
    target_ip: [u8; 4],
) -> Vec<u8> {
    build_arp_frame(2, target_mac, src_mac, src_ip, target_mac, target_ip)
}

/// `payload` is the Ethernet payload (starts at the ARP header).
pub fn parse_arp(payload: &[u8]) -> Option<ArpPacket> {
    if payload.len() < 28 {
        return None;
    }
    if be16(&payload[0..2]) != 1 || be16(&payload[2..4]) != ETH_IPV4 {
        return None;
    }
    if payload[4] != 6 || payload[5] != 4 {
        return None;
    }
    let mut sender_mac = [0u8; 6];
    let mut target_mac = [0u8; 6];
    sender_mac.copy_from_slice(&payload[8..14]);
    target_mac.copy_from_slice(&payload[18..24]);
    Some(ArpPacket {
        op: be16(&payload[6..8]),
        sender_mac,
        sender_ip: [payload[14], payload[15], payload[16], payload[17]],
        target_mac,
        target_ip: [payload[24], payload[25], payload[26], payload[27]],
    })
}

// ---------------------------------------------------------------------
// IPv4

pub fn build_ipv4(src: [u8; 4], dst: [u8; 4], proto: u8, payload: &[u8], id: u16) -> Vec<u8> {
    let total = 20 + payload.len();
    let mut out = Vec::with_capacity(total);
    out.push(0x45);
    out.push(0);
    push_be16(&mut out, total as u16);
    push_be16(&mut out, id);
    push_be16(&mut out, 0x4000); // DF
    out.push(64); // TTL
    out.push(proto);
    push_be16(&mut out, 0); // checksum placeholder
    out.extend_from_slice(&src);
    out.extend_from_slice(&dst);
    let c = checksum(&out);
    out[10] = (c >> 8) as u8;
    out[11] = c as u8;
    out.extend_from_slice(payload);
    out
}

pub struct Ipv4Packet<'a> {
    pub src: [u8; 4],
    pub dst: [u8; 4],
    pub proto: u8,
    pub id: u16,
    pub ttl: u8,
    pub payload: &'a [u8],
}

pub fn parse_ipv4_packet(pkt: &[u8]) -> Option<Ipv4Packet<'_>> {
    if pkt.len() < 20 || (pkt[0] >> 4) != 4 {
        return None;
    }
    let ihl = ((pkt[0] & 0x0F) as usize) * 4;
    if ihl < 20 || pkt.len() < ihl {
        return None;
    }
    if checksum(&pkt[..ihl]) != 0 {
        return None;
    }
    let total = be16(&pkt[2..4]) as usize;
    if total < ihl || total > pkt.len() {
        return None;
    }
    let frag = be16(&pkt[6..8]);
    if frag & 0x1FFF != 0 || frag & 0x2000 != 0 {
        return None; // fragments are not reassembled
    }
    Some(Ipv4Packet {
        src: [pkt[12], pkt[13], pkt[14], pkt[15]],
        dst: [pkt[16], pkt[17], pkt[18], pkt[19]],
        proto: pkt[9],
        id: be16(&pkt[4..6]),
        ttl: pkt[8],
        payload: &pkt[ihl..total],
    })
}

// ---------------------------------------------------------------------
// ICMP echo

pub fn build_icmp_echo(icmp_type: u8, id: u16, seq: u16, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + payload.len());
    out.push(icmp_type);
    out.push(0);
    push_be16(&mut out, 0); // checksum placeholder
    push_be16(&mut out, id);
    push_be16(&mut out, seq);
    out.extend_from_slice(payload);
    let c = checksum(&out);
    out[2] = (c >> 8) as u8;
    out[3] = c as u8;
    out
}

pub struct IcmpEcho<'a> {
    pub icmp_type: u8,
    pub id: u16,
    pub seq: u16,
    pub payload: &'a [u8],
}

pub fn parse_icmp(pkt: &[u8]) -> Option<IcmpEcho<'_>> {
    if pkt.len() < 8 || checksum(pkt) != 0 {
        return None;
    }
    Some(IcmpEcho {
        icmp_type: pkt[0],
        id: be16(&pkt[4..6]),
        seq: be16(&pkt[6..8]),
        payload: &pkt[8..],
    })
}

// ---------------------------------------------------------------------
// UDP

pub fn build_udp(
    src: [u8; 4],
    dst: [u8; 4],
    sport: u16,
    dport: u16,
    payload: &[u8],
) -> Vec<u8> {
    let len = 8 + payload.len();
    let mut seg = Vec::with_capacity(len);
    push_be16(&mut seg, sport);
    push_be16(&mut seg, dport);
    push_be16(&mut seg, len as u16);
    push_be16(&mut seg, 0); // checksum placeholder
    seg.extend_from_slice(payload);
    let mut c = transport_checksum(src, dst, IP_PROTO_UDP, &seg);
    if c == 0 {
        c = 0xFFFF;
    }
    seg[6] = (c >> 8) as u8;
    seg[7] = c as u8;
    seg
}

pub struct UdpPacket<'a> {
    pub sport: u16,
    pub dport: u16,
    pub payload: &'a [u8],
}

pub fn parse_udp(pkt: &[u8]) -> Option<UdpPacket<'_>> {
    if pkt.len() < 8 {
        return None;
    }
    let len = be16(&pkt[4..6]) as usize;
    if len < 8 || len > pkt.len() {
        return None;
    }
    Some(UdpPacket {
        sport: be16(&pkt[0..2]),
        dport: be16(&pkt[2..4]),
        payload: &pkt[8..len],
    })
}

// ---------------------------------------------------------------------
// DNS (A records only)

pub fn build_dns_query(txid: u16, name: &str) -> Result<Vec<u8>, &'static str> {
    let name = name.trim().trim_end_matches('.');
    if name.is_empty() || name.len() > 253 {
        return Err("invalid DNS name");
    }
    let mut out = Vec::with_capacity(32 + name.len());
    push_be16(&mut out, txid);
    push_be16(&mut out, 0x0100); // RD
    push_be16(&mut out, 1); // QDCOUNT
    push_be16(&mut out, 0);
    push_be16(&mut out, 0);
    push_be16(&mut out, 0);
    for label in name.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err("invalid DNS label");
        }
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.push(0);
    push_be16(&mut out, 1); // QTYPE A
    push_be16(&mut out, 1); // QCLASS IN
    Ok(out)
}

fn skip_dns_name(msg: &[u8], mut off: usize) -> Option<usize> {
    loop {
        let b = *msg.get(off)?;
        if b == 0 {
            return Some(off + 1);
        }
        if b & 0xC0 == 0xC0 {
            return if off + 2 <= msg.len() { Some(off + 2) } else { None };
        }
        if b & 0xC0 != 0 {
            return None;
        }
        off += 1 + b as usize;
    }
}

/// Parse a DNS response for the given transaction id. Ok(Some(ip)) on
/// the first A record, Ok(None) when the response has no A record.
pub fn parse_dns_a_response(msg: &[u8], txid: u16) -> Result<Option<[u8; 4]>, &'static str> {
    if msg.len() < 12 {
        return Err("short DNS response");
    }
    if be16(&msg[0..2]) != txid {
        return Err("DNS txid mismatch");
    }
    let flags = be16(&msg[2..4]);
    if flags & 0x8000 == 0 {
        return Err("DNS packet is not a response");
    }
    if flags & 0x000F != 0 {
        return Err("DNS server returned an error");
    }
    let qd = be16(&msg[4..6]) as usize;
    let an = be16(&msg[6..8]) as usize;
    let mut off = 12usize;
    for _ in 0..qd {
        off = skip_dns_name(msg, off).ok_or("DNS bad question name")?;
        off += 4;
        if off > msg.len() {
            return Err("DNS truncated question");
        }
    }
    let mut first: Option<[u8; 4]> = None;
    for _ in 0..an {
        off = skip_dns_name(msg, off).ok_or("DNS bad answer name")?;
        if off + 10 > msg.len() {
            return Err("DNS truncated answer");
        }
        let rtype = be16(&msg[off..off + 2]);
        let rclass = be16(&msg[off + 2..off + 4]);
        let rdlen = be16(&msg[off + 8..off + 10]) as usize;
        off += 10;
        if off + rdlen > msg.len() {
            return Err("DNS truncated rdata");
        }
        if rtype == 1 && rclass == 1 && rdlen == 4 && first.is_none() {
            first = Some([msg[off], msg[off + 1], msg[off + 2], msg[off + 3]]);
        }
        off += rdlen;
    }
    Ok(first)
}

// ---------------------------------------------------------------------
// TCP

pub fn build_tcp(
    src: [u8; 4],
    dst: [u8; 4],
    sport: u16,
    dport: u16,
    seq: u32,
    ack: u32,
    flags: u8,
    window: u16,
    payload: &[u8],
) -> Vec<u8> {
    let mut seg = Vec::with_capacity(20 + payload.len());
    push_be16(&mut seg, sport);
    push_be16(&mut seg, dport);
    push_be32(&mut seg, seq);
    push_be32(&mut seg, ack);
    seg.push(0x50); // data offset 5 (20 bytes)
    seg.push(flags);
    push_be16(&mut seg, window);
    push_be16(&mut seg, 0); // checksum placeholder
    push_be16(&mut seg, 0); // urgent pointer
    seg.extend_from_slice(payload);
    let c = transport_checksum(src, dst, IP_PROTO_TCP, &seg);
    seg[16] = (c >> 8) as u8;
    seg[17] = c as u8;
    seg
}

pub struct TcpSegment<'a> {
    pub sport: u16,
    pub dport: u16,
    pub seq: u32,
    pub ack: u32,
    pub flags: u8,
    pub window: u16,
    pub payload: &'a [u8],
}

pub fn parse_tcp(pkt: &[u8]) -> Option<TcpSegment<'_>> {
    if pkt.len() < 20 {
        return None;
    }
    let doff = ((pkt[12] >> 4) as usize) * 4;
    if doff < 20 || doff > pkt.len() {
        return None;
    }
    Some(TcpSegment {
        sport: be16(&pkt[0..2]),
        dport: be16(&pkt[2..4]),
        seq: be32(&pkt[4..8]),
        ack: be32(&pkt[8..12]),
        flags: pkt[13],
        window: be16(&pkt[14..16]),
        payload: &pkt[doff..],
    })
}

// ---------------------------------------------------------------------
// URL + IPv4 literals

pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut n = 0usize;
    for part in s.split('.') {
        if n >= 4 || part.is_empty() || part.len() > 3 {
            return None;
        }
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: u16 = part.parse().ok()?;
        if v > 255 {
            return None;
        }
        out[n] = v as u8;
        n += 1;
    }
    if n == 4 {
        Some(out)
    } else {
        None
    }
}

pub fn format_ipv4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Url {
    pub host: String,
    pub port: u16,
    pub path: String,
}

pub fn parse_url(url: &str) -> Result<Url, &'static str> {
    let rest = if let Some(r) = url.strip_prefix("http://") {
        r
    } else if url.starts_with("https://") {
        return Err("https is not supported (use http://)");
    } else {
        return Err("unsupported URL scheme (use http://)");
    };
    let (hostport, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if hostport.is_empty() {
        return Err("URL has no host");
    }
    if hostport.starts_with('[') {
        return Err("IPv6 hosts are not supported");
    }
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => {
            if h.is_empty() {
                return Err("URL has no host");
            }
            let port: u16 = p.parse().map_err(|_| "invalid port")?;
            if port == 0 {
                return Err("invalid port");
            }
            (h, port)
        }
        None => (hostport, 80u16),
    };
    if host.is_empty() {
        return Err("URL has no host");
    }
    Ok(Url {
        host: host.to_string(),
        port,
        path: path.to_string(),
    })
}

// ---------------------------------------------------------------------
// HTTP/1.x responses

pub struct HttpResponse {
    pub status: u16,
    pub reason: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }
}

pub fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    for i in 0..=hay.len() - needle.len() {
        if &hay[i..i + needle.len()] == needle {
            return Some(i);
        }
    }
    None
}

pub fn decode_chunked(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    let mut out = Vec::new();
    let mut off = 0usize;
    loop {
        let rel = find_bytes(&raw[off..], b"\r\n").ok_or("chunked: missing size line")?;
        let line = core::str::from_utf8(&raw[off..off + rel]).map_err(|_| "chunked: bad size")?;
        let hex = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex, 16).map_err(|_| "chunked: bad size")?;
        off += rel + 2;
        if size == 0 {
            break;
        }
        if off + size > raw.len() {
            return Err("chunked: truncated data");
        }
        out.extend_from_slice(&raw[off..off + size]);
        off += size;
        if raw[off..].starts_with(b"\r\n") {
            off += 2;
        }
    }
    Ok(out)
}

pub fn parse_http(raw: &[u8]) -> Result<HttpResponse, &'static str> {
    let (head_end, sep_len) = if let Some(i) = find_bytes(raw, b"\r\n\r\n") {
        (i, 4)
    } else if let Some(i) = find_bytes(raw, b"\n\n") {
        (i, 2)
    } else {
        return Err("HTTP response has no header terminator");
    };
    let head = core::str::from_utf8(&raw[..head_end]).map_err(|_| "HTTP headers not UTF-8")?;
    let mut lines = head.split('\n');
    let status_line = lines
        .next()
        .ok_or("empty HTTP response")?
        .trim_end_matches('\r');
    if !status_line.starts_with("HTTP/") {
        return Err("not an HTTP response");
    }
    let mut parts = status_line.splitn(3, ' ');
    let _ver = parts.next();
    let code = parts.next().ok_or("HTTP status line missing code")?;
    let status: u16 = code.parse().map_err(|_| "HTTP bad status code")?;
    let reason = parts.next().unwrap_or("").to_string();
    let mut headers = Vec::new();
    for line in lines {
        let line = line.trim_end_matches('\r');
        if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    let mut resp = HttpResponse {
        status,
        reason,
        headers,
        body: Vec::new(),
    };
    let body_raw = &raw[head_end + sep_len..];
    let chunked = resp
        .headers
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked"));
    let cl: Option<usize> = resp
        .headers
        .iter()
        .find(|(k, _)| k == "content-length")
        .and_then(|(_, v)| v.trim().parse().ok());
    if chunked {
        resp.body = decode_chunked(body_raw)?;
    } else if let Some(cl) = cl {
        if body_raw.len() < cl {
            return Err("HTTP body truncated");
        }
        resp.body = body_raw[..cl].to_vec();
    } else {
        resp.body = body_raw.to_vec();
    }
    Ok(resp)
}

/// True once `raw` holds a complete HTTP response (Content-Length
/// satisfied or chunked terminator seen). Close-delimited responses
/// are detected by the caller via the TCP FIN.
pub fn http_response_complete(raw: &[u8]) -> bool {
    let (head_end, sep) = if let Some(i) = find_bytes(raw, b"\r\n\r\n") {
        (i, 4)
    } else if let Some(i) = find_bytes(raw, b"\n\n") {
        (i, 2)
    } else {
        return false;
    };
    let head = match core::str::from_utf8(&raw[..head_end]) {
        Ok(h) => h.to_ascii_lowercase(),
        Err(_) => return false,
    };
    let body = &raw[head_end + sep..];
    if head.contains("transfer-encoding:") && head.contains("chunked") {
        return find_bytes(body, b"\r\n0\r\n\r\n").is_some() || body.starts_with(b"0\r\n\r\n");
    }
    if let Some(pos) = head.find("content-length:") {
        let rest = &head[pos + 15..];
        let val = rest
            .split(|c| c == '\r' || c == '\n')
            .next()
            .unwrap_or("")
            .trim();
        if let Ok(cl) = val.parse::<usize>() {
            return body.len() >= cl;
        }
    }
    false
}

// ---------------------------------------------------------------------
// DHCPv4 client messages (BOOTP fixed header + RFC 2132 options)

pub const DHCP_MAGIC: [u8; 4] = [99, 130, 83, 99];
pub const DHCP_DISCOVER: u8 = 1;
pub const DHCP_OFFER: u8 = 2;
pub const DHCP_REQUEST: u8 = 3;
pub const DHCP_ACK: u8 = 5;
pub const DHCP_NAK: u8 = 6;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DhcpReply {
    pub msg_type: u8,
    pub xid: u32,
    pub yiaddr: [u8; 4],
    pub subnet: Option<[u8; 4]>,
    pub router: Option<[u8; 4]>,
    pub dns: Option<[u8; 4]>,
    pub server: Option<[u8; 4]>,
    pub lease: Option<u32>,
}

fn dhcp_header(xid: u32, mac: [u8; 6], flags: u16) -> Vec<u8> {
    let mut out = alloc::vec![0u8; 240];
    out[0] = 1; // BOOTREQUEST
    out[1] = 1; // Ethernet
    out[2] = 6; // hlen
    out[3] = 0; // hops
    out[4..8].copy_from_slice(&xid.to_be_bytes());
    out[10..12].copy_from_slice(&flags.to_be_bytes());
    out[28..34].copy_from_slice(&mac);
    out[236..240].copy_from_slice(&DHCP_MAGIC);
    out
}

pub fn build_dhcp_discover(xid: u32, mac: [u8; 6]) -> Vec<u8> {
    let mut out = dhcp_header(xid, mac, 0x8000);
    out.extend_from_slice(&[53, 1, DHCP_DISCOVER]);
    out.extend_from_slice(&[55, 3, 1, 3, 6]); // subnet, router, dns
    out.push(255);
    out
}

pub fn build_dhcp_request(
    xid: u32,
    mac: [u8; 6],
    offered_ip: [u8; 4],
    server_ip: [u8; 4],
) -> Vec<u8> {
    let mut out = dhcp_header(xid, mac, 0x8000);
    out.extend_from_slice(&[53, 1, DHCP_REQUEST]);
    out.extend_from_slice(&[50, 4]);
    out.extend_from_slice(&offered_ip);
    out.extend_from_slice(&[54, 4]);
    out.extend_from_slice(&server_ip);
    out.extend_from_slice(&[55, 3, 1, 3, 6]);
    out.push(255);
    out
}

pub fn parse_dhcp_reply(msg: &[u8]) -> Option<DhcpReply> {
    if msg.len() < 240 || msg[0] != 2 || msg[236..240] != DHCP_MAGIC {
        return None;
    }
    let xid = be32(&msg[4..8]);
    let yiaddr = [msg[16], msg[17], msg[18], msg[19]];
    let mut reply = DhcpReply {
        msg_type: 0,
        xid,
        yiaddr,
        subnet: None,
        router: None,
        dns: None,
        server: None,
        lease: None,
    };
    let mut i = 240usize;
    while i < msg.len() {
        let code = msg[i];
        i += 1;
        if code == 0 {
            continue;
        }
        if code == 255 {
            break;
        }
        if i >= msg.len() {
            return None;
        }
        let len = msg[i] as usize;
        i += 1;
        if i + len > msg.len() {
            return None;
        }
        let val = &msg[i..i + len];
        match code {
            53 if len == 1 => reply.msg_type = val[0],
            1 if len == 4 => reply.subnet = Some([val[0], val[1], val[2], val[3]]),
            3 if len >= 4 => reply.router = Some([val[0], val[1], val[2], val[3]]),
            6 if len >= 4 => reply.dns = Some([val[0], val[1], val[2], val[3]]),
            51 if len == 4 => reply.lease = Some(be32(val)),
            54 if len == 4 => reply.server = Some([val[0], val[1], val[2], val[3]]),
            _ => {}
        }
        i += len;
    }
    if reply.msg_type == 0 {
        return None;
    }
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_rfc1071_vector() {
        // RFC 1071 example: header 4500 0073 0000 4000 4011 [0000] c0a8 0001 c0a8 00c7
        let mut hdr = vec![
            0x45, 0x00, 0x00, 0x73, 0x00, 0x00, 0x40, 0x00, 0x40, 0x11, 0x00, 0x00, 0xc0, 0xa8,
            0x00, 0x01, 0xc0, 0xa8, 0x00, 0xc7,
        ];
        let c = checksum(&hdr);
        assert_eq!(c, 0xb861);
        hdr[10] = (c >> 8) as u8;
        hdr[11] = c as u8;
        assert_eq!(checksum(&hdr), 0);
    }

    #[test]
    fn ethernet_roundtrip() {
        let f = build_eth([1, 2, 3, 4, 5, 6], [6, 5, 4, 3, 2, 1], ETH_IPV4, b"hello");
        let e = parse_eth(&f).unwrap();
        assert_eq!(e.dst, [1, 2, 3, 4, 5, 6]);
        assert_eq!(e.src, [6, 5, 4, 3, 2, 1]);
        assert_eq!(e.ethertype, ETH_IPV4);
        assert_eq!(e.payload, b"hello");
        assert!(parse_eth(&f[..13]).is_none());
    }

    #[test]
    fn arp_request_reply() {
        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let req = build_arp_request(mac, [10, 0, 2, 15], [10, 0, 2, 2]);
        let eth = parse_eth(&req).unwrap();
        assert_eq!(eth.ethertype, ETH_ARP);
        assert_eq!(eth.dst, BROADCAST_MAC);
        let a = parse_arp(eth.payload).unwrap();
        assert_eq!(a.op, 1);
        assert_eq!(a.sender_mac, mac);
        assert_eq!(a.sender_ip, [10, 0, 2, 15]);
        assert_eq!(a.target_ip, [10, 0, 2, 2]);
        let rep = build_arp_reply(mac, [10, 0, 2, 2], mac, [10, 0, 2, 15]);
        let e2 = parse_eth(&rep).unwrap();
        assert_eq!(e2.dst, mac);
        let a2 = parse_arp(e2.payload).unwrap();
        assert_eq!(a2.op, 2);
        assert_eq!(a2.sender_ip, [10, 0, 2, 2]);
        assert_eq!(a2.target_ip, [10, 0, 2, 15]);
    }

    #[test]
    fn ipv4_roundtrip_and_checksum() {
        let p = build_ipv4([10, 0, 2, 15], [10, 0, 2, 2], IP_PROTO_ICMP, b"payload", 7);
        assert_eq!(p.len(), 27);
        let ip = parse_ipv4_packet(&p).unwrap();
        assert_eq!(ip.src, [10, 0, 2, 15]);
        assert_eq!(ip.dst, [10, 0, 2, 2]);
        assert_eq!(ip.proto, IP_PROTO_ICMP);
        assert_eq!(ip.id, 7);
        assert_eq!(ip.payload, b"payload");
        // corrupt the header checksum
        let mut bad = p.clone();
        bad[10] ^= 0x01;
        assert!(parse_ipv4_packet(&bad).is_none());
        // truncated total length
        assert!(parse_ipv4_packet(&p[..20]).is_none());
    }

    #[test]
    fn icmp_echo_roundtrip() {
        let msg = build_icmp_echo(8, 0x5053, 1, b"ParsaOS ping");
        let e = parse_icmp(&msg).unwrap();
        assert_eq!(e.icmp_type, 8);
        assert_eq!(e.id, 0x5053);
        assert_eq!(e.seq, 1);
        assert_eq!(e.payload, b"ParsaOS ping");
        let reply = build_icmp_echo(0, 0x5053, 1, b"ParsaOS ping");
        assert_eq!(parse_icmp(&reply).unwrap().icmp_type, 0);
        let mut bad = msg.clone();
        bad[9] ^= 0xFF;
        assert!(parse_icmp(&bad).is_none());
    }

    #[test]
    fn udp_checksum_and_roundtrip() {
        let src = [10, 0, 2, 15];
        let dst = [10, 0, 2, 3];
        let seg = build_udp(src, dst, 53000, 53, b"dnsquery");
        let u = parse_udp(&seg).unwrap();
        assert_eq!(u.sport, 53000);
        assert_eq!(u.dport, 53);
        assert_eq!(u.payload, b"dnsquery");
        // verify checksum over pseudo-header + segment
        let mut verify = Vec::new();
        verify.extend_from_slice(&src);
        verify.extend_from_slice(&dst);
        verify.push(0);
        verify.push(IP_PROTO_UDP);
        push_be16(&mut verify, seg.len() as u16);
        verify.extend_from_slice(&seg);
        assert_eq!(checksum(&verify), 0);
    }

    #[test]
    fn dns_query_and_response() {
        let q = build_dns_query(0x1234, "example.com").unwrap();
        assert_eq!(&q[0..2], &[0x12, 0x34]);
        assert_eq!(be16(&q[4..6]), 1);
        assert_eq!(&q[12..], b"\x07example\x03com\x00\x00\x01\x00\x01");
        assert!(build_dns_query(1, "").is_err());
        assert!(build_dns_query(1, "a..b").is_err());
        // Synthetic response: header + question + compressed answer.
        let mut r: Vec<u8> = Vec::new();
        push_be16(&mut r, 0x1234);
        push_be16(&mut r, 0x8180); // QR|RD|RA, no error
        push_be16(&mut r, 1);
        push_be16(&mut r, 2); // two answers: CNAME + A
        push_be16(&mut r, 0);
        push_be16(&mut r, 0);
        r.extend_from_slice(b"\x07example\x03com\x00");
        push_be16(&mut r, 1);
        push_be16(&mut r, 1);
        // answer 1: CNAME pointing at pointer 0x0C
        r.extend_from_slice(&[0xC0, 0x0C]);
        push_be16(&mut r, 5); // CNAME
        push_be16(&mut r, 1);
        push_be32(&mut r, 60);
        push_be16(&mut r, 2);
        r.extend_from_slice(&[0xC0, 0x0C]);
        // answer 2: A 93.184.216.34
        r.extend_from_slice(&[0xC0, 0x0C]);
        push_be16(&mut r, 1);
        push_be16(&mut r, 1);
        push_be32(&mut r, 60);
        push_be16(&mut r, 4);
        r.extend_from_slice(&[93, 184, 216, 34]);
        let ip = parse_dns_a_response(&r, 0x1234).unwrap();
        assert_eq!(ip, Some([93, 184, 216, 34]));
        // wrong txid
        assert!(parse_dns_a_response(&r, 0x9999).is_err());
        // NXDOMAIN rcode
        let mut nx = r.clone();
        nx[3] = 0x83;
        assert!(parse_dns_a_response(&nx, 0x1234).is_err());
        // response with only the CNAME answer (no A record)
        let cname_only = &r[..r.len() - 16];
        let mut fixed = cname_only.to_vec();
        fixed[6] = 0;
        fixed[7] = 1;
        assert_eq!(parse_dns_a_response(&fixed, 0x1234).unwrap(), None);
    }

    #[test]
    fn tcp_roundtrip_and_checksum() {
        let src = [10, 0, 2, 15];
        let dst = [10, 0, 2, 2];
        let seg = build_tcp(src, dst, 40123, 80, 0x1000_0001, 0x2000_0002, TCP_PSH | TCP_ACK, 64240, b"GET / HTTP/1.0\r\n\r\n");
        let t = parse_tcp(&seg).unwrap();
        assert_eq!(t.sport, 40123);
        assert_eq!(t.dport, 80);
        assert_eq!(t.seq, 0x1000_0001);
        assert_eq!(t.ack, 0x2000_0002);
        assert_eq!(t.flags, TCP_PSH | TCP_ACK);
        assert_eq!(t.window, 64240);
        assert_eq!(t.payload, b"GET / HTTP/1.0\r\n\r\n");
        let mut verify = Vec::new();
        verify.extend_from_slice(&src);
        verify.extend_from_slice(&dst);
        verify.push(0);
        verify.push(IP_PROTO_TCP);
        push_be16(&mut verify, seg.len() as u16);
        verify.extend_from_slice(&seg);
        assert_eq!(checksum(&verify), 0);
    }

    #[test]
    fn url_parsing() {
        let u = parse_url("http://10.0.2.2:8080/page.html").unwrap();
        assert_eq!(u.host, "10.0.2.2");
        assert_eq!(u.port, 8080);
        assert_eq!(u.path, "/page.html");
        let d = parse_url("http://example.com").unwrap();
        assert_eq!(d.host, "example.com");
        assert_eq!(d.port, 80);
        assert_eq!(d.path, "/");
        assert!(parse_url("https://example.com/").is_err());
        assert!(parse_url("ftp://example.com/").is_err());
        assert!(parse_url("http://").is_err());
        assert!(parse_url("http://host:99999/").is_err());
        assert!(parse_url("http://[::1]/").is_err());
    }

    #[test]
    fn ipv4_literals() {
        assert_eq!(parse_ipv4("10.0.2.15"), Some([10, 0, 2, 15]));
        assert_eq!(parse_ipv4("255.255.255.255"), Some([255; 4]));
        assert_eq!(parse_ipv4("1.2.3"), None);
        assert_eq!(parse_ipv4("1.2.3.256"), None);
        assert_eq!(parse_ipv4("1.2.3.4.5"), None);
        assert_eq!(parse_ipv4("a.b.c.d"), None);
        assert_eq!(format_ipv4([10, 0, 2, 2]), "10.0.2.2");
    }

    #[test]
    fn http_with_content_length() {
        let raw = b"HTTP/1.0 200 OK\r\nContent-Type: text/html\r\nContent-Length: 5\r\n\r\nhelloEXTRA";
        assert!(http_response_complete(raw));
        assert!(!http_response_complete(b"HTTP/1.0 200 OK\r\nContent-Length: 50\r\n\r\nhello"));
        let r = parse_http(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.reason, "OK");
        assert_eq!(r.header("content-type"), Some("text/html"));
        assert_eq!(r.body, b"hello");
        assert!(parse_http(b"HTTP/1.0 200 OK\r\nContent-Length: 50\r\n\r\nhello").is_err());
        assert!(parse_http(b"not http at all").is_err());
    }

    #[test]
    fn http_chunked() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        assert!(http_response_complete(raw));
        let r = parse_http(raw).unwrap();
        assert_eq!(r.status, 200);
        assert_eq!(r.body, b"hello world");
        let r404 = parse_http(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n").unwrap();
        assert_eq!(r404.status, 404);
        assert!(r404.body.is_empty());
    }
    #[test]
    fn dhcp_discover_request_and_reply() {
        let mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        let disc = build_dhcp_discover(0x12345678, mac);
        assert_eq!(disc.len(), 249);
        assert_eq!(&disc[236..240], &DHCP_MAGIC);
        assert_eq!(&disc[4..8], &0x12345678u32.to_be_bytes());
        assert_eq!(&disc[28..34], &mac);
        assert_eq!(&disc[240..], &[53, 1, 1, 55, 3, 1, 3, 6, 255]);
        let req = build_dhcp_request(0x12345678, mac, [10, 0, 2, 15], [10, 0, 2, 2]);
        assert_eq!(&req[240..246], &[53, 1, 3, 50, 4, 10]);
        assert!(parse_dhcp_reply(&req).is_none()); // BOOTREQUEST, not reply
        let mut reply = alloc::vec![0u8; 240];
        reply[0] = 2;
        reply[4..8].copy_from_slice(&0x12345678u32.to_be_bytes());
        reply[16..20].copy_from_slice(&[10, 0, 2, 15]);
        reply[236..240].copy_from_slice(&DHCP_MAGIC);
        reply.extend_from_slice(&[53, 1, 2, 1, 4, 255, 255, 255, 0]);
        reply.extend_from_slice(&[3, 4, 10, 0, 2, 2, 6, 4, 10, 0, 2, 3]);
        reply.extend_from_slice(&[51, 4, 0, 0, 0x0e, 0x10, 54, 4, 10, 0, 2, 2, 255]);
        let r = parse_dhcp_reply(&reply).unwrap();
        assert_eq!(r.msg_type, DHCP_OFFER);
        assert_eq!(r.xid, 0x12345678);
        assert_eq!(r.yiaddr, [10, 0, 2, 15]);
        assert_eq!(r.subnet, Some([255, 255, 255, 0]));
        assert_eq!(r.router, Some([10, 0, 2, 2]));
        assert_eq!(r.dns, Some([10, 0, 2, 3]));
        assert_eq!(r.lease, Some(3600));
        assert_eq!(r.server, Some([10, 0, 2, 2]));
    }

}
