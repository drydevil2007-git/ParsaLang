//! ParsaOS kernel module: fb (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Framebuffer via ramfb + fw_cfg — milestone 4.
//
// QEMU virt exposes fw_cfg as MMIO at 0x09020000 (inside our Device
// identity block). We use the DMA interface: build a FWCfgDmaAccess
// descriptor (all fields big-endian), point the DMA address register
// at it, and QEMU performs the transfer synchronously, clearing the
// control field when done. Files are found through the file directory
// (selector 0x0019); the display is programmed by writing a 28-byte
// big-endian RAMFB config to the "etc/ramfb" file.
//
// The framebuffer itself is allocated as contiguous frames from the
// frame allocator, drawn into before ramfb is programmed (so the first
// visible frame is already complete), and cache-cleaned so the device
// sees our pixels.

pub(crate) const FW_CFG: usize = 0x0902_0000;
pub(crate) const FW_CFG_DMA_ADDR: usize = FW_CFG + 0x10;
pub(crate) const FW_CFG_FILE_DIR: u16 = 0x0019;

pub(crate) const FW_CFG_DMA_ERROR: u32 = 0x01;
pub(crate) const FW_CFG_DMA_READ: u32 = 0x02;
pub(crate) const FW_CFG_DMA_SELECT: u32 = 0x08;
pub(crate) const FW_CFG_DMA_WRITE: u32 = 0x10;

#[repr(C, align(8))]
pub(crate) struct FwCfgDmaAccess {
    pub(crate) control: u32, // big-endian: selector << 16 | flags
    pub(crate) length: u32,  // big-endian
    pub(crate) address: u64, // big-endian
}

pub(crate) static mut FW_DMA: FwCfgDmaAccess = FwCfgDmaAccess { control: 0, length: 0, address: 0 };
pub(crate) static mut FW_DIR_BUF: [u8; 8192] = [0; 8192];
pub(crate) static mut RAMFB_CFG: [u8; 28] = [0; 28];

/// Clean+invalidate cache lines covering [addr, addr+len) so DMA by the
/// device and our reads/writes agree. 64-byte lines (Cortex-A72 L1).
pub(crate) fn cache_clean_invalidate(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { asm!("dc civac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { asm!("dsb sy") };
}

pub(crate) fn cache_clean(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { asm!("dc cvac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { asm!("dsb sy") };
}

/// One fw_cfg DMA transfer. Returns false on device error.
pub(crate) fn fw_cfg_dma(selector: u16, flags: u32, buf: usize, len: usize) -> bool {
    unsafe {
        let dma = &raw mut FW_DMA;
        cache_clean_invalidate(buf, len);
        (*dma).control = (((selector as u32) << 16) | flags).to_be();
        (*dma).length = (len as u32).to_be();
        (*dma).address = (buf as u64).to_be();
        cache_clean_invalidate(dma as usize, core::mem::size_of::<FwCfgDmaAccess>());
        // DMA address register is big-endian 64-bit.
        write_volatile(FW_CFG_DMA_ADDR as *mut u64, (dma as u64).to_be());
        // QEMU completes synchronously and clears control; poll anyway.
        let mut spins = 0u32;
        loop {
            cache_clean_invalidate(dma as usize, 4);
            let control = u32::from_be(read_volatile(&raw const (*dma).control));
            if control == 0 {
                return true;
            }
            if control & FW_CFG_DMA_ERROR != 0 {
                return false;
            }
            spins += 1;
            if spins > 1_000_000 {
                return false;
            }
        }
    }
}

/// Find a fw_cfg file by name, returning its selector key.
pub(crate) fn fw_cfg_find_file(name: &str) -> Option<u16> {
    unsafe {
        let buf = (&raw mut FW_DIR_BUF) as usize;
        if !fw_cfg_dma(FW_CFG_FILE_DIR, FW_CFG_DMA_SELECT | FW_CFG_DMA_READ, buf, 8192) {
            return None;
        }
        cache_clean_invalidate(buf, 8192);
        let dir = &*(&raw const FW_DIR_BUF);
        let count = u32::from_be_bytes([dir[0], dir[1], dir[2], dir[3]]) as usize;
        for i in 0..count {
            let off = 4 + i * 64;
            if off + 64 > dir.len() {
                break;
            }
            let select = u16::from_be_bytes([dir[off + 4], dir[off + 5]]);
            let name_bytes = &dir[off + 8..off + 64];
            let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(56);
            if &name_bytes[..end] == name.as_bytes() {
                return Some(select);
            }
        }
        None
    }
}

pub(crate) const FB_WIDTH: usize = 1280;
pub(crate) const FB_HEIGHT: usize = 720;
pub(crate) const FB_STRIDE: usize = FB_WIDTH * 4;
pub(crate) static FB_ADDR: AtomicU64 = AtomicU64::new(0);

pub(crate) fn fb_pixel(x: usize, y: usize, rgb: u32) {
    let base = FB_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 || x >= FB_WIDTH || y >= FB_HEIGHT {
        return;
    }
    unsafe { write_volatile((base + y * FB_STRIDE + x * 4) as *mut u32, rgb) };
}

pub(crate) fn fb_rect(x: usize, y: usize, w: usize, h: usize, rgb: u32) {
    for yy in y..y + h {
        for xx in x..x + w {
            fb_pixel(xx, yy, rgb);
        }
    }
}

// 8x8 bitmap font, hand-drawn for the characters we render (fallback:
// hollow box). Each glyph is 8 rows of 8 pixels, '#' = set.
pub(crate) fn glyph(c: char) -> [&'static str; 8] {
    match c {
        ' ' => ["........"; 8],
        ':' => ["........", "...##...", "...##...", "........", "........", "...##...", "...##...", "........"],
        '-' => ["........", "........", "........", ".######.", "........", "........", "........", "........"],
        '.' => ["........", "........", "........", "........", "........", "........", "...##...", "...##..."],
        ',' => ["........", "........", "........", "........", "........", "...##...", "...##...", "..##...."],
        '0' => [".######.", "#......#", "#.....##", "#....#.#", "#...#..#", "##.....#", "#......#", ".######."],
        '1' => ["...#....", "..##....", ".#.#....", "...#....", "...#....", "...#....", "...#....", ".#####.."],
        '2' => [".######.", "#......#", ".......#", "......#.", ".....#..", "....#...", "...#....", "########"],
        '3' => [".######.", "#......#", ".......#", "...####.", ".......#", ".......#", "#......#", ".######."],
        '4' => ["....#...", "...##...", "..#.#...", ".#..#...", "########", "....#...", "....#...", "....#..."],
        '5' => ["########", "#.......", "#.......", "#######.", ".......#", ".......#", "#......#", ".######."],
        '6' => [".######.", "#......#", "#.......", "#######.", "#......#", "#......#", "#......#", ".######."],
        '7' => ["########", ".......#", "......#.", ".....#..", "....#...", "....#...", "....#...", "....#..."],
        '8' => [".######.", "#......#", "#......#", ".######.", "#......#", "#......#", "#......#", ".######."],
        '9' => [".######.", "#......#", "#......#", "#......#", ".#######", ".......#", "#......#", ".######."],
        'A' => ["...#....", "..#.#...", ".#...#..", "#.....#.", "########", "#......#", "#......#", "#......#"],
        'B' => ["#######.", "#......#", "#......#", "#######.", "#......#", "#......#", "#......#", "#######."],
        'C' => [".######.", "#......#", "#.......", "#.......", "#.......", "#.......", "#......#", ".######."],
        '=' => ["........", "........", ".######.", "........", "........", ".######.", "........", "........"],
        'M' => ["#......#", "##....##", "#.#..#.#", "#..##..#", "#......#", "#......#", "#......#", "#......#"],
        'O' => [".######.", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#", ".######."],
        'P' => ["#######.", "#......#", "#......#", "#######.", "#.......", "#.......", "#.......", "#......."],
        'Q' => [".######.", "#......#", "#......#", "#......#", "#..#...#", "#...#..#", ".######.", ".....##."],
        'R' => ["#######.", "#......#", "#......#", "#######.", "#...#...", "#....#..", "#.....#.", "#......#"],
        'S' => [".#######", "#.......", "#.......", ".######.", ".......#", ".......#", ".......#", "#######."],
        'U' => ["#......#", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#", ".######."],
        'a' => ["........", "........", ".#####..", "......#.", ".######.", "#.....#.", "#....##.", ".###.#.."],
        'b' => ["#.......", "#.......", "#.####..", "##....#.", "#.....#.", "#.....#.", "##....#.", "#.####.."],
        'c' => ["........", "........", ".######.", "#.......", "#.......", "#.......", "#.......", ".######."],
        'e' => ["........", "........", ".#####..", "#.....#.", "########", "#.......", "#.......", ".######."],
        'f' => ["...####.", "..#.....", "..#.....", ".#####..", "..#.....", "..#.....", "..#.....", "..#....."],
        'g' => ["........", ".######.", "#.....#.", "#.....#.", ".######.", "......#.", "#.....#.", ".#####.."],
        'h' => ["#.......", "#.......", "#.####..", "##....#.", "#.....#.", "#.....#.", "#.....#.", "#.....#."],
        'd' => ["......#.", "......#.", ".#####.#", "#....##.", "#.....#.", "#.....#.", "#....##.", ".###.#.."],
        'j' => ["......#.", "........", ".....##.", "......#.", "......#.", "......#.", "#.....#.", ".#####.."],
        'p' => ["........", "........", "#.####..", "##....#.", "#.....#.", "#######.", "#.......", "#......."],
        'q' => ["........", "........", ".#####..", "#....##.", "#.....#.", ".######.", "......#.", "......#."],
        'w' => ["........", "........", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#...", ".#.#...."],
        'z' => ["........", "........", "########", ".....#..", "....#...", "...#....", "..#.....", "########"],
        'E' => ["########", "#.......", "#.......", "######..", "#.......", "#.......", "#.......", "########"],
        'F' => ["########", "#.......", "#.......", "######..", "#.......", "#.......", "#.......", "#......."],
        'H' => ["#......#", "#......#", "#......#", "########", "#......#", "#......#", "#......#", "#......#"],
        'I' => [".#####..", "...#....", "...#....", "...#....", "...#....", "...#....", "...#....", ".#####.."],
        'K' => ["#......#", "#.....#.", "#....#..", "#.##....", "#...#...", "#....#..", "#.....#.", "#......#"],
        'L' => ["#.......", "#.......", "#.......", "#.......", "#.......", "#.......", "#.......", "########"],
        'N' => ["#......#", "##.....#", "#.#....#", "#..#...#", "#...#..#", "#....#.#", "#.....##", "#......#"],
        'T' => ["########", "...#....", "...#....", "...#....", "...#....", "...#....", "...#....", "...#...."],
        'V' => ["#......#", "#......#", "#......#", "#......#", "#......#", ".#....#.", "..#..#..", "...##..."],
        'W' => ["#......#", "#......#", "#......#", "#......#", "#..##..#", "#.#..#.#", "##....##", "#......#"],
        'Y' => ["#......#", "#......#", ".#....#.", "..#..#..", "...##...", "...#....", "...#....", "...#...."],
        '+' => ["........", "...#....", "...#....", ".#####..", "...#....", "...#....", "........", "........"],
        '/' => [".......#", "......#.", "......#.", ".....#..", "....#...", "...#....", "...#....", "..#....."],
        '<' => ["....#...", "...#....", "..#.....", ".#......", "..#.....", "...#....", "....#...", "........"],
        '>' => ["...#....", "....#...", ".....#..", "......#.", ".....#..", "....#...", "...#....", "........"],
        'i' => ["...#....", "........", "..##....", "...#....", "...#....", "...#....", "...#....", ".#####.."],
        'k' => ["#.......", "#.......", "#....#..", "#...#...", "#.##....", "#...#...", "#....#..", "#.....#."],
        'l' => [".##.....", "..#.....", "..#.....", "..#.....", "..#.....", "..#.....", "..#.....", ".#####.."],
        'm' => ["........", "........", "##.##...", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#...", "#.#.#..."],
        'n' => ["........", "........", "#.####..", "##....#.", "#.....#.", "#.....#.", "#.....#.", "#.....#."],
        'o' => ["........", "........", ".######.", "#......#", "#......#", "#......#", "#......#", ".######."],
        'r' => ["........", "........", "#.####..", "##....#.", "#.......", "#.......", "#.......", "#......."],
        's' => ["........", "........", ".#######", "#.......", ".######.", ".......#", ".......#", "#######."],
        't' => ["..#.....", "..#.....", ".#####..", "..#.....", "..#.....", "..#.....", "..#..#..", "...##..."],
        'u' => ["........", "........", "#.....#.", "#.....#.", "#.....#.", "#.....#.", "#....##.", ".###.#.."],
        'v' => ["........", "........", "#......#", "#......#", "#......#", ".#....#.", "..#..#..", "...##..."],
        'x' => ["........", "........", "#.....#.", ".#...#..", "..#.#...", ".#...#..", "#.....#.", "........"],
        'y' => ["........", "........", "#.....#.", "#.....#.", "#.....#.", ".######.", "......#.", ".#####.."],
        _ => ["########", "#......#", "#......#", "#......#", "#......#", "#......#", "#......#", "########"],
    }
}

pub(crate) fn fb_text(x: usize, y: usize, scale: usize, rgb: u32, s: &str) {
    let mut cx = x;
    for c in s.chars() {
        let g = glyph(c);
        for (row, line) in g.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == '#' {
                    fb_rect(cx + col * scale, y + row * scale, scale, scale, rgb);
                }
            }
        }
        cx += 9 * scale;
    }
}

// ---------------------------------------------------------------------
// Shaped text rendering — milestone 7.
//
// Logical text goes through the vendored RTL engine (rtl::line:
// presentation-form shaping + bidi visual ordering, ZWNJ/ZWJ handled
// there), then each visual glyph is alpha-blended from the atlas in
// font_fa.rs at the font's own advance width, so joining strokes
// meet. Latin and Persian share one baseline, so mixed lines render
// sensibly. Vowel marks (zero advance) are centred over the glyph
// before them. Needs the heap (rtl::line allocates), so this is for
// after heap_init; the boot title below still uses the hand-drawn
// glyphs because the framebuffer is drawn before the heap exists.

pub(crate) fn fb_get_pixel(x: usize, y: usize) -> u32 {
    let base = FB_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 || x >= FB_WIDTH || y >= FB_HEIGHT {
        return 0;
    }
    unsafe { read_volatile((base + y * FB_STRIDE + x * 4) as *const u32) }
}

/// Alpha-blend one atlas glyph with its pen origin at (pen_x, baseline).
pub(crate) fn fb_blit_glyph(g: &font_fa::Glyph, pen_x: i32, baseline: i32, rgb: u32) {
    for row in 0..g.h as usize {
        let y = baseline + g.y_off as i32 + row as i32;
        if y < 0 || y >= FB_HEIGHT as i32 {
            continue;
        }
        for col in 0..g.w as usize {
            let a = font_fa::alpha(g, col, row) as u32;
            if a == 0 {
                continue;
            }
            let x = pen_x + g.x_off as i32 + col as i32;
            if x < 0 || x >= FB_WIDTH as i32 {
                continue;
            }
            let (x, y) = (x as usize, y as usize);
            if a == 15 {
                fb_pixel(x, y, rgb);
            } else {
                let bg = fb_get_pixel(x, y);
                let blend = |fg: u32, bg: u32| (fg * a + bg * (15 - a)) / 15;
                let out = (blend((rgb >> 16) & 0xFF, (bg >> 16) & 0xFF) << 16)
                    | (blend((rgb >> 8) & 0xFF, (bg >> 8) & 0xFF) << 8)
                    | blend(rgb & 0xFF, bg & 0xFF);
                fb_pixel(x, y, out);
            }
        }
    }
}

/// Draw one line of logical text, shaped + bidi-ordered, between
/// `left` and `right` on `baseline`. Right-aligned when the line
/// starts RTL, or when `prefer_rtl` (FA layout) and nothing in the
/// line is strongly LTR yet. Overlong lines are shifted so the
/// logical end stays visible. Returns the cursor x for the logical
/// end of the line (the last-typed character's visual position:
/// left of it if it is RTL, right of it if LTR).
pub(crate) fn fb_text_shaped(
    left: i32,
    right: i32,
    baseline: i32,
    rgb: u32,
    s: &str,
    prefer_rtl: bool,
) -> i32 {
    let seen = rtl::line(s);
    let glyph_of = |c: char| font_fa::glyph(c).or_else(|| font_fa::glyph('?'));
    let width: i32 = seen
        .iter()
        .map(|v| glyph_of(v.ch).map_or(0, |g| g.advance as i32))
        .sum();
    let right_aligned =
        rtl::starts_rtl(s) || (prefer_rtl && !s.chars().any(|c| c.is_ascii_alphabetic()));
    let start = if right_aligned {
        // Logical end is on the left; keep it visible on overflow.
        core::cmp::max(left, right - width)
    } else {
        // Logical end is on the right; keep it visible on overflow.
        core::cmp::min(left, right - width)
    };
    let mut pen = start;
    let mut prev: Option<(i32, i32)> = None; // (pen, advance) of last base glyph
    // Cursor: visual position of the logically last character
    // (greatest byte offset in the logical string).
    let mut cursor_x = if right_aligned { start - 6 } else { start + 3 };
    let mut cursor_at: Option<usize> = None;
    for v in &seen {
        let Some(g) = glyph_of(v.ch) else { continue };
        if rtl::mark(v.ch) {
            // Zero-advance vowel mark: centre it over the previous glyph.
            if let Some((prev_pen, prev_adv)) = prev {
                let mx = prev_pen + (prev_adv - g.w as i32) / 2 - g.x_off as i32;
                fb_blit_glyph(g, mx, baseline, rgb);
            }
            continue;
        }
        fb_blit_glyph(g, pen, baseline, rgb);
        if cursor_at.is_none_or(|at| v.at >= at) {
            cursor_at = Some(v.at);
            cursor_x = if v.rtl { pen - 6 } else { pen + g.advance as i32 + 3 };
        }
        prev = Some((pen, g.advance as i32));
        pen += g.advance as i32;
    }
    cursor_x
}

// Persian «پارسا» in correct joined presentation forms, hand-drawn
// 16x16 glyphs placed right-to-left: پ initial, ا final, ر isolated
// (alef and re do not join forward, so the word breaks after each),
// س initial, ا final. A fixed boot-title word, drawn before the heap
// (and therefore before the shaped renderer above) exists.
pub(crate) const PE_INITIAL: [&str; 16] = [
    "                ", "                ", "                ", "                ",
    "                ", "         ##     ", "         ##     ", "         ##     ",
    "         ##     ", "         ##     ", "         ##     ", "  ############  ",
    "                ", "     ##  ##  ## ", "     ##  ##  ## ", "                ",
];
pub(crate) const ALEF_FINAL: [&str; 16] = [
    "                ", "       #        ", "       #        ", "       #        ",
    "       #        ", "       #        ", "       #        ", "       #        ",
    "       #        ", "       #        ", "       #        ", "       #########",
    "      ##        ", "                ", "                ", "                ",
];
pub(crate) const RE_ISOLATED: [&str; 16] = [
    "                ", "                ", "                ", "                ",
    "                ", "                ", "                ", "                ",
    "         ###### ", "        ##      ", "       ##       ", "      ##        ",
    "     ##         ", "    ##          ", "   ###          ", "                ",
];
pub(crate) const SEEN_INITIAL: [&str; 16] = [
    "                ", "                ", "                ", "                ",
    "                ", "  ##   ##   ##  ", "  ##   ##   ##  ", "  ##   ##   ##  ",
    "  ##   ##   ##  ", "  ##   ##   ##  ", "  ##   ##   ##  ", "################",
    "                ", "                ", "                ", "                ",
];
pub(crate) fn fb_persian_parsa(x_right: usize, y: usize, scale: usize, rgb: u32) {
    // Right-to-left: first letter is rightmost.
    let letters: [&[&str; 16]; 5] = [&PE_INITIAL, &ALEF_FINAL, &RE_ISOLATED, &SEEN_INITIAL, &ALEF_FINAL];
    let cell = 16 * scale;
    for (i, g) in letters.iter().enumerate() {
        let gx = x_right - (i + 1) * cell;
        for (row, line) in g.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == '#' {
                    fb_rect(gx + col * scale, y + row * scale, scale, scale, rgb);
                }
            }
        }
    }
}

/// Small tick counter in the status bar, updated from the IRQ handler.
pub(crate) fn fb_draw_tick(n: u64) {
    if FB_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    // The cursor may sit in the status bar; lift it so its saved
    // background cannot go stale, put it back afterwards (m8).
    cursor_hide();
    // Status bar is the bottom 44px; clear the counter area and redraw.
    fb_rect(24, FB_HEIGHT - 36, 260, 28, 0x0B1D33);
    let mut buf = [0u8; 24];
    let mut len = 0;
    for b in b"tick " {
        buf[len] = *b;
        len += 1;
    }
    // decimal n
    let mut digits = [0u8; 20];
    let mut d = 0;
    let mut v = n;
    if v == 0 {
        digits[d] = b'0';
        d += 1;
    }
    while v > 0 {
        digits[d] = b'0' + (v % 10) as u8;
        d += 1;
        v /= 10;
    }
    while d > 0 {
        d -= 1;
        buf[len] = digits[d];
        len += 1;
    }
    if let Ok(s) = core::str::from_utf8(&buf[..len]) {
        fb_text(28, FB_HEIGHT - 32, 3, 0x7FD4FF, s);
    }
    cache_clean(FB_ADDR.load(Ordering::Relaxed) as usize + (FB_HEIGHT - 44) * FB_STRIDE, 44 * FB_STRIDE);
    cursor_show();
}

/// Allocate + draw the framebuffer, then program ramfb. Returns false
/// (with UART reason) if fw_cfg/ramfb is unavailable (e.g. QEMU run
/// without -device ramfb); the kernel keeps running on UART alone.
pub(crate) fn framebuffer_init(uart: &mut Uart) -> bool {
    // Contiguous frames: allocate sequentially after the self-test freed
    // everything, first-fit gives a contiguous run; verify it.
    let frames_needed = (FB_STRIDE * FB_HEIGHT + PAGE_SIZE - 1) / PAGE_SIZE;
    let mut base = 0usize;
    for i in 0..frames_needed {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    base = pa;
                } else if pa != base + i * PAGE_SIZE {
                    let _ = writeln!(uart, "  framebuffer: frames not contiguous, giving up");
                    return false;
                }
            }
            None => {
                let _ = writeln!(uart, "  framebuffer: out of frames");
                return false;
            }
        }
    }
    FB_ADDR.store(base as u64, Ordering::Relaxed);

    // Background: vertical gradient, deep navy -> teal.
    for y in 0..FB_HEIGHT {
        let t = y as u32 * 255 / FB_HEIGHT as u32;
        let r = 0x06 + t * 0x0A / 255;
        let g = 0x12 + t * 0x3A / 255;
        let b = 0x2E + t * 0x3A / 255;
        let rgb = (r << 16) | (g << 8) | b;
        for x in 0..FB_WIDTH {
            fb_pixel(x, y, rgb);
        }
    }
    // Header panel + accent bar (milestone 11: shrunk from the old
    // 430px title panel so the shell terminal below gets 420px;
    // the m8 button moved up into the header, right side).
    fb_rect(60, 36, FB_WIDTH - 120, 188, 0x0E2A47);
    fb_rect(60, 36, FB_WIDTH - 120, 8, 0x2EC4B6);
    fb_rect(60, 220, FB_WIDTH - 120, 4, 0x2EC4B6);
    // Title, subtitle, Persian word, info lines.
    fb_text(100, 56, 7, 0xFFFFFF, "ParsaOS");
    fb_text(104, 140, 3, 0x7FD4FF, "milestone 11: ramfs + shell");
    fb_persian_parsa(FB_WIDTH - 100, 52, 3, 0xFFD166);
    fb_text(104, 182, 2, 0xD7E8F5, "ARM64 - QEMU virt - 1280x720");
    // Terminal panel (drawn properly by fb_draw_shell once the heap
    // and shell state exist; blank panel here so no gradient shows).
    fb_rect(60, 240, FB_WIDTH - 120, 420, 0x081A2E);
    fb_rect(60, 240, FB_WIDTH - 120, 4, 0xFFD166);
    // Clickable counter button (milestone 8), right of the info lines.
    draw_button_inner();
    // Status bar.
    fb_rect(0, FB_HEIGHT - 44, FB_WIDTH, 44, 0x0B1D33);
    fb_rect(0, FB_HEIGHT - 44, FB_WIDTH, 3, 0x2EC4B6);
    fb_draw_tick(0);

    cache_clean(base, FB_STRIDE * FB_HEIGHT);

    let select = match fw_cfg_find_file("etc/ramfb") {
        Some(s) => s,
        None => {
            let _ = writeln!(uart, "  framebuffer: etc/ramfb not found (run QEMU with -device ramfb)");
            return false;
        }
    };
    // RAMFB config: addr, fourcc, flags, width, height, stride — all BE.
    // fourcc DRM_FORMAT_XRGB8888 = 'XR24' = 0x34325258.
    unsafe {
        let cfg = &raw mut RAMFB_CFG;
        (&mut (*cfg))[0..8].copy_from_slice(&(base as u64).to_be_bytes());
        (&mut (*cfg))[8..12].copy_from_slice(&0x3432_5258u32.to_be_bytes());
        (&mut (*cfg))[12..16].copy_from_slice(&0u32.to_be_bytes());
        (&mut (*cfg))[16..20].copy_from_slice(&(FB_WIDTH as u32).to_be_bytes());
        (&mut (*cfg))[20..24].copy_from_slice(&(FB_HEIGHT as u32).to_be_bytes());
        (&mut (*cfg))[24..28].copy_from_slice(&(FB_STRIDE as u32).to_be_bytes());
        if !fw_cfg_dma(select, FW_CFG_DMA_SELECT | FW_CFG_DMA_WRITE, cfg as usize, 28) {
            let _ = writeln!(uart, "  framebuffer: ramfb config write failed");
            return false;
        }
    }
    let _ = writeln!(
        uart,
        "  framebuffer: ramfb {}x{} XRGB8888 at {:#x} ({} frames)",
        FB_WIDTH, FB_HEIGHT, base, frames_needed
    );
    true
}


