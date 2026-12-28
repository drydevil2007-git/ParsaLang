//! Milestone 23: XZ decompressor (`.xz` container + LZMA2 filter
//! + LZMA range-coded payload), written from the format
//! specification for the package installer (`pkg.rs`): most real
//! distro `.deb` payloads are `data.tar.xz`, so this is the piece
//! that makes them readable in-kernel (milestone 19 could only do
//! gzip/uncompressed and rejected xz honestly).
//!
//! License note: original ParsaOS code written from the public
//! format descriptions (.xz file format, LZMA/LZMA2); no code was
//! copied from any other implementation. The only spec-derived
//! constants are the format's own numbers: magic bytes,
//! filter/check IDs, the CRC64 polynomial (ECMA-182, reflected),
//! and the SHA-256 constants (FIPS 180-4). See NOTICE.md.
//!
//! Pure `alloc`-only logic (no kernel state), like `inflate.rs`,
//! so it host-tests by inclusion (`tools/test_pkg_host.sh`).
//!
//! Supported:
//! - XZ streams: header/footer with CRC32, stream flags, block
//!   headers (optional compressed/uncompressed size fields, filter
//!   specs, header CRC32), block padding, index (record count,
//!   unpadded/uncompressed sizes, padding, CRC32) validated against
//!   the blocks actually decoded, stream padding, and concatenated
//!   streams.
//! - Check types: None, CRC32, CRC64 (the .deb default) and
//!   SHA-256, all verified over each block's uncompressed data.
//! - One filter per block: LZMA2 (0x21), including uncompressed
//!   chunks (with/without dictionary reset), LZMA chunks with all
//!   four reset types (none / state / state+props /
//!   state+props+dictionary), lc/lp/pb properties, and the LZMA
//!   end marker.
//! - Other filters (BCJ variants, delta, LZMA1, ...) and filter
//!   chains are rejected with an error naming the filter; reserved
//!   check IDs and reserved chunk controls are rejected too.
//!
//! Safety posture for untrusted input (same as `inflate.rs`): every
//! read is bounds-checked, corrupt input errors instead of
//! panicking, and the caller caps the total decompressed size
//! *before* allocation growth (a zip bomb errors at the cap, not
//! the 4 MiB heap). The dictionary is not allocated separately: it
//! is a history window over the output `Vec`, so a stream declaring
//! an 8 MiB dictionary (preset 6, the .deb default) or 64 MiB
//! (preset 9) decodes fine as long as the output fits the cap;
//! distances are validated against the declared dictionary size
//! and the bytes since the last dictionary reset. The practical
//! limit is the output cap (1 MiB in `pkg.rs`), not the dictionary
//! size. Probability models are heap-allocated (~28 KiB worst
//! case), not stack arrays.
//!
//! An LZMA2 chunk must be consumed exactly (range decoder reads
//! the whole compressed size, code register ends at zero), so
//! end-marker-terminated or padded chunks are rejected as
//! corrupt, like liblzma does.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::inflate::crc32;

type Res<T> = Result<T, String>;

fn err(msg: &str) -> String {
    String::from(msg)
}

/// XZ stream magic: FD 37 7A 58 5A 00.
pub(crate) const MAGIC: [u8; 6] = [0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00];

const FILTER_LZMA2: u64 = 0x21;

// ---------------------------------------------------------------------
// Checks (None / CRC32 / CRC64 / SHA-256)

/// Size of the Check field for a check ID, or an honest error for
/// reserved IDs (2, 3, 5..=9, 11..=15 are reserved by the spec for
/// future check types we do not implement).
fn check_size(id: u8) -> Res<usize> {
    match id {
        0 => Ok(0),   // None
        1 => Ok(4),   // CRC32
        4 => Ok(8),   // CRC64
        10 => Ok(32), // SHA-256
        other => Err(format!("xz: unsupported check type id {}", other)),
    }
}

const CRC64_TABLE: [u64; 256] = {
    // ECMA-182 polynomial, reflected form (spec constant).
    let mut table = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u64;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { 0xc96c_5795_d787_0f42 ^ (c >> 1) } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

fn crc64(data: &[u8]) -> u64 {
    let mut c = !0u64;
    for &b in data {
        c = CRC64_TABLE[((c ^ b as u64) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

/// SHA-256 (FIPS 180-4) over an in-memory slice; the block output
/// is already fully in RAM, so no streaming state is needed.
fn sha256(data: &[u8]) -> [u8; 32] {
    // Initial hash values: fractional parts of the square roots of
    // the first eight primes (FIPS 180-4 spec constants).
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a,
        0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    // Round constants: fractional parts of the cube roots of the
    // first 64 primes (FIPS 180-4 spec constants).
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    for block in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn verify_check(id: u8, stored: &[u8], data: &[u8]) -> Res<()> {
    let ok = match id {
        0 => true,
        1 => stored == crc32(data).to_le_bytes(),
        4 => stored == crc64(data).to_le_bytes(),
        10 => stored == sha256(data),
        _ => unreachable!(), // check_size already rejected other IDs
    };
    if ok {
        Ok(())
    } else {
        Err(err("xz: check mismatch (corrupt data)"))
    }
}

// ---------------------------------------------------------------------
// Variable-length integers: 7 bits per byte, little-endian groups,
// at most 9 bytes, minimal encoding (the final group must not be
// zero unless it is the only byte).

fn read_varint(data: &[u8], pos: &mut usize) -> Res<u64> {
    let mut value: u64 = 0;
    for i in 0..9 {
        let byte = *data
            .get(*pos)
            .ok_or_else(|| err("xz: truncated variable-length integer"))?;
        *pos += 1;
        if i == 8 && byte & 0x80 != 0 {
            return Err(err("xz: variable-length integer too long"));
        }
        value |= ((byte & 0x7f) as u64) << (7 * i);
        if byte & 0x80 == 0 {
            if i > 0 && byte == 0 {
                return Err(err("xz: non-minimal variable-length integer"));
            }
            return Ok(value);
        }
    }
    unreachable!()
}

fn read_u32le(data: &[u8], pos: usize) -> Res<u32> {
    let s = data
        .get(pos..pos + 4)
        .ok_or_else(|| err("xz: truncated stream"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

// ---------------------------------------------------------------------
// LZMA range decoder + probability models.
//
// Probabilities are 11-bit values (0..2048) starting at 1024 and
// adapted by 1/32 toward the decoded bit. The range coder keeps
// `range` normalized to >= 2^24 by shifting in fresh input bytes.

struct RangeDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    range: u32,
    code: u32,
}

impl<'a> RangeDecoder<'a> {
    fn new(data: &'a [u8]) -> Res<Self> {
        if data.len() < 5 {
            return Err(err("xz: truncated LZMA chunk"));
        }
        if data[0] != 0 {
            return Err(err("xz: LZMA chunk does not start with a zero byte"));
        }
        let code = u32::from_be_bytes([data[1], data[2], data[3], data[4]]);
        Ok(RangeDecoder { data, pos: 5, range: 0xffff_ffff, code })
    }

    fn normalize(&mut self) -> Res<()> {
        if self.range < 0x0100_0000 {
            let byte = *self
                .data
                .get(self.pos)
                .ok_or_else(|| err("xz: truncated LZMA chunk"))?;
            self.pos += 1;
            self.range <<= 8;
            self.code = (self.code << 8) | byte as u32;
        }
        Ok(())
    }

    fn bit(&mut self, prob: &mut u16) -> Res<u32> {
        let bound = (self.range >> 11) * (*prob as u32);
        let bit = if self.code < bound {
            self.range = bound;
            *prob += (2048 - *prob) >> 5;
            0
        } else {
            self.code -= bound;
            self.range -= bound;
            *prob -= *prob >> 5;
            1
        };
        self.normalize()?;
        Ok(bit)
    }

    /// Decode `n` bits with equal probability (distance footer
    /// bits for large slots).
    fn direct_bits(&mut self, n: u32) -> Res<u64> {
        let mut value: u64 = 0;
        for _ in 0..n {
            self.range >>= 1;
            value <<= 1;
            if self.code >= self.range {
                self.code -= self.range;
                value |= 1;
            }
            self.normalize()?;
        }
        Ok(value)
    }
}

/// Bit-tree decode (most-significant bit first): `probs` is indexed
/// by the partial tree node `m` (1-based), so it must hold at least
/// `1 << bits` entries.
fn tree_decode(rc: &mut RangeDecoder, probs: &mut [u16], bits: u32) -> Res<u32> {
    let mut m: usize = 1;
    for _ in 0..bits {
        m = (m << 1) | rc.bit(&mut probs[m])? as usize;
    }
    Ok((m - (1usize << bits)) as u32)
}

/// Reverse bit-tree decode (least-significant bit first), used for
/// distance footer/align bits. `probs` is the segment for this
/// tree; node `m` lives at `probs[m - 1]` within the segment.
fn reverse_tree_decode(rc: &mut RangeDecoder, probs: &mut [u16], bits: u32) -> Res<u32> {
    let mut m: usize = 1;
    let mut value: u32 = 0;
    for i in 0..bits {
        let bit = rc.bit(&mut probs[m - 1])?;
        m = (m << 1) | bit as usize;
        value |= bit << i;
    }
    Ok(value)
}

/// Length coder (match length and rep-match length have separate
/// instances): a choice bit selects the low (3-bit, per position
/// state), mid (3-bit, per position state) or high (8-bit) coder.
/// Decoded values are length-2, in 0..=271.
struct LenCoder {
    choice: u16,
    choice2: u16,
    low: [u16; 16 * 8],
    mid: [u16; 16 * 8],
    high: [u16; 256],
}

impl LenCoder {
    fn new() -> Self {
        LenCoder {
            choice: 1024,
            choice2: 1024,
            low: [1024; 16 * 8],
            mid: [1024; 16 * 8],
            high: [1024; 256],
        }
    }

    fn reset(&mut self) {
        *self = LenCoder::new();
    }

    fn decode(&mut self, rc: &mut RangeDecoder, pos_state: usize) -> Res<u32> {
        if rc.bit(&mut self.choice)? == 0 {
            tree_decode(rc, &mut self.low[pos_state * 8..pos_state * 8 + 8], 3)
        } else if rc.bit(&mut self.choice2)? == 0 {
            Ok(8 + tree_decode(rc, &mut self.mid[pos_state * 8..pos_state * 8 + 8], 3)?)
        } else {
            Ok(16 + tree_decode(rc, &mut self.high, 8)?)
        }
    }
}

/// LZMA decoder state: probability models, the 12-state machine,
/// the four recent distances (0-based: actual distance = rep + 1),
/// lc/lp/pb properties, and where the current dictionary starts
/// inside the output buffer.
struct Lzma {
    is_match: [u16; 12 * 16],
    is_rep: [u16; 12],
    is_rep_g0: [u16; 12],
    is_rep_g1: [u16; 12],
    is_rep_g2: [u16; 12],
    is_rep_long: [u16; 12 * 16],
    pos_slot: [u16; 4 * 64],
    /// Distance footer probabilities for slots 4..=13; the segment
    /// for a slot starts at (base - slot) and holds 2^footer - 1
    /// entries (114 total across all slots).
    spec_pos: [u16; 114],
    align: [u16; 16],
    match_len: LenCoder,
    rep_len: LenCoder,
    /// Literal coders: 1 << (lc+lp) contexts of 0x300 probs each.
    literal: Vec<u16>,
    state: usize,
    reps: [u32; 4],
    lc: u32,
    lp: u32,
    pb: u32,
    dict_start: usize,
}

impl Lzma {
    fn new() -> Self {
        Lzma {
            is_match: [1024; 12 * 16],
            is_rep: [1024; 12],
            is_rep_g0: [1024; 12],
            is_rep_g1: [1024; 12],
            is_rep_g2: [1024; 12],
            is_rep_long: [1024; 12 * 16],
            pos_slot: [1024; 4 * 64],
            spec_pos: [1024; 114],
            align: [1024; 16],
            match_len: LenCoder::new(),
            rep_len: LenCoder::new(),
            literal: alloc::vec![1024; 0x300],
            state: 0,
            reps: [0; 4],
            lc: 3,
            lp: 0,
            pb: 2,
            dict_start: 0,
        }
    }

    /// State reset (LZMA2 reset types 1-3): probabilities, state
    /// machine and recent distances restart; the dictionary and
    /// (unless new properties are given) lc/lp/pb are kept.
    fn reset_state(&mut self, props: Option<(u32, u32, u32)>) {
        if let Some((lc, lp, pb)) = props {
            self.lc = lc;
            self.lp = lp;
            self.pb = pb;
        }
        self.is_match = [1024; 12 * 16];
        self.is_rep = [1024; 12];
        self.is_rep_g0 = [1024; 12];
        self.is_rep_g1 = [1024; 12];
        self.is_rep_g2 = [1024; 12];
        self.is_rep_long = [1024; 12 * 16];
        self.pos_slot = [1024; 4 * 64];
        self.spec_pos = [1024; 114];
        self.align = [1024; 16];
        self.match_len.reset();
        self.rep_len.reset();
        self.literal = alloc::vec![1024; (1usize << (self.lc + self.lp)) * 0x300];
        self.state = 0;
        self.reps = [0; 4];
    }

    /// Copy `len` bytes from `dist0 + 1` bytes back in the output
    /// (overlapping copies repeat, as in DEFLATE). Validates the
    /// distance against the declared dictionary size and the bytes
    /// produced since the last dictionary reset.
    fn copy_match(
        &self,
        out: &mut Vec<u8>,
        dist0: u32,
        len: usize,
        chunk_remaining: usize,
        dict_size: u64,
    ) -> Res<()> {
        if len > chunk_remaining {
            return Err(err("xz: match overruns LZMA2 chunk unpacked size"));
        }
        if dist0 as u64 + 1 > dict_size {
            return Err(err("xz: match distance beyond dictionary size"));
        }
        let dict_pos = out.len() - self.dict_start;
        if dist0 as usize >= dict_pos {
            return Err(err("xz: match distance too far back"));
        }
        let start = out.len() - dist0 as usize - 1;
        for k in 0..len {
            let b = out[start + k];
            out.push(b);
        }
        Ok(())
    }

    /// Decode one LZMA symbol (literal, match, rep match, short
    /// rep) appending to `out`, or report the end marker.
    /// `chunk_remaining` is how many bytes this LZMA2 chunk must
    /// still produce; the caller has already cap-checked the whole
    /// chunk, so appends here cannot exceed the output cap.
    fn symbol(
        &mut self,
        rc: &mut RangeDecoder,
        out: &mut Vec<u8>,
        chunk_remaining: usize,
        dict_size: u64,
    ) -> Res<bool> {
        // Returns Ok(true) on the end marker.
        let dict_pos = out.len() - self.dict_start;
        let pos_state = dict_pos & ((1usize << self.pb) - 1);
        let state = self.state;
        if rc.bit(&mut self.is_match[state * 16 + pos_state])? == 0 {
            // Literal. Context: low lp bits of dictionary position
            // and high lc bits of the previous byte.
            let prev = if dict_pos > 0 { out[out.len() - 1] } else { 0 };
            let context = ((dict_pos & ((1usize << self.lp) - 1)) << self.lc)
                + ((prev as usize) >> (8 - self.lc));
            let probs = &mut self.literal[context * 0x300..context * 0x300 + 0x300];
            let mut symbol: usize = 1;
            if state >= 7 {
                // Literal after a match: decode against the byte
                // the match would have copied ("matched byte")
                // until the first differing bit.
                let rep0 = self.reps[0] as usize;
                if rep0 >= dict_pos {
                    return Err(err("xz: match distance too far back"));
                }
                let mut match_byte = out[out.len() - rep0 - 1];
                loop {
                    let match_bit = (match_byte >> 7) as u32;
                    match_byte <<= 1;
                    let bit = rc.bit(&mut probs[0x100 + (match_bit as usize) * 0x100 + symbol])?;
                    symbol = (symbol << 1) | bit as usize;
                    if match_bit != bit || symbol >= 0x100 {
                        break;
                    }
                }
            }
            while symbol < 0x100 {
                let bit = rc.bit(&mut probs[symbol])?;
                symbol = (symbol << 1) | bit as usize;
            }
            out.push((symbol - 0x100) as u8);
            self.state = if state < 4 {
                0
            } else if state < 10 {
                state - 3
            } else {
                state - 6
            };
            return Ok(false);
        }
        // Match of some kind.
        if rc.bit(&mut self.is_rep[state])? == 1 {
            // Rep match: reuse a recent distance.
            if rc.bit(&mut self.is_rep_g0[state])? == 0 {
                if rc.bit(&mut self.is_rep_long[state * 16 + pos_state])? == 0 {
                    // Short rep: one byte from rep0.
                    self.state = if state < 7 { 9 } else { 11 };
                    let dist0 = self.reps[0];
                    self.copy_match(out, dist0, 1, chunk_remaining, dict_size)?;
                    return Ok(false);
                }
                let len = self.rep_len.decode(rc, pos_state)? as usize + 2;
                self.state = if state < 7 { 8 } else { 11 };
                let dist0 = self.reps[0];
                self.copy_match(out, dist0, len, chunk_remaining, dict_size)?;
                return Ok(false);
            }
            let dist0 = if rc.bit(&mut self.is_rep_g1[state])? == 0 {
                let d = self.reps[1];
                self.reps[1] = self.reps[0];
                self.reps[0] = d;
                d
            } else if rc.bit(&mut self.is_rep_g2[state])? == 0 {
                let d = self.reps[2];
                self.reps[2] = self.reps[1];
                self.reps[1] = self.reps[0];
                self.reps[0] = d;
                d
            } else {
                let d = self.reps[3];
                self.reps[3] = self.reps[2];
                self.reps[2] = self.reps[1];
                self.reps[1] = self.reps[0];
                self.reps[0] = d;
                d
            };
            let len = self.rep_len.decode(rc, pos_state)? as usize + 2;
            self.state = if state < 7 { 8 } else { 11 };
            self.copy_match(out, dist0, len, chunk_remaining, dict_size)?;
            return Ok(false);
        }
        // New match: length, then distance slot + footer bits.
        let len_code = self.match_len.decode(rc, pos_state)?;
        let len = len_code as usize + 2;
        let len_state = core::cmp::min(len_code, 3) as usize;
        let slot = tree_decode(
            rc,
            &mut self.pos_slot[len_state * 64..len_state * 64 + 64],
            6,
        )?;
        let dist0: u64 = if slot < 4 {
            slot as u64
        } else {
            let footer = (slot >> 1) - 1;
            let base = (2u64 + (slot & 1) as u64) << footer;
            if slot < 14 {
                let segment = (base as usize - slot as usize)..(base as usize - slot as usize + (1usize << footer) - 1);
                base + reverse_tree_decode(rc, &mut self.spec_pos[segment], footer)? as u64
            } else {
                base + (rc.direct_bits(footer - 4)? << 4)
                    + reverse_tree_decode(rc, &mut self.align, 4)? as u64
            }
        };
        if dist0 == 0xffff_ffff {
            // End marker: a match with the all-ones distance.
            return Ok(true);
        }
        if dist0 > u32::MAX as u64 {
            return Err(err("xz: match distance too large"));
        }
        self.reps[3] = self.reps[2];
        self.reps[2] = self.reps[1];
        self.reps[1] = self.reps[0];
        self.reps[0] = dist0 as u32;
        self.state = if state < 7 { 7 } else { 10 };
        self.copy_match(out, dist0 as u32, len, chunk_remaining, dict_size)?;
        Ok(false)
    }
}

/// Decode LZMA properties byte: (pb * 5 + lp) * 9 + lc, with
/// lc + lp <= 4. Values above 224 are reserved.
fn parse_props(byte: u8) -> Res<(u32, u32, u32)> {
    if byte > 224 {
        return Err(err("xz: invalid LZMA properties byte"));
    }
    let lc = (byte % 9) as u32;
    let rest = byte / 9;
    let lp = (rest % 5) as u32;
    let pb = (rest / 5) as u32;
    if lc + lp > 4 {
        return Err(err("xz: invalid LZMA lc/lp properties"));
    }
    Ok((lc, lp, pb))
}

/// Decode one block's LZMA2 stream starting at `*pos`, appending
/// to `out` (cap-checked against `cap` total output bytes).
/// Advances `*pos` past the LZMA2 end marker byte (0x00).
fn decode_lzma2(
    data: &[u8],
    pos: &mut usize,
    out: &mut Vec<u8>,
    cap: usize,
    dict_size: u64,
) -> Res<()> {
    let mut lzma = Box::new(Lzma::new());
    lzma.dict_start = out.len();
    let mut dict_reset_done = false;
    let mut props_set = false;
    // The first LZMA chunk, and any LZMA chunk following an
    // uncompressed chunk, must reset the LZMA state.
    let mut state_reset_needed = true;
    loop {
        let control = *data
            .get(*pos)
            .ok_or_else(|| err("xz: truncated LZMA2 stream"))?;
        *pos += 1;
        match control {
            0x00 => {
                if !dict_reset_done {
                    return Err(err("xz: LZMA2 stream has no dictionary reset"));
                }
                return Ok(());
            }
            0x01 | 0x02 => {
                // Uncompressed chunk: 16-bit big-endian size-1.
                let hdr = data
                    .get(*pos..*pos + 2)
                    .ok_or_else(|| err("xz: truncated LZMA2 uncompressed chunk"))?;
                let size = ((hdr[0] as usize) << 8 | hdr[1] as usize) + 1;
                *pos += 2;
                let body = data
                    .get(*pos..*pos + size)
                    .ok_or_else(|| err("xz: truncated LZMA2 uncompressed chunk"))?;
                if out.len() + size > cap {
                    return Err(err("xz: decompressed size exceeds limit"));
                }
                if control == 0x01 {
                    lzma.dict_start = out.len();
                    dict_reset_done = true;
                } else if !dict_reset_done {
                    return Err(err(
                        "xz: first LZMA2 chunk does not reset the dictionary",
                    ));
                }
                out.extend_from_slice(body);
                *pos += size;
                state_reset_needed = true;
            }
            0x03..=0x7f => {
                return Err(format!(
                    "xz: reserved LZMA2 chunk control byte {:#04x}",
                    control
                ));
            }
            _ => {
                // LZMA chunk: unpacked size (5 high bits in the
                // control byte), compressed size, optional props.
                let hdr = data
                    .get(*pos..*pos + 4)
                    .ok_or_else(|| err("xz: truncated LZMA2 chunk header"))?;
                let unpacked = (((control & 0x1f) as usize) << 16
                    | (hdr[0] as usize) << 8
                    | hdr[1] as usize)
                    + 1;
                let compressed = ((hdr[2] as usize) << 8 | hdr[3] as usize) + 1;
                *pos += 4;
                let reset = (control >> 5) & 0x03;
                let props = if reset >= 2 {
                    let byte = *data
                        .get(*pos)
                        .ok_or_else(|| err("xz: truncated LZMA2 chunk header"))?;
                    *pos += 1;
                    Some(parse_props(byte)?)
                } else {
                    None
                };
                match reset {
                    0 => {
                        if state_reset_needed {
                            return Err(err("xz: LZMA2 chunk missing state reset"));
                        }
                    }
                    1 => lzma.reset_state(None),
                    2 => lzma.reset_state(props),
                    _ => {
                        lzma.reset_state(props);
                        lzma.dict_start = out.len();
                        dict_reset_done = true;
                    }
                }
                if props.is_some() {
                    props_set = true;
                }
                if !dict_reset_done {
                    return Err(err(
                        "xz: first LZMA2 chunk does not reset the dictionary",
                    ));
                }
                if !props_set {
                    return Err(err("xz: LZMA2 chunk before properties are set"));
                }
                if out.len() + unpacked > cap {
                    return Err(err("xz: decompressed size exceeds limit"));
                }
                let chunk = data
                    .get(*pos..*pos + compressed)
                    .ok_or_else(|| err("xz: truncated LZMA2 chunk"))?;
                *pos += compressed;
                let mut rc = RangeDecoder::new(chunk)?;
                let chunk_start = out.len();
                while out.len() - chunk_start < unpacked {
                    let remaining = unpacked - (out.len() - chunk_start);
                    if lzma.symbol(&mut rc, out, remaining, dict_size)? {
                        return Err(err(
                            "xz: LZMA end marker before chunk unpacked size reached",
                        ));
                    }
                }
                if rc.pos != compressed || rc.code != 0 {
                    return Err(err("xz: LZMA2 chunk not consumed exactly (corrupt data)"));
                }
                state_reset_needed = false;
            }
        }
    }
}

// ---------------------------------------------------------------------
// XZ container: stream header, blocks, index, stream footer.

fn filter_name(id: u64) -> String {
    match id {
        0x03 => String::from("delta"),
        0x04 => String::from("BCJ x86"),
        0x05 => String::from("BCJ PowerPC"),
        0x06 => String::from("BCJ IA-64"),
        0x07 => String::from("BCJ ARM"),
        0x08 => String::from("BCJ ARM-Thumb"),
        0x09 => String::from("BCJ SPARC"),
        0x0a => String::from("BCJ ARM64"),
        0x21 => String::from("LZMA2"),
        0x4000_0000_0000_0001 => String::from("LZMA1"),
        other => format!("filter {:#x}", other),
    }
}

struct BlockRecord {
    unpadded: u64,
    uncompressed: u64,
}

/// Decode one XZ stream starting at `*pos` (which must point at
/// the stream magic), appending to `out`.
fn decode_stream(data: &[u8], pos: &mut usize, out: &mut Vec<u8>, cap: usize) -> Res<()> {
    let header = data
        .get(*pos..*pos + 12)
        .ok_or_else(|| err("xz: truncated stream header"))?;
    if header[..6] != MAGIC {
        return Err(err("xz: bad magic"));
    }
    let flags = [header[6], header[7]];
    if flags[0] != 0 || flags[1] & 0xf0 != 0 {
        return Err(err("xz: reserved stream flag bits set"));
    }
    if crc32(&flags) != read_u32le(data, *pos + 8)? {
        return Err(err("xz: stream header CRC32 mismatch"));
    }
    let check_id = flags[1] & 0x0f;
    let check_len = check_size(check_id)?;
    *pos += 12;

    let mut records: Vec<BlockRecord> = Vec::new();
    loop {
        let indicator = *data
            .get(*pos)
            .ok_or_else(|| err("xz: truncated stream (no index)"))?;
        if indicator == 0 {
            break; // index starts here
        }
        // Block header: (indicator + 1) * 4 bytes including the
        // indicator and a trailing CRC32.
        let block_start = *pos;
        let header_len = (indicator as usize + 1) * 4;
        let block_header = data
            .get(block_start..block_start + header_len)
            .ok_or_else(|| err("xz: truncated block header"))?;
        if header_len < 8 {
            return Err(err("xz: block header too small"));
        }
        if crc32(&block_header[..header_len - 4])
            != read_u32le(data, block_start + header_len - 4)?
        {
            return Err(err("xz: block header CRC32 mismatch"));
        }
        let block_flags = block_header[1];
        if block_flags & 0x3c != 0 {
            return Err(err("xz: reserved block flag bits set"));
        }
        let num_filters = (block_flags & 0x03) as usize + 1;
        // Parse inside the header, bounded before its CRC32.
        let inner = &block_header[..header_len - 4];
        let mut p = 2usize;
        let compressed_size = if block_flags & 0x40 != 0 {
            Some(read_varint(inner, &mut p)?)
        } else {
            None
        };
        let uncompressed_size = if block_flags & 0x80 != 0 {
            Some(read_varint(inner, &mut p)?)
        } else {
            None
        };
        let mut dict_size: Option<u64> = None;
        for _ in 0..num_filters {
            let id = read_varint(inner, &mut p)?;
            let props_len = read_varint(inner, &mut p)? as usize;
            let props = inner
                .get(p..p + props_len)
                .ok_or_else(|| err("xz: truncated filter properties"))?;
            p += props_len;
            if id != FILTER_LZMA2 {
                return Err(format!(
                    "xz: {} filter not supported (only LZMA2)",
                    filter_name(id)
                ));
            }
            if dict_size.is_some() {
                return Err(err("xz: multiple LZMA2 filters not supported"));
            }
            if props_len != 1 {
                return Err(err("xz: bad LZMA2 filter properties size"));
            }
            let prop = props[0];
            if prop > 40 {
                return Err(err("xz: invalid LZMA2 dictionary size property"));
            }
            dict_size = Some(if prop == 40 {
                0xffff_ffff
            } else {
                (2u64 + (prop & 1) as u64) << (prop / 2 + 11)
            });
        }
        // Remaining header bytes before the CRC32 are zero padding.
        if inner[p..].iter().any(|&b| b != 0) {
            return Err(err("xz: non-zero block header padding"));
        }
        let dict_size = dict_size.ok_or_else(|| err("xz: block has no LZMA2 filter"))?;
        if let Some(size) = uncompressed_size {
            if size > (cap - out.len()) as u64 {
                return Err(err("xz: decompressed size exceeds limit"));
            }
        }
        *pos += header_len;
        let compressed_start = *pos;
        let block_out_start = out.len();
        decode_lzma2(data, pos, out, cap, dict_size)?;
        let compressed_len = *pos - compressed_start;
        if let Some(size) = compressed_size {
            if size != compressed_len as u64 {
                return Err(err("xz: block compressed size mismatch"));
            }
        }
        let block_out_len = out.len() - block_out_start;
        if let Some(size) = uncompressed_size {
            if size != block_out_len as u64 {
                return Err(err("xz: block uncompressed size mismatch"));
            }
        }
        // Block padding: zeros aligning the block (header +
        // compressed data) to a multiple of four bytes.
        let padding = (-((*pos - block_start) as isize)).rem_euclid(4) as usize;
        let pad = data
            .get(*pos..*pos + padding)
            .ok_or_else(|| err("xz: truncated block padding"))?;
        if pad.iter().any(|&b| b != 0) {
            return Err(err("xz: non-zero block padding"));
        }
        *pos += padding;
        let stored_check = data
            .get(*pos..*pos + check_len)
            .ok_or_else(|| err("xz: truncated block check"))?;
        verify_check(check_id, stored_check, &out[block_out_start..])?;
        *pos += check_len;
        records.push(BlockRecord {
            unpadded: (header_len + compressed_len + check_len) as u64,
            uncompressed: block_out_len as u64,
        });
        if records.len() > 1024 {
            return Err(err("xz: too many blocks"));
        }
    }

    // Index: indicator (0x00, already peeked), record count,
    // records, zero padding to a multiple of four, CRC32.
    let index_start = *pos;
    *pos += 1;
    let count = read_varint(data, pos)?;
    if count != records.len() as u64 {
        return Err(err("xz: index record count does not match block count"));
    }
    for record in &records {
        let unpadded = read_varint(data, pos)?;
        let uncompressed = read_varint(data, pos)?;
        if unpadded != record.unpadded || uncompressed != record.uncompressed {
            return Err(err("xz: index record does not match block"));
        }
    }
    let index_padding = (-((*pos - index_start) as isize)).rem_euclid(4) as usize;
    let pad = data
        .get(*pos..*pos + index_padding)
        .ok_or_else(|| err("xz: truncated index padding"))?;
    if pad.iter().any(|&b| b != 0) {
        return Err(err("xz: non-zero index padding"));
    }
    *pos += index_padding;
    if crc32(&data[index_start..*pos]) != read_u32le(data, *pos)? {
        return Err(err("xz: index CRC32 mismatch"));
    }
    *pos += 4;
    let index_len = *pos - index_start;

    // Stream footer: CRC32, backward size, flags, "YZ".
    let footer = data
        .get(*pos..*pos + 12)
        .ok_or_else(|| err("xz: truncated stream footer"))?;
    if footer[10..12] != *b"YZ" {
        return Err(err("xz: bad stream footer magic"));
    }
    if crc32(&footer[4..10]) != read_u32le(data, *pos)? {
        return Err(err("xz: stream footer CRC32 mismatch"));
    }
    let backward = read_u32le(data, *pos + 4)? as u64;
    if (backward + 1) * 4 != index_len as u64 {
        return Err(err("xz: stream footer backward size mismatch"));
    }
    if footer[8] != flags[0] || footer[9] != flags[1] {
        return Err(err("xz: stream footer flags do not match header"));
    }
    *pos += 12;
    Ok(())
}

/// Decompress an XZ stream (or several concatenated streams,
/// separated by optional stream padding: zero bytes in a multiple
/// of four). `cap` bounds the total decompressed size.
pub(crate) fn unxz(data: &[u8], cap: usize) -> Res<Vec<u8>> {
    if data.is_empty() {
        return Err(err("xz: empty input"));
    }
    let mut out: Vec<u8> = Vec::new();
    let mut pos = 0usize;
    let mut streams = 0usize;
    loop {
        decode_stream(data, &mut pos, &mut out, cap)?;
        streams += 1;
        if streams > 1024 {
            return Err(err("xz: too many concatenated streams"));
        }
        // Stream padding: zero bytes, count a multiple of four,
        // then either EOF or the next stream.
        let pad_start = pos;
        while pos < data.len() && data[pos] == 0 {
            pos += 1;
        }
        if (pos - pad_start) % 4 != 0 {
            return Err(err("xz: stream padding is not a multiple of four"));
        }
        if pos >= data.len() {
            return Ok(out);
        }
        if data[pos..].starts_with(&MAGIC) {
            continue;
        }
        return Err(err("xz: trailing garbage after stream"));
    }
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

    // Fixtures below were generated with python3's lzma module
    // (FORMAT_XZ) unless a comment says "crafted": crafted streams
    // were assembled byte-wise in python from real lzma output and
    // verified to decompress with python's lzma before embedding.

    #[test]
    fn empty_and_hello_presets_and_checks() {
        // Empty input, preset 6, CRC64: header + index + footer,
        // no blocks at all.
        let empty = unhex("fd377a585a000004e6d6b446000000001cdf44211fb6f37d010000000004595a");
        assert_eq!(unxz(&empty, 0).unwrap(), b"");
        // "hello hello hello ParsaOS!\n" x4, preset 6 (8 MiB
        // dictionary declared, decoded via the output window),
        // CRC64 check (the .deb default).
        let hello = b"hello hello hello ParsaOS!\n".repeat(4);
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e0006b00185d00341949ee8de95095dd6812a03307f90eb1",
            "b8f20b42192000001fffa86054cbd0380001346caf6ba8df1fb6f37d010000000004595a"
        )), 4096).unwrap(), hello);
        // Preset 0, no check.
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000000ff12d941020021010c0000008f98419ce0006b00185d00341949db855c67843c8855a878eba90050",
            "93c75953d408000000012c6cf6f3b35d06729e7a010000000000595a"
        )), 4096).unwrap(), hello);
        // Preset 9 (64 MiB dictionary declared), CRC32 check.
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a0000016922de36020021011c00000010cf58cce0006b00185d00341949ee8de95095dd6812a03307f90eb1",
            "b8f20b4219200000918545ce0001306cabaec4bb9042990d010000000001595a"
        )), 4096).unwrap(), hello);
        // SHA-256 check; tiny input is one uncompressed chunk.
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a00000ae1fb0ca10200210116000000742fe5a301000468656c6c6f000000002cf24dba5fb0a30e26e83b2a",
            "c5b9e29e1b161e5c1fa7425e73043362938b9824000135051283ddf2189b4b9a01000000000a595a"
        )), 4096).unwrap(), b"hello");
        assert_eq!(crc64(b"123456789"), 0x995d_c9bb_df19_39fa);
        assert_eq!(
            sha256(b"abc"),
            unhex("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
                .as_slice()
        );
    }

    #[test]
    fn custom_props_and_patterns() {
        // lc=0 lp=2 pb=0, 4 KiB dictionary, CRC32; data is
        // bytes 0..=255 repeated twice.
        let want: Vec<u8> = (0..512).map(|i| (i % 256) as u8).collect();
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a0000016922de360200210100000000372797d6e001ff01081200000042444581950f4273c429d2fdf18ba8",
            "839eb0aa30750b1ef39366b417f900b49e789e98bc474382f928cfe37622c25a86fb9b7913476677a1a69ed85abc425d",
            "44e56ae701cdffff41b6f8645d9fa08c942f723af175ecfe0679cfc7b4656dae93994d644313bde273f3b279af54c902",
            "bc44ec965448bd014318dcb27589697509c4131d765bdbc2851cf0ef963f4143b91c314cc0a2df326a7ab3a90bfe8577",
            "85d58fe2d092531d0e495056c315faf9e8816ea81875b62956c155201353f5f807381760ff183a2c77456fb4a387347c",
            "bb0ff3783958d4a017faf7e2e5b732f207c59d4ba29aa5dd200dcd2df2dfff258e827c3c63d8a3fc1414ad42cd2da697",
            "488322e15b0000007635611c0001a00280040000b488d94a3e300d8b020000000001595a"
        )), 4096).unwrap(), want);
        // lc=4 lp=0 pb=4, 1 MiB dictionary, CRC64.
        let want = b"abcdefghij klmnop qrstuv wxyz 0123456789 ".repeat(60);
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210110000000a8708e86e0099b003eb800309888983ea35b9e19c27a789470514669",
            "60c9bc700edc6cfb85ea3b221009e6e2ec9715cabb2837a7b141468560680c1b6f255f96bb72974bc445c91e00000000",
            "57ac7f8fbbe9e53100015a9c130000002ccd1a38b1c467fb020000000004595a"
        )), 8192).unwrap(), want);
        // Long matches / high length coder: 10000 x 'a' plus
        // "ParsaOS!" x500.
        let mut want = vec![b'a'; 10000];
        want.extend_from_slice(&b"ParsaOS!".repeat(500));
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e036af003f5d0030effbbffea3b15ee5f83fb2aa2655f868",
            "704170150f8dfd1e4c1b8a42b719f4691871ae662386bd470439c175325d223b0b34edcfc56edaca2f4d58f038000000",
            "6080787ec55716ef00015bb06d000000230b977cb1c467fb020000000004595a"
        )), 20000).unwrap(), want);
        // Phrase repeats at a distance (spec-pos/align distance
        // decoding, rep matches): paragraph x3, 500 filler bytes
        // (i*13 mod 251), paragraph x3, "tail tail tail" x20.
        let para = b"ParsaOS package installer: the quick brown fox jumps over the lazy dog 0123456789. ";
        let mut want = para.repeat(3);
        want.extend((0..500).map(|i| ((i * 13) % 251) as u8));
        want.extend_from_slice(&para.repeat(3));
        want.extend_from_slice(&b"tail tail tail".repeat(20));
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e004fd014a5d0028184a475c0add6baf3c24056011f54d56",
            "94b082ef238c632d4f541ca62121732d4e5773d8abf7bef4bedd8a2669c982264c838dae25a0716217a2f66efd679de7",
            "d44bb7607694c37e451e65ffe067382f40537363386aa6d034f556d51a01c5e8ba25eaff6676e6437cd6a39c8d920809",
            "cb80c826a34ad40a92ef7631423ce7db412b503d1938949d80cd0b39f7208797f9a0db57c8648bb48e8ed9f7970c22ae",
            "f69d94c5ebc8cf8e30f00a2dc9583c62353a93b7a4bdfba10dc3a5872fc4c22dac5ef043fbb55faf84dd17d4a72c8d9c",
            "dc71bffe61c7a4419ba2b63a988e3a5b4448972faaa1178a6914f5e6c616537449a1a819a971a172dce9a9a8aa618376",
            "cb3e28f92e4eb5ef57a49d7eb19129d217a3f6f24174c7cd44ed3a2e8ddee91d46809d94b59f628367a2f86866341c3a",
            "10b73b4bdfc1931066b95888c64dbd3902037df02fe6f54de0000000a2ca2bba0adda0210001e602fe0900003925e010",
            "b1c467fb020000000004595a"
        )), 8192).unwrap(), want);
    }

    #[test]
    fn random_incompressible_uncompressed_chunk() {
        // 128 bytes from python random.Random(42), preset 0: the
        // encoder stores them in an uncompressed LZMA2 chunk.
        let want = unhex("390c8c7d7247342cd8100f2f6f770d65d670e58e0351d8ae8e4f6eac342fc231b7b08716eb3fc12896b96223177494287733c28ee8ba53bdb56b8824577d53ecc28a70a61c7510a1cd89216ca16cffcaea4987477e86dbccb97046fc2e18384e51d820c5c3ef80053a88ae3996de50e801865b3698654ebf5200a5fa0939b99d");
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b446020021010c0000008f98419c01007f390c8c7d7247342cd8100f2f6f770d65d670e58e03",
            "51d8ae8e4f6eac342fc231b7b08716eb3fc12896b96223177494287733c28ee8ba53bdb56b8824577d53ecc28a70a61c",
            "7510a1cd89216ca16cffcaea4987477e86dbccb97046fc2e18384e51d820c5c3ef80053a88ae3996de50e801865b3698",
            "654ebf5200a5fa0939b99d00439ef27e87d8704800019801800100004fb59be3b1c467fb020000000004595a"
        )), 4096).unwrap(), want);
    }

    #[test]
    fn crafted_block_sizes_and_multiblock() {
        // Crafted: block header carries both compressed-size and
        // uncompressed-size fields (flags 0xc0); payload is the
        // preset-6 hello stream's block. Verified with python.
        let hello = b"hello hello hello ParsaOS!\n".repeat(4);
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b44602c0206c210116005ecfa0b5e0006b00185d00341949ee8de95095dd6812a03307f90eb1",
            "b8f20b42192000001fffa86054cbd0380001346caf6ba8df1fb6f37d010000000004595a"
        )), 4096).unwrap(), hello);
        // Crafted: two blocks in one stream, index with two
        // records. Verified with python.
        let mut want = b"first block contents, first block contents! ".repeat(4);
        want.extend_from_slice(&b"second block here; second block here; 12345 ".repeat(4));
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e000af00215d00331a4aac0c72bf6669a5658b364014fd7e",
            "f152ad2d16d16b329c208ae3b5b6e68000000000befacf8b53a3946b0200210116000000742fe5a3e000af00235d0039",
            "994891b1699607b5f11eba3fc6a3f43b1cf8fb74e73b149ee17eeb77b7db94b3270000004c81e6ff95af7bf300023db0",
            "013fb001c189d75eb1c467fb020000000004595a"
        )), 4096).unwrap(), want);
    }

    #[test]
    fn crafted_chunk_resets() {
        // Crafted by splicing real LZMA2 chunk payloads (lc=0,
        // lp=0, pb=2) and rewriting only the reset bits; verified
        // with python. Sequence: uncompressed chunk with
        // dictionary reset, LZMA chunk reset 2 (state+props),
        // uncompressed chunk without dictionary reset, LZMA
        // chunks reset 1 (state) twice, uncompressed chunk with
        // dictionary reset, LZMA chunk reset 2.
        let mut want = b"ABCD".repeat(5);
        want.extend_from_slice(&b"hello reset two! ".repeat(4));
        want.extend_from_slice(&b"WXYZ".repeat(5));
        want.extend_from_slice(&b"state reset one! ".repeat(4));
        want.extend_from_slice(&b"another reset!! ".repeat(4));
        want.extend_from_slice(&b"dict reset!! ".repeat(4));
        want.extend_from_slice(&b"final chunk! ".repeat(4));
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a30100134142434441424344414243444142434441424344c0",
            "004300185a003419a4206e915f699866e1c71a1f177439e9cbf8f00000000200135758595a5758595a5758595a575859",
            "5a5758595aa00043001800399db7c32ecf13facc650a81189bf4c6325a102dec000000a0003f001600309c3fd0a0d208",
            "2aa6a80714eeb74b1b5ddf6316d000010033646963742072657365742121206469637420726573657421212064696374",
            "20726573657421212064696374207265736574212120c0003300145a00331ae10e718d2667b172cff6c6e30556e2c000",
            "000000007525bf2fc4e512260001ee01d802000087c21f32b1c467fb020000000004595a"
        )), 4096).unwrap(), want);
        // Reset 3 (state+props+dictionary) then reset 1.
        let mut want = b"hello reset two! ".repeat(4);
        want.extend_from_slice(&b"state reset one! ".repeat(4));
        assert_eq!(unxz(&unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e0004300185a003419a4206e915f699866e1c71a1f177439",
            "e9cbf8f0000000a00043001800399db7c32ecf13facc650a81189bf4c6325a102dec0000000000000bb76e3a05332fc2",
            "000152880100000017e139bbb1c467fb020000000004595a"
        )), 4096).unwrap(), want);
        // Reset 0 (no reset) chunks only appear once a chunk's
        // compressed size fills 64 KiB, so no small fixture can
        // hold one; that path shares the symbol decoder above and
        // was verified against large python-lzma streams during
        // development (see README milestone 23).
    }

    #[test]
    fn concatenated_streams_and_padding() {
        let hello = unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e0006b00185d00341949ee8de95095dd6812a03307f90eb1",
            "b8f20b42192000001fffa86054cbd0380001346caf6ba8df1fb6f37d010000000004595a"
        ));
        let want = b"hello hello hello ParsaOS!\n".repeat(8);
        // Two streams separated by four bytes of stream padding.
        let mut two = hello.clone();
        two.extend_from_slice(&[0, 0, 0, 0]);
        two.extend_from_slice(&hello);
        assert_eq!(unxz(&two, 4096).unwrap(), want);
        // No padding between streams is also fine, and trailing
        // padding after the last stream.
        let mut two = hello.clone();
        two.extend_from_slice(&hello);
        two.extend_from_slice(&[0; 8]);
        assert_eq!(unxz(&two, 4096).unwrap(), want);
        // Padding that is not a multiple of four, and trailing
        // garbage, are corrupt.
        let mut bad = hello.clone();
        bad.extend_from_slice(&[0, 0]);
        bad.extend_from_slice(&hello);
        assert!(unxz(&bad, 4096).is_err());
        let mut bad = hello.clone();
        bad.extend_from_slice(b"junk");
        assert!(unxz(&bad, 4096).unwrap_err().contains("trailing garbage"));
    }

    #[test]
    fn unsupported_filters_rejected_by_name() {
        // python lzma with FILTER_DELTA + FILTER_LZMA2 chain.
        let e = unxz(&unhex(concat!(
            "fd377a585a000004e6d6b44602010301002101167920c4eee0018f000c5d003080701fb7fe1eed98000000002e90a2e6",
            "ef397bec000128900300000078db19ebb1c467fb020000000004595a"
        )), 4096).unwrap_err();
        assert!(e.contains("delta") && e.contains("not supported"), "{}", e);
        // python lzma with FILTER_X86 (BCJ) + FILTER_LZMA2 chain.
        let e = unxz(&unhex(concat!(
            "fd377a585a000004e6d6b44602010400210116000d86351fe00063002e5d0074017c193df4bf00bbb48215b302872f79",
            "5b7a318689a408f7eb86cb4c43606c420ddb7c85a85aa8c9268dd78ced000000192a5a48b99464f400014a64e5b7cf60",
            "1fb6f37d010000000004595a"
        )), 4096).unwrap_err();
        assert!(e.contains("BCJ") && e.contains("not supported"), "{}", e);
    }

    fn fix_crc32(data: &mut [u8], range: core::ops::Range<usize>, at: usize) {
        let crc = crc32(&data[range]);
        data[at..at + 4].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn corrupt_truncated_and_cap() {
        let hello = unhex(concat!(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e0006b00185d00341949ee8de95095dd6812a03307f90eb1",
            "b8f20b42192000001fffa86054cbd0380001346caf6ba8df1fb6f37d010000000004595a"
        ));
        assert!(unxz(b"", 4096).is_err());
        assert!(unxz(b"not xz at all, not xz", 4096).unwrap_err().contains("magic"));
        // Truncations at several points.
        for cut in [5, 11, 12, 20, 30, 55, 63, 71, 83] {
            assert!(unxz(&hello[..cut], 4096).is_err(), "cut {}", cut);
        }
        // Output cap (zip-bomb guard): 108 bytes of output.
        assert!(unxz(&hello, 107).unwrap_err().contains("exceeds limit"));
        assert_eq!(unxz(&hello, 108).unwrap().len(), 108);
        // Flip a byte in the compressed data and in the CRC64
        // check field (offset 56): both must be caught.
        let mut bad = hello.clone();
        bad[35] ^= 0xff;
        assert!(unxz(&bad, 4096).is_err());
        let mut bad = hello.clone();
        bad[56] ^= 0xff;
        assert!(unxz(&bad, 4096).unwrap_err().contains("check mismatch"));
        // Stream header CRC32, footer magic.
        let mut bad = hello.clone();
        bad[8] ^= 0xff;
        assert!(unxz(&bad, 4096).unwrap_err().contains("header CRC32"));
        let mut bad = hello.clone();
        let n = bad.len();
        bad[n - 1] = b'X';
        assert!(unxz(&bad, 4096).unwrap_err().contains("footer"));
        // Index record that disagrees with the block (index at
        // offset 64: indicator, count, unpadded, uncompressed,
        // CRC32 at 68), with the index CRC32 repaired so only the
        // record comparison can catch it.
        let mut bad = hello.clone();
        bad[66] ^= 0x01;
        fix_crc32(&mut bad, 64..68, 68);
        assert!(unxz(&bad, 4096).unwrap_err().contains("index record"));
        // Reserved check type id 2 (flags repaired in header and
        // footer so only the check-type validation can catch it).
        let mut bad = hello.clone();
        bad[7] = 2;
        fix_crc32(&mut bad, 6..8, 8);
        let n = bad.len();
        bad[n - 3] = 2;
        fix_crc32(&mut bad, n - 8..n - 2, n - 12);
        assert!(unxz(&bad, 4096).unwrap_err().contains("check type"));
        // Invalid dictionary-size property (block header at 12:
        // size, flags, filter id, props size, prop at 16, CRC32
        // at 20), header CRC32 repaired.
        let mut bad = hello.clone();
        bad[16] = 41;
        fix_crc32(&mut bad, 12..20, 20);
        assert!(unxz(&bad, 4096).unwrap_err().contains("dictionary"));
        // Invalid LZMA properties byte (chunk header at 24,
        // props byte at 29) and reserved chunk control byte.
        let mut bad = hello.clone();
        bad[29] = 225;
        assert!(unxz(&bad, 4096).unwrap_err().contains("properties"));
        let mut bad = hello.clone();
        bad[24] = 0x03;
        assert!(unxz(&bad, 4096).unwrap_err().contains("reserved"));
        // First chunk without dictionary reset (reset 3 -> 2).
        let mut bad = hello.clone();
        bad[24] = 0xc0;
        assert!(unxz(&bad, 4096).unwrap_err().contains("dictionary"));
    }
}
