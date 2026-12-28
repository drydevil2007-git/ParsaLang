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

// Shaped text rendering (milestone 7) moved into gui.rs with the
// milestone-13 compositor: it now draws into the GUI backbuffer
// (draw_text_shaped there, same RTL semantics, atlas scaled 2/3).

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
    // Boot splash header panel. The milestone-13 GUI desktop
    // replaces this whole screen once heap/input/blk are up; the
    // splash is what shows during early boot (and if the GUI
    // backbuffer cannot be allocated).
    fb_rect(60, 36, FB_WIDTH - 120, 188, 0x0E2A47);
    fb_rect(60, 36, FB_WIDTH - 120, 8, 0x2EC4B6);
    fb_rect(60, 220, FB_WIDTH - 120, 4, 0x2EC4B6);
    // Title, subtitle, Persian word, info lines.
    fb_text(100, 56, 7, 0xFFFFFF, "ParsaOS");
    fb_text(104, 140, 3, 0x7FD4FF, "milestones 13-15: gui + blk + parsavm");
    fb_persian_parsa(FB_WIDTH - 100, 52, 3, 0xFFD166);
    fb_text(104, 182, 2, 0xD7E8F5, "ARM64 - QEMU virt - 1280x720");
    // Blank panel below the header (the GUI desktop draws over it).
    fb_rect(60, 240, FB_WIDTH - 120, 420, 0x081A2E);
    fb_rect(60, 240, FB_WIDTH - 120, 4, 0xFFD166);
    // Status bar.
    fb_rect(0, FB_HEIGHT - 44, FB_WIDTH, 44, 0x0B1D33);
    fb_rect(0, FB_HEIGHT - 44, FB_WIDTH, 3, 0x2EC4B6);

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


