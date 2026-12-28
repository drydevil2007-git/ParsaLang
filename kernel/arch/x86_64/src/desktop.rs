//! Milestone 20: x86_64 desktop groundwork — Bochs VBE framebuffer
//! (1280x720x32 via std VGA), glass desktop in the M17 style, and
//! PS/2 keyboard (IRQ1, scancode set 1) with typed echo. Latin only
//! for now (8x8 hand-drawn font shared with aarch64 fb.rs); Alt+Shift
//! toggles the EN/FA indicator, Persian glyphs are future work here.

use crate::{inb, kprintln, outb};
use core::arch::global_asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(crate) const W: usize = 1280;
pub(crate) const H: usize = 720;
static FB: AtomicUsize = AtomicUsize::new(0);
static FA: AtomicBool = AtomicBool::new(false);
static mut LINE: [u8; 96] = [0; 96];
static mut LINE_LEN: usize = 0;
static mut SHIFT: bool = false;
static mut ALT: bool = false;

pub fn glyph(c: char) -> [&'static str; 8] {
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



fn pci_read(bus: u32, dev: u32, func: u32, off: u32) -> u32 {
    let addr = 0x8000_0000 | (bus << 16) | (dev << 11) | (func << 8) | (off & 0xfc);
    unsafe {
        crate::outl(0xCF8, addr);
        crate::inl(0xCFC)
    }
}

fn vbe_write(index: u16, val: u16) {
    unsafe {
        crate::outw(0x1CE, index);
        crate::outw(0x1CF, val);
    }
}
fn vbe_read(index: u16) -> u16 {
    unsafe {
        crate::outw(0x1CE, index);
        crate::inw(0x1CF)
    }
}

fn pixel(x: usize, y: usize, rgb: u32) {
    let fb = FB.load(Ordering::Relaxed);
    if fb != 0 && x < W && y < H {
        unsafe { *((fb + (y * W + x) * 4) as *mut u32) = rgb };
    }
}
fn blend(x: usize, y: usize, rgb: u32, alpha: u32) {
    let fb = FB.load(Ordering::Relaxed);
    if fb == 0 || x >= W || y >= H { return; }
    unsafe {
        let p = (fb + (y * W + x) * 4) as *mut u32;
        let bg = *p;
        let mix = |s: u32, d: u32| (s * alpha + d * (255 - alpha)) / 255;
        *p = (mix(rgb >> 16 & 255, bg >> 16 & 255) << 16)
            | (mix(rgb >> 8 & 255, bg >> 8 & 255) << 8)
            | mix(rgb & 255, bg & 255);
    }
}
fn rect(x: usize, y: usize, w: usize, h: usize, rgb: u32, alpha: u32) {
    for yy in y..(y + h).min(H) {
        for xx in x..(x + w).min(W) {
            if alpha >= 255 { pixel(xx, yy, rgb) } else { blend(xx, yy, rgb, alpha) }
        }
    }
}
fn rrect(x: usize, y: usize, w: usize, h: usize, r: usize, rgb: u32, alpha: u32) {
    for yy in y..(y + h).min(H) {
        for xx in x..(x + w).min(W) {
            let dx = if xx < x + r { x + r - xx } else if xx >= x + w - r { xx - (x + w - r - 1) } else { 0 };
            let dy = if yy < y + r { y + r - yy } else if yy >= y + h - r { yy - (y + h - r - 1) } else { 0 };
            if dx * dx + dy * dy <= r * r {
                if alpha >= 255 { pixel(xx, yy, rgb) } else { blend(xx, yy, rgb, alpha) }
            }
        }
    }
}
fn circle(cx: usize, cy: usize, r: usize, rgb: u32) {
    for yy in cy.saturating_sub(r)..(cy + r).min(H) {
        for xx in cx.saturating_sub(r)..(cx + r).min(W) {
            let dx = xx as i32 - cx as i32;
            let dy = yy as i32 - cy as i32;
            if dx * dx + dy * dy <= (r * r) as i32 { pixel(xx, yy, rgb) }
        }
    }
}
pub(crate) fn text(x: usize, y: usize, scale: usize, rgb: u32, s: &str) {
    let mut cx = x;
    for c in s.chars() {
        let g = glyph(c);
        for (row, line) in g.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                if ch == '#' {
                    rect(cx + col * scale, y + row * scale, scale, scale, rgb, 255);
                }
            }
        }
        cx += 9 * scale;
    }
}

fn draw_desktop() {
    // Mesh-ish wallpaper: vertical gradient + two glows.
    for y in 0..H {
        for x in 0..W {
            let t = (y * 255 / H) as u32;
            let mut r = 5 + t * 15 / 255;
            let mut g = 7 + t * 6 / 255;
            let mut b = 15 + t * 33 / 255;
            let glow = |cx: i32, cy: i32, rad: i32| -> u32 {
                let dx = x as i32 - cx;
                let dy = y as i32 - cy;
                let d2 = (dx * dx + dy * dy) as u32;
                let r2 = (rad * rad) as u32;
                if d2 >= r2 { 0 } else { let t = 255 - d2 * 255 / r2; t * t / 255 }
            };
            let a = glow(180, 60, 760);
            g += 52 * a / 255; b += 66 * a / 255;
            let a = glow(1180, 140, 820);
            r += 42 * a / 255; g += 18 * a / 255; b += 92 * a / 255;
            pixel(x, y, (r.min(255) << 16) | (g.min(255) << 8) | b.min(255));
        }
    }
    // Top brand pill + layout pill.
    rrect(16, 12, 252, 38, 19, 0x10121A, 210);
    circle(38, 31, 9, 0xFFFFFF);
    text(34, 27, 1, 0x10121A, "P");
    text(56, 27, 2, 0xFFFFFF, "ParsaOS");
    rrect(W - 192, 12, 176, 38, 19, 0x10121A, 210);
    circle(W - 168, 31, 5, 0x4ADE80);
    text(W - 152, 27, 2, 0xFFFFFF, if FA.load(Ordering::Relaxed) { "FA" } else { "EN" });
    text(W - 100, 27, 2, 0xB4B4BC, "x86-64");
    // Glass terminal window.
    rrect(36, 58, 760, 500, 26, 0x10121A, 222);
    rrect(52, 68, 28, 28, 8, 0x1C1C22, 255);
    text(60, 74, 2, 0x4ADE80, ">");
    text(92, 74, 2, 0xFFFFFF, "Terminal - ParsaOS x86-64");
    circle(36 + 760 - 24, 82, 12, 0xFF7A1A);
    circle(36 + 760 - 58, 82, 12, 0xFFD60A);
    rect(48, 106, 736, 440, 0x000000, 96);
    text(64, 122, 2, 0xCCCCCC, "ParsaOS desktop on x86-64 - M20");
    text(64, 150, 2, 0xCCCCCC, "Bochs VBE 1280x720 + PS/2 keyboard");
    text(64, 178, 2, 0xCCCCCC, "Type something and press Enter.");
    draw_line();
    // Floating dock.
    let dock_x = (W - 452) / 2;
    rrect(dock_x, H - 88, 452, 72, 24, 0x10121A, 220);
    let tiles = [0x1C1C22u32, 0x0A84FF, 0x8652FF, 0x3A3A42];
    for (i, tile) in tiles.iter().enumerate() {
        rrect(dock_x + 20 + i * 64, H - 80, 48, 48, 13, *tile, 255);
    }
    text(dock_x + 32, H - 66, 2, 0x4ADE80, ">");
    text(dock_x + 96, H - 66, 2, 0xFFFFFF, "F");
    text(dock_x + 160, H - 66, 2, 0xFFFFFF, "P");
    text(dock_x + 224, H - 66, 2, 0xCCCCCC, "S");
    text(dock_x + 316, H - 66, 2, 0xFFFFFF, "ParsaOS");
}

fn draw_line() {
    rect(64, 470, 700, 28, 0x000000, 255);
    let line = unsafe { core::str::from_utf8_unchecked(&LINE[..LINE_LEN]) };
    let mut s = alloc_line(line);
    text(64, 474, 2, 0xFFFFFF, &s);
    s.clear();
}
fn alloc_line(line: &str) -> LineBuf {
    let mut b = LineBuf { buf: [0; 112], len: 0 };
    for &c in b"parsa> ".iter().chain(line.as_bytes()).chain(b"_".iter()) {
        if b.len < 112 { b.buf[b.len] = c; b.len += 1; }
    }
    b
}
struct LineBuf { buf: [u8; 112], len: usize }
impl core::ops::Deref for LineBuf {
    type Target = str;
    fn deref(&self) -> &str { unsafe { core::str::from_utf8_unchecked(&self.buf[..self.len]) } }
}
impl LineBuf { fn clear(&mut self) { self.len = 0; } }

pub(crate) fn init() {
    // Find VGA device (class 0x03) and its BAR0 (LFB).
    let mut lfb = 0u32;
    for dev in 0..32 {
        let id = pci_read(0, dev, 0, 0);
        if id == 0xFFFF_FFFF { continue; }
        let class = pci_read(0, dev, 0, 8) >> 24;
        if class == 0x03 {
            lfb = pci_read(0, dev, 0, 0x10) & 0xFFFF_FFF0;
            kprintln!("  vga: pci 00:{:02x}.0 id {:08x} lfb {:08x}", dev, id, lfb);
            break;
        }
    }
    let vbe_id = vbe_read(0);
    kprintln!("  bochs vbe id {:04x}", vbe_id);
    if lfb == 0 || vbe_id < 0xB0C0 {
        kprintln!("  desktop: no Bochs VBE framebuffer, serial only");
        return;
    }
    vbe_write(4, 0);            // disable
    vbe_write(1, W as u16);     // XRES
    vbe_write(2, H as u16);     // YRES
    vbe_write(3, 32);           // BPP
    vbe_write(6, W as u16);     // VIRT_WIDTH
    vbe_write(4, 0x41);         // enable + LFB
    FB.store(lfb as usize, Ordering::Relaxed);
    draw_desktop();
    kprintln!("[desktop] x86_64 glass desktop ready 1280x720 (PS/2 keyboard, Alt+Shift EN/FA)");
}

// --- PS/2 keyboard IRQ1 ---
global_asm!(r#"
    .section .text
    .global kbd_stub
kbd_stub:
    push rax; push rcx; push rdx; push rsi; push rdi; push r8; push r9; push r10; push r11
    call kbd_handler_rust
    pop r11; pop r10; pop r9; pop r8; pop rdi; pop rsi; pop rdx; pop rcx; pop rax
    iretq
"#);
extern "C" { pub(crate) fn kbd_stub(); }

fn scancode_char(code: u8, shift: bool) -> Option<u8> {
    let plain = b"1234567890-=";
    let shifted = b"!@#$%^&*()_+";
    Some(match code {
        0x02..=0x0D => if shift { shifted[(code - 2) as usize] } else { plain[(code - 2) as usize] },
        0x10..=0x19 => b"qwertyuiop"[(code - 0x10) as usize],
        0x1E..=0x26 => b"asdfghjkl"[(code - 0x1E) as usize],
        0x2C..=0x32 => b"zxcvbnm"[(code - 0x2C) as usize],
        0x39 => b' ',
        0x34 => b'.',
        0x33 => b',',
        0x35 => b'/',
        _ => return None,
    })
}

#[no_mangle]
pub extern "C" fn kbd_handler_rust() {
    unsafe {
        let code = inb(0x60);
        match code {
            0x2A | 0x36 => {
                SHIFT = true;
                if ALT {
                    let fa = !FA.load(Ordering::Relaxed);
                    FA.store(fa, Ordering::Relaxed);
                    kprintln!("[layout: {}]", if fa { "FA" } else { "EN" });
                    draw_desktop();
                }
            }
            0xAA | 0xB6 => SHIFT = false,
            0x38 => ALT = true,
            0xB8 => ALT = false,
            0x0E => { // backspace
                if LINE_LEN > 0 { LINE_LEN -= 1; draw_line(); }
            }
            0x1C => { // enter
                let line = core::str::from_utf8_unchecked(&LINE[..LINE_LEN]);
                kprintln!("[kbd] {}", line);
                LINE_LEN = 0;
                draw_line();
            }
            _ if code & 0x80 == 0 => {
                if ALT && (code == 0x2A || code == 0x36) {
                    // unreachable: shift handled above
                }
                if let Some(mut c) = scancode_char(code, SHIFT) {
                    if SHIFT && c.is_ascii_lowercase() { c -= 32; }
                    if LINE_LEN < 96 {
                        LINE[LINE_LEN] = c;
                        LINE_LEN += 1;
                        draw_line();
                    }
                }
            }
            _ => {}
        }
        outb(0x20, 0x20);
    }
}
