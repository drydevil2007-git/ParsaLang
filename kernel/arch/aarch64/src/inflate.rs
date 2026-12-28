//! Milestone 19: DEFLATE inflate (RFC 1951) + gzip container
//! (RFC 1952), written from scratch for the package installer
//! (`pkg.rs`): real `.deb` / `.tar.gz` payloads are gzip streams,
//! so this is the piece that makes them readable in-kernel.
//!
//! Pure `alloc`-only logic (no kernel state), like `filetype.rs`,
//! so it host-tests by inclusion (`tools/test_pkg_host.sh`).
//! All three block types: stored, fixed Huffman, dynamic Huffman.
//! Safety posture for untrusted input: every read is bounds
//! checked, the output size is capped by the caller *before*
//! allocation growth (a zip bomb errors out at the cap instead of
//! exhausting the 4 MiB kernel heap), distances must point inside
//! the output produced so far, Huffman tables are checked for
//! over-subscription, and gzip members are verified against their
//! CRC32 + ISIZE trailer. Concatenated gzip members are supported.
//! Decoding is bit-at-a-time canonical Huffman: simple and
//! obviously bounded (<= 15 steps per symbol); fast enough for
//! package-sized payloads, not a streaming decompressor.

use alloc::string::String;
use alloc::vec::Vec;

type Res<T> = Result<T, String>;

fn err(msg: &str) -> String {
    String::from(msg)
}

/// LSB-first bit reader over a byte slice (DEFLATE packs Huffman
/// codes MSB-first within the bit stream, extra fields LSB-first;
/// `bits` reads extra fields, `Huffman::decode` reads code bits
/// one at a time, which handles both correctly).
struct Bits<'a> {
    data: &'a [u8],
    pos: usize, // byte position
    bit: u32,   // bit position within data[pos], 0..8
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Bits { data, pos: 0, bit: 0 }
    }

    fn bit(&mut self) -> Res<u32> {
        let byte = *self.data.get(self.pos).ok_or_else(|| err("deflate: truncated stream"))?;
        let v = (byte >> self.bit) & 1;
        self.bit += 1;
        if self.bit == 8 {
            self.bit = 0;
            self.pos += 1;
        }
        Ok(v as u32)
    }

    fn bits(&mut self, n: u32) -> Res<u32> {
        let mut v = 0u32;
        for i in 0..n {
            v |= self.bit()? << i;
        }
        Ok(v)
    }

    /// Skip to the next byte boundary (stored blocks); returns the
    /// byte offset the stored data starts at.
    fn align_byte(&mut self) -> usize {
        if self.bit != 0 {
            self.bit = 0;
            self.pos += 1;
        }
        self.pos
    }

    /// Bytes consumed so far, rounded up (for the gzip trailer).
    fn consumed(&self) -> usize {
        self.pos + usize::from(self.bit != 0)
    }
}

/// Canonical Huffman decoder: counts per code length + symbols in
/// canonical order (the classic zlib "puff" representation).
struct Huffman {
    counts: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    /// Build from per-symbol code lengths (0 = unused). Rejects
    /// over-subscribed tables; incomplete tables are accepted
    /// (the fixed distance table is incomplete by design: 30 of
    /// 32 codes) because `decode` errors after 15 unmatched bits.
    fn new(lengths: &[u8]) -> Res<Huffman> {
        let mut counts = [0u16; 16];
        for &l in lengths {
            if l > 15 {
                return Err(err("deflate: code length > 15"));
            }
            counts[l as usize] += 1;
        }
        counts[0] = 0;
        // Over-subscription check: `left` = free slots at each depth.
        let mut left: i32 = 1;
        for len in 1..16 {
            left <<= 1;
            left -= counts[len] as i32;
            if left < 0 {
                return Err(err("deflate: over-subscribed Huffman table"));
            }
        }
        let mut offs = [0u16; 16];
        for len in 1..15 {
            offs[len + 1] = offs[len] + counts[len];
        }
        let total: usize = counts.iter().map(|&c| c as usize).sum();
        let mut symbols = alloc::vec![0u16; total];
        for (sym, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offs[l as usize] as usize] = sym as u16;
                offs[l as usize] += 1;
            }
        }
        Ok(Huffman { counts, symbols })
    }

    fn decode(&self, bits: &mut Bits) -> Res<u16> {
        let mut code: i32 = 0; // code bits read so far
        let mut first: i32 = 0; // first canonical code of this length
        let mut index: i32 = 0; // index of first symbol of this length
        for len in 1..16 {
            code |= bits.bit()? as i32;
            let count = self.counts[len] as i32;
            if code - first < count {
                return Ok(self.symbols[(index + (code - first)) as usize]);
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        Err(err("deflate: invalid Huffman code"))
    }
}

const LENGTH_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LENGTH_EXTRA: [u32; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u32; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13,
    13,
];

fn fixed_tables() -> Res<(Huffman, Huffman)> {
    let mut lit = [0u8; 288];
    for (i, l) in lit.iter_mut().enumerate() {
        *l = match i {
            0..=143 => 8,
            144..=255 => 9,
            256..=279 => 7,
            _ => 8,
        };
    }
    let dist = [5u8; 32];
    Ok((Huffman::new(&lit)?, Huffman::new(&dist)?))
}

fn dynamic_tables(bits: &mut Bits) -> Res<(Huffman, Huffman)> {
    let hlit = bits.bits(5)? as usize + 257;
    let hdist = bits.bits(5)? as usize + 1;
    let hclen = bits.bits(4)? as usize + 4;
    if hlit > 286 || hdist > 30 {
        return Err(err("deflate: bad dynamic table size"));
    }
    const ORDER: [usize; 19] = [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let mut clen = [0u8; 19];
    for &idx in ORDER.iter().take(hclen) {
        clen[idx] = bits.bits(3)? as u8;
    }
    let ctable = Huffman::new(&clen)?;
    // Literal/length + distance lengths, run-length coded.
    let total = hlit + hdist;
    let mut lengths = alloc::vec![0u8; total];
    let mut i = 0usize;
    while i < total {
        let sym = ctable.decode(bits)?;
        match sym {
            0..=15 => {
                lengths[i] = sym as u8;
                i += 1;
            }
            16 => {
                if i == 0 {
                    return Err(err("deflate: repeat with no previous length"));
                }
                let prev = lengths[i - 1];
                let rep = 3 + bits.bits(2)? as usize;
                if i + rep > total {
                    return Err(err("deflate: length repeat overruns table"));
                }
                for _ in 0..rep {
                    lengths[i] = prev;
                    i += 1;
                }
            }
            17 => {
                let rep = 3 + bits.bits(3)? as usize;
                if i + rep > total {
                    return Err(err("deflate: zero repeat overruns table"));
                }
                i += rep; // lengths[] already zero
            }
            18 => {
                let rep = 11 + bits.bits(7)? as usize;
                if i + rep > total {
                    return Err(err("deflate: zero repeat overruns table"));
                }
                i += rep;
            }
            _ => return Err(err("deflate: bad code-length symbol")),
        }
    }
    if lengths[256] == 0 {
        return Err(err("deflate: missing end-of-block code"));
    }
    Ok((Huffman::new(&lengths[..hlit])?, Huffman::new(&lengths[hlit..])?))
}

fn compressed_block(
    bits: &mut Bits,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    cap: usize,
) -> Res<()> {
    loop {
        let sym = lit.decode(bits)?;
        match sym {
            0..=255 => {
                if out.len() >= cap {
                    return Err(err("deflate: decompressed size exceeds limit"));
                }
                out.push(sym as u8);
            }
            256 => return Ok(()),
            257..=285 => {
                let li = (sym - 257) as usize;
                let len = LENGTH_BASE[li] as usize + bits.bits(LENGTH_EXTRA[li])? as usize;
                let dsym = dist.decode(bits)? as usize;
                if dsym >= 30 {
                    return Err(err("deflate: invalid distance code"));
                }
                let d = DIST_BASE[dsym] as usize + bits.bits(DIST_EXTRA[dsym])? as usize;
                if d > out.len() {
                    return Err(err("deflate: distance too far back"));
                }
                if out.len() + len > cap {
                    return Err(err("deflate: decompressed size exceeds limit"));
                }
                // Byte-at-a-time: overlapping copies (d < len) are
                // legal and mean "repeat the last d bytes".
                let start = out.len() - d;
                for k in 0..len {
                    let b = out[start + k];
                    out.push(b);
                }
            }
            _ => return Err(err("deflate: invalid literal/length code")),
        }
    }
}

/// Inflate a raw DEFLATE stream. Returns the output and the number
/// of input bytes consumed (rounded up to a byte boundary).
pub(crate) fn inflate(data: &[u8], cap: usize) -> Res<(Vec<u8>, usize)> {
    let mut bits = Bits::new(data);
    let mut out: Vec<u8> = Vec::new();
    loop {
        let bfinal = bits.bits(1)?;
        let btype = bits.bits(2)?;
        match btype {
            0 => {
                let start = bits.align_byte();
                let hdr = data
                    .get(start..start + 4)
                    .ok_or_else(|| err("deflate: truncated stored block"))?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if len as u16 != !nlen {
                    return Err(err("deflate: stored block LEN/NLEN mismatch"));
                }
                let body = data
                    .get(start + 4..start + 4 + len)
                    .ok_or_else(|| err("deflate: truncated stored block"))?;
                if out.len() + len > cap {
                    return Err(err("deflate: decompressed size exceeds limit"));
                }
                out.extend_from_slice(body);
                bits.pos = start + 4 + len;
                bits.bit = 0;
            }
            1 => {
                let (lit, dist) = fixed_tables()?;
                compressed_block(&mut bits, &lit, &dist, &mut out, cap)?;
            }
            2 => {
                let (lit, dist) = dynamic_tables(&mut bits)?;
                compressed_block(&mut bits, &lit, &dist, &mut out, cap)?;
            }
            _ => return Err(err("deflate: reserved block type")),
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok((out, bits.consumed()))
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xffff_ffffu32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

/// Decompress a gzip stream (one or more concatenated members),
/// verifying each member's CRC32 and ISIZE. `cap` bounds the total
/// decompressed size across all members.
pub(crate) fn gunzip(data: &[u8], cap: usize) -> Res<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut rest = data;
    if rest.is_empty() {
        return Err(err("gzip: empty input"));
    }
    while !rest.is_empty() {
        if rest.len() < 18 {
            return Err(err("gzip: truncated member"));
        }
        if rest[0] != 0x1f || rest[1] != 0x8b {
            return Err(err("gzip: bad magic"));
        }
        if rest[2] != 8 {
            return Err(err("gzip: unknown compression method"));
        }
        let flags = rest[3];
        if flags & 0xe0 != 0 {
            return Err(err("gzip: reserved flag bits set"));
        }
        let mut p = 10usize; // fixed header: magic/method/flags/mtime/xfl/os
        if flags & 0x04 != 0 {
            // FEXTRA: 2-byte little-endian length + payload.
            let xlen = rest
                .get(p..p + 2)
                .map(|s| u16::from_le_bytes([s[0], s[1]]) as usize)
                .ok_or_else(|| err("gzip: truncated FEXTRA"))?;
            p += 2 + xlen;
            if p > rest.len() {
                return Err(err("gzip: truncated FEXTRA"));
            }
        }
        for flag in [0x08u8, 0x10] {
            // FNAME, FCOMMENT: NUL-terminated strings.
            if flags & flag != 0 {
                while *rest.get(p).ok_or_else(|| err("gzip: truncated header string"))? != 0 {
                    p += 1;
                }
                p += 1;
            }
        }
        if flags & 0x02 != 0 {
            p += 2; // FHCRC (low 16 bits of header CRC; not verified)
            if p > rest.len() {
                return Err(err("gzip: truncated FHCRC"));
            }
        }
        let (member, used) = inflate(&rest[p..], cap - out.len())?;
        let trailer = rest
            .get(p + used..p + used + 8)
            .ok_or_else(|| err("gzip: truncated trailer"))?;
        let want_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
        let want_size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
        if crc32(&member) != want_crc {
            return Err(err("gzip: CRC32 mismatch (corrupt data)"));
        }
        if member.len() as u64 & 0xffff_ffff != want_size as u64 {
            return Err(err("gzip: ISIZE mismatch (corrupt data)"));
        }
        out.extend_from_slice(&member);
        rest = &rest[p + used + 8..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn stored_block() {
        // zlib level 0 raw deflate of "stored-block-data!" x3.
        let comp = unhex("013600c9ff73746f7265642d626c6f636b2d646174612173746f7265642d626c6f636b2d646174612173746f7265642d626c6f636b2d6461746121");
        let (out, used) = inflate(&comp, 1024).unwrap();
        assert_eq!(out, b"stored-block-data!".repeat(3));
        assert_eq!(used, comp.len());
    }

    #[test]
    fn fixed_huffman_block() {
        // zlib Z_FIXED raw deflate of "hello hello hello ParsaOS! " x4.
        let comp = unhex("cb48cdc9c957c8402203128b8a13fd83155104a9220500");
        let (out, _) = inflate(&comp, 1024).unwrap();
        assert_eq!(out, b"hello hello hello ParsaOS! ".repeat(4));
    }

    #[test]
    fn dynamic_huffman_block() {
        // zlib level 9 raw deflate of the 4000-byte pattern below.
        let comp = unhex("edd7575b0e001c86f1223b2b512a325256091152d914ca2e222a2a4585cca8ecb28bec51285266c36821150da28144c84a191929470edeffc1fd195c7d81fbe4f99d3c4a4d5ab5d7e9debbff10cb719367cc75f158b62660dbee03c74e475fb991969957f8e26dc5f73f0d9bb7edd8c5c068d0f0d1d653ede7bb2e5db97ef38e90c3a7a22ec627dd7df0f859d9872fbf9414990143478cb79929993d61c7cf5cb82a99cfd5b52a2dd4243371daec056e5e9239772921393d5b324d5b77e8a4d747320b3d97af0ddc2e99db590f8b4acb25d3b567bfc1e66324b361cbced023e19279fefae3d7dfca9219367282edac79923978e26cccb59b92f951d748b59d9664a6cf7172f75e2599cb8929f7729e48a68d46e71e7d074a66c98a751b83f64ae6fea3e297ef2a25d3cbd8d462ec24c96cddb5ff68c479c9bcf9f4ada64133c98cb29a62e7b84832272363e36edd91ccdfc62dd5b5bb49c6c179b1cf6a7fc95c4fcdc82d28918ca6aebea18999647cfd3605ef3b2499fca7afde57fd948c624cc928c6948c624cc928c6948c624cc9d084034d5ca7094d9af0a5897c9ae84f13bb69a28226ac69228a269ad0840b4da4d144179a584f13cf6862284d84d144354d4ca3894b34d19a263c69228b267ad2c4169a784d132369e2044dd4d1c41c9a48a4090d9a5841138f68c2982676d1c4279ab0a289489a684c13ce34914a13ba34e147134f6962084d1ca089ef343195262ed2442b9af0a0894c9a30a089cd345146132368e2384dd4d2c46c9a48a0890e34b19c261ed2443f9ad849131f6962024d9ca5894634e144132934d19926d6d144314d98d2c47e9af8461353682296265ad2c4629ac8a0097d9ad84413af68c292268ed1c41f9ab0a789789a684f13cb68228f268c6862074d7ca089f134718626546862014d24d344279a584b1345343198264269e22b4dd8d2440c4da8d2843b4ddca3891e34b191265ed284054d1ca5891a9ab0a389389a50a7091f9ac8a509439a08a689f734318e264ed344439a984f134934a143136b68a2902606d144084d7ca1091b9ab840132d68c28d26d269428f260269a29426cc69e2084dfca6895934718d26dad184374de4d0445f9a08a28977343196262268a2014d38d2c42d9ad0a689d5345140132634b18f26aa6862324d44d344739a70a589bb34d19d260268e2054d0ca789c334f18b2666d2c4559a50a3092f9ac8a6893e34b19d26ca69620c4d84d384324dcca3899b34a14513ab68e2094d0ca489bd345149139368e23c4d34a3894534718726bad1843f4d94d084194d1ca2899f4af5f7a5febefccff7e51f");
        let want: Vec<u8> = (0..4000).map(|i| ((i * 7 + i / 13) % 251) as u8).collect();
        let (out, used) = inflate(&comp, 8192).unwrap();
        assert_eq!(out, want);
        assert_eq!(used, comp.len());
    }

    #[test]
    fn gzip_with_filename_and_crc() {
        // Python gzip module, filename="hello.txt", mtime=0,
        // payload "gzip member one\n" x20.
        let gz = unhex("1f8b08080000000002ff68656c6c6f2e747874004bafca2c50c84dcd4d4a2d52c8cf4be54a1fe593c407004c1a81a640010000");
        let out = gunzip(&gz, 4096).unwrap();
        assert_eq!(out, b"gzip member one\n".repeat(20));
        // Corrupt one payload byte: CRC (or inflate) must reject it.
        let mut bad = gz.clone();
        bad[25] ^= 0xff;
        assert!(gunzip(&bad, 4096).is_err());
        // Concatenated members decompress as one stream.
        let mut two = gz.clone();
        two.extend_from_slice(&gz);
        assert_eq!(gunzip(&two, 4096).unwrap().len(), 640);
    }

    #[test]
    fn caps_and_truncation() {
        let comp = unhex("cb48cdc9c957c8402203128b8a13fd83155104a9220500");
        assert!(inflate(&comp, 10).is_err()); // output cap (zip bomb guard)
        assert!(inflate(&comp[..5], 1024).is_err()); // truncated
        assert!(inflate(&[0xff, 0xff, 0xff], 1024).is_err()); // reserved/garbage
        assert!(gunzip(&[0x1f, 0x8b], 1024).is_err());
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let _ = vec![0u8; 0];
    }
}
