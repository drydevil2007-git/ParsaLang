//! Bounded gzip/DEFLATE decoder for the package installer.
//!
//! The decoder accepts one gzip member and refuses output above the
//! caller's limit. It has no filesystem or kernel-state access.

use alloc::vec;
use alloc::vec::Vec;

struct Bits<'a> {
    bytes: &'a [u8],
    at: usize,
    buffer: u64,
    count: u8,
}

impl<'a> Bits<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0, buffer: 0, count: 0 }
    }

    fn read(&mut self, n: u8) -> Result<u32, &'static str> {
        while self.count < n {
            let byte = *self.bytes.get(self.at).ok_or("truncated DEFLATE stream")?;
            self.at += 1;
            self.buffer |= (byte as u64) << self.count;
            self.count += 8;
        }
        let mask = if n == 32 { u32::MAX as u64 } else { (1u64 << n) - 1 };
        let value = (self.buffer & mask) as u32;
        self.buffer >>= n;
        self.count -= n;
        Ok(value)
    }

    fn align_byte(&mut self) {
        let discard = self.count % 8;
        self.buffer >>= discard;
        self.count -= discard;
    }
}

struct Huffman {
    // Reversed canonical code, length, symbol. DEFLATE transmits Huffman
    // codes most-significant bit first inside its least-significant-bit
    // byte stream, hence the reversed comparison in decode().
    entries: Vec<(u16, u8, u16)>,
    max_len: u8,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Result<Self, &'static str> {
        let mut counts = [0u16; 16];
        let mut max_len = 0;
        for &len in lengths {
            if len > 15 {
                return Err("invalid DEFLATE code length");
            }
            if len != 0 {
                counts[len as usize] += 1;
                max_len = max_len.max(len);
            }
        }
        let mut left = 1i32;
        for bits in 1..=15 {
            left = (left << 1) - counts[bits] as i32;
            if left < 0 {
                return Err("oversubscribed DEFLATE Huffman tree");
            }
        }
        let mut next = [0u16; 16];
        let mut code = 0u16;
        for bits in 1..=15 {
            code = (code + counts[bits - 1]) << 1;
            next[bits] = code;
        }
        let mut entries = Vec::new();
        for (symbol, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let canonical = next[len as usize];
            next[len as usize] += 1;
            let mut reversed = 0u16;
            for bit in 0..len {
                reversed |= ((canonical >> bit) & 1) << (len - 1 - bit);
            }
            entries.push((reversed, len, symbol as u16));
        }
        Ok(Self { entries, max_len })
    }

    fn decode(&self, bits: &mut Bits<'_>) -> Result<u16, &'static str> {
        let mut code = 0u16;
        for len in 1..=self.max_len {
            code |= (bits.read(1)? as u16) << (len - 1);
            if let Some((_, _, symbol)) = self
                .entries
                .iter()
                .find(|&&(candidate, candidate_len, _)| candidate_len == len && candidate == code)
            {
                return Ok(*symbol);
            }
        }
        Err("invalid DEFLATE Huffman code")
    }
}

fn fixed_trees() -> Result<(Huffman, Huffman), &'static str> {
    let mut lit = vec![0u8; 288];
    lit[0..144].fill(8);
    lit[144..256].fill(9);
    lit[256..280].fill(7);
    lit[280..288].fill(8);
    Ok((Huffman::new(&lit)?, Huffman::new(&vec![5u8; 32])?))
}

fn dynamic_trees(bits: &mut Bits<'_>) -> Result<(Huffman, Huffman), &'static str> {
    let hlit = bits.read(5)? as usize + 257;
    let hdist = bits.read(5)? as usize + 1;
    let hclen = bits.read(4)? as usize + 4;
    let order = [16usize, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut code_lengths = [0u8; 19];
    for i in 0..hclen {
        code_lengths[order[i]] = bits.read(3)? as u8;
    }
    let code_tree = Huffman::new(&code_lengths)?;
    let total = hlit + hdist;
    let mut lengths = Vec::with_capacity(total);
    while lengths.len() < total {
        match code_tree.decode(bits)? {
            n @ 0..=15 => lengths.push(n as u8),
            16 => {
                let previous = *lengths.last().ok_or("invalid DEFLATE repeat")?;
                let repeat = bits.read(2)? as usize + 3;
                if lengths.len() + repeat > total { return Err("DEFLATE code lengths overflow"); }
                lengths.extend(core::iter::repeat(previous).take(repeat));
            }
            17 => {
                let repeat = bits.read(3)? as usize + 3;
                if lengths.len() + repeat > total { return Err("DEFLATE code lengths overflow"); }
                lengths.extend(core::iter::repeat(0).take(repeat));
            }
            18 => {
                let repeat = bits.read(7)? as usize + 11;
                if lengths.len() + repeat > total { return Err("DEFLATE code lengths overflow"); }
                lengths.extend(core::iter::repeat(0).take(repeat));
            }
            _ => return Err("invalid DEFLATE code-length symbol"),
        }
    }
    if lengths[256] == 0 {
        return Err("DEFLATE tree has no end-of-block code");
    }
    Ok((Huffman::new(&lengths[..hlit])?, Huffman::new(&lengths[hlit..])?))
}

const LEN_BASE: [usize; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43,
    51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4,
    4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [usize; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257,
    385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289,
    16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9,
    10, 10, 11, 11, 12, 12, 13, 13,
];

fn compressed_block(
    bits: &mut Bits<'_>,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    limit: usize,
) -> Result<(), &'static str> {
    loop {
        match lit.decode(bits)? {
            sym @ 0..=255 => {
                if out.len() >= limit { return Err("gzip output exceeds limit"); }
                out.push(sym as u8);
            }
            256 => return Ok(()),
            sym @ 257..=285 => {
                let li = (sym - 257) as usize;
                let len = LEN_BASE[li] + bits.read(LEN_EXTRA[li])? as usize;
                let ds = dist.decode(bits)? as usize;
                if ds >= DIST_BASE.len() { return Err("invalid DEFLATE distance code"); }
                let distance = DIST_BASE[ds] + bits.read(DIST_EXTRA[ds])? as usize;
                if distance == 0 || distance > out.len() { return Err("invalid DEFLATE back-reference"); }
                if out.len().checked_add(len).filter(|n| *n <= limit).is_none() {
                    return Err("gzip output exceeds limit");
                }
                for _ in 0..len {
                    let byte = out[out.len() - distance];
                    out.push(byte);
                }
            }
            _ => return Err("reserved DEFLATE length code"),
        }
    }
}

fn inflate_raw(input: &[u8], limit: usize) -> Result<Vec<u8>, &'static str> {
    let mut bits = Bits::new(input);
    let mut out = Vec::new();
    loop {
        let final_block = bits.read(1)? != 0;
        match bits.read(2)? {
            0 => {
                bits.align_byte();
                let len = bits.read(16)? as usize;
                let inverse = bits.read(16)? as u16;
                if (len as u16) ^ inverse != 0xffff { return Err("invalid stored DEFLATE block"); }
                if out.len().checked_add(len).filter(|n| *n <= limit).is_none() {
                    return Err("gzip output exceeds limit");
                }
                for _ in 0..len { out.push(bits.read(8)? as u8); }
            }
            btype @ 1..=2 => {
                let (lit, dist) = if btype == 1 { fixed_trees()? } else { dynamic_trees(&mut bits)? };
                compressed_block(&mut bits, &lit, &dist, &mut out, limit)?;
            }
            _ => return Err("reserved DEFLATE block type"),
        }
        if final_block { break; }
    }
    Ok(out)
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

fn c_string_end(bytes: &[u8], start: usize, end: usize) -> Result<usize, &'static str> {
    let rel = bytes.get(start..end).ok_or("truncated gzip header")?
        .iter().position(|b| *b == 0).ok_or("unterminated gzip header field")?;
    Ok(start + rel + 1)
}

/// Decode one gzip member, validate its CRC/size trailer, and cap output.
pub(crate) fn gunzip(data: &[u8], limit: usize) -> Result<Vec<u8>, &'static str> {
    if data.len() < 18 || data[..2] != [0x1f, 0x8b] || data[2] != 8 {
        return Err("not a gzip/DEFLATE stream");
    }
    let flags = data[3];
    if flags & 0xe0 != 0 { return Err("reserved gzip flags"); }
    let trailer = data.len() - 8;
    let mut at = 10usize;
    if flags & 4 != 0 {
        if at + 2 > trailer { return Err("truncated gzip extra field"); }
        let len = u16::from_le_bytes([data[at], data[at + 1]]) as usize;
        at = at.checked_add(2 + len).filter(|n| *n <= trailer).ok_or("truncated gzip extra field")?;
    }
    if flags & 8 != 0 { at = c_string_end(data, at, trailer)?; }
    if flags & 16 != 0 { at = c_string_end(data, at, trailer)?; }
    if flags & 2 != 0 {
        if at + 2 > trailer { return Err("truncated gzip header checksum"); }
        let expected = u16::from_le_bytes([data[at], data[at + 1]]);
        if crc32(&data[..at]) as u16 != expected { return Err("gzip header checksum mismatch"); }
        at += 2;
    }
    if at > trailer { return Err("truncated gzip payload"); }
    let output = inflate_raw(&data[at..trailer], limit)?;
    let expected_crc = u32::from_le_bytes(data[trailer..trailer + 4].try_into().map_err(|_| "truncated gzip trailer")?);
    let expected_size = u32::from_le_bytes(data[trailer + 4..].try_into().map_err(|_| "truncated gzip trailer")?);
    if crc32(&output) != expected_crc { return Err("gzip data checksum mismatch"); }
    if output.len() as u32 != expected_size { return Err("gzip size mismatch"); }
    Ok(output)
}
