//! Milestone 29: PCM tone synthesis (pure logic, host-tested).
//!
//! Generates interleaved stereo 16-bit little-endian sine tones for
//! the virtio-snd playback path (`sound.rs`). Integer-only: a 64-entry
//! sine table indexed by a 32-bit phase accumulator, plus a 10 ms
//! linear fade-in/fade-out envelope so playback starts and ends
//! without clicks.

use alloc::vec::Vec;

pub const SAMPLE_RATE: u32 = 44100;
pub const CHANNELS: usize = 2;
pub const BYTES_PER_FRAME: usize = 4; // S16LE stereo
pub const FADE_FRAMES: u32 = 441; // 10 ms at 44.1 kHz
pub const AMPLITUDE: i32 = 12000; // ~ -8.7 dBFS

const SIN_TABLE: [i16; 64] = [
    0, 3212, 6393, 9512, 12539, 15446, 18204, 20787,
    23170, 25329, 27245, 28898, 30273, 31356, 32137, 32609,
    32767, 32609, 32137, 31356, 30273, 28898, 27245, 25329,
    23170, 20787, 18204, 15446, 12539, 9512, 6393, 3212,
    0, -3212, -6393, -9512, -12539, -15446, -18204, -20787,
    -23170, -25329, -27245, -28898, -30273, -31356, -32137, -32609,
    -32767, -32609, -32137, -31356, -30273, -28898, -27245, -25329,
    -23170, -20787, -18204, -15446, -12539, -9512, -6393, -3212,
];

/// One mono sample of a `freq_hz` tone at `frame` of `total_frames`.
pub fn tone_sample(freq_hz: u32, frame: u32, total_frames: u32) -> i16 {
    let phase = ((frame as u64 * freq_hz as u64) << 32) / SAMPLE_RATE as u64;
    let idx = ((phase >> 26) & 63) as usize;
    let remaining = total_frames.saturating_sub(1).saturating_sub(frame);
    let env = frame.min(remaining).min(FADE_FRAMES) as i32;
    let amp = AMPLITUDE * env / FADE_FRAMES as i32;
    ((SIN_TABLE[idx] as i32 * amp) / 32767) as i16
}

/// Render `frames` frames starting at `start_frame` into interleaved
/// stereo `i16` samples (`out.len() == frames * CHANNELS`).
pub fn fill_frames(freq_hz: u32, start_frame: u32, frames: u32, total_frames: u32, out: &mut [i16]) {
    for i in 0..frames as usize {
        let s = tone_sample(freq_hz, start_frame + i as u32, total_frames);
        out[i * CHANNELS] = s;
        out[i * CHANNELS + 1] = s;
    }
}

/// Render a complete tone as interleaved stereo S16LE bytes.
pub fn render_tone(freq_hz: u32, duration_ms: u32) -> Vec<u8> {
    let total_frames = (SAMPLE_RATE as u64 * duration_ms as u64 / 1000) as u32;
    let mut out = Vec::with_capacity(total_frames as usize * BYTES_PER_FRAME);
    for frame in 0..total_frames {
        let b = tone_sample(freq_hz, frame, total_frames).to_le_bytes();
        out.extend_from_slice(&b);
        out.extend_from_slice(&b);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn be_i16(b: &[u8], off: usize) -> i16 {
        i16::from_le_bytes([b[off], b[off + 1]])
    }

    #[test]
    fn tone_length_and_fade() {
        let pcm = render_tone(440, 100);
        let frames = (SAMPLE_RATE * 100 / 1000) as usize;
        assert_eq!(pcm.len(), frames * BYTES_PER_FRAME);
        // First and last frames fade from/to silence.
        assert_eq!(be_i16(&pcm, 0), 0);
        assert_eq!(be_i16(&pcm, pcm.len() - 4), 0);
        // Stereo channels identical.
        for f in [0usize, 100, 2000, frames - 1] {
            let off = f * BYTES_PER_FRAME;
            assert_eq!(be_i16(&pcm, off), be_i16(&pcm, off + 2));
        }
    }

    #[test]
    fn tone_frequency_and_amplitude() {
        let freq = 440u32;
        let pcm = render_tone(freq, 200);
        let frames = pcm.len() / BYTES_PER_FRAME;
        let mut peak: i32 = 0;
        let mut crossings = 0usize;
        let mut prev: i16 = 0;
        let mid = frames / 4;
        let end = frames * 3 / 4;
        for f in mid..end {
            let s = be_i16(&pcm, f * BYTES_PER_FRAME);
            peak = peak.max((s as i32).abs());
            if prev <= 0 && s > 0 {
                crossings += 1;
            }
            prev = s;
        }
        assert!(peak > 10000 && peak <= AMPLITUDE + 2, "peak {}", peak);
        // Positive zero-crossings over half the tone (100 ms) => ~44 cycles.
        let expected = (freq as usize * (end - mid)) / SAMPLE_RATE as usize;
        assert!(
            (crossings as i32 - expected as i32).abs() <= 2,
            "crossings {} expected ~{}",
            crossings,
            expected
        );
    }

    #[test]
    fn chunked_rendering_matches_full_render() {
        let total = 4410u32; // 100 ms
        let mut full = alloc::vec![0i16; total as usize * CHANNELS];
        fill_frames(1000, 0, total, total, &mut full);
        let mut joined: Vec<i16> = Vec::new();
        let mut start = 0u32;
        while start < total {
            let n = (total - start).min(1024);
            let mut chunk = alloc::vec![0i16; n as usize * CHANNELS];
            fill_frames(1000, start, n, total, &mut chunk);
            joined.extend_from_slice(&chunk);
            start += n;
        }
        assert_eq!(full, joined);
        let rendered = render_tone(1000, 100);
        assert_eq!(rendered.len(), total as usize * BYTES_PER_FRAME);
        for (i, s) in full.iter().enumerate() {
            let b = s.to_le_bytes();
            assert_eq!(&rendered[i * 2..i * 2 + 2], &b);
        }
    }
}
