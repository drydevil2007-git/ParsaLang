//! Milestone 20: x86_64 desktop groundwork — Bochs VBE framebuffer
//! (1280x720x32 via std VGA), glass desktop in the M17 style, and
//! PS/2 keyboard (IRQ1, scancode set 1) with typed echo. Latin only
//! for now (8x8 hand-drawn font shared with aarch64 fb.rs); Alt+Shift
//! toggles the EN/FA indicator, Persian glyphs are future work here.

use crate::{inb, kprintln, outb};
use core::arch::global_asm;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub(crate) const BASE_W: usize = 1280;
pub(crate) const BASE_H: usize = 720;
static WIDTH: AtomicUsize = AtomicUsize::new(BASE_W);
static HEIGHT: AtomicUsize = AtomicUsize::new(BASE_H);
fn logical_w() -> usize { WIDTH.load(Ordering::Relaxed) }
fn logical_h() -> usize { HEIGHT.load(Ordering::Relaxed) }
static FB: AtomicUsize = AtomicUsize::new(0);
static PITCH: AtomicUsize = AtomicUsize::new(BASE_W * 4);
// Logical 1280x720 desktop is centered in larger VBE/multiboot
// framebuffers (e.g. 1280x1024 or 1920x1080 on real PC BIOSes).
static OFF_X: AtomicUsize = AtomicUsize::new(0);
static OFF_Y: AtomicUsize = AtomicUsize::new(0);

/// Framebuffer handed over by the multiboot loader (real-PC boot).
#[derive(Clone, Copy)]
pub(crate) struct BootFb {
    pub addr: usize,
    pub pitch: usize,
    pub width: usize,
    pub height: usize,
}
static FA: AtomicBool = AtomicBool::new(false);
static mut LINE: [u8; 96] = [0; 96];
static mut LINE_LEN: usize = 0;
static mut SHIFT: bool = false;
static mut ALT: bool = false;

// --- Milestone 26: Win32 app windows + message queue ---
const MAX_WINS: usize = 2;
const WIN_LINES: usize = 10;
const WIN_LINE_CAP: usize = 92;

#[derive(Clone, Copy)]
struct Win {
    active: bool,
    visible: bool,
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    title: [u8; 64],
    title_len: usize,
    lines: [[u8; WIN_LINE_CAP]; WIN_LINES],
    line_lens: [usize; WIN_LINES],
}

impl Win {
    const fn new() -> Self {
        Win {
            active: false,
            visible: false,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            title: [0; 64],
            title_len: 0,
            lines: [[0; WIN_LINE_CAP]; WIN_LINES],
            line_lens: [0; WIN_LINES],
        }
    }
}

static mut WINS: [Win; MAX_WINS] = [Win::new(), Win::new()];
static mut KEY_Q: [u8; 64] = [0; 64];
static mut KEY_HEAD: usize = 0;
static mut KEY_TAIL: usize = 0;
static mut QUIT_FLAG: bool = false;

fn win_slot(hwnd: u64) -> Option<usize> {
    if hwnd >= 1 && (hwnd as usize) <= MAX_WINS {
        Some(hwnd as usize - 1)
    } else {
        None
    }
}

pub(crate) fn app_active() -> bool {
    unsafe { WINS.iter().any(|w| w.active) }
}

pub(crate) fn reset_app() {
    unsafe {
        WINS = [Win::new(), Win::new()];
        KEY_HEAD = 0;
        KEY_TAIL = 0;
        QUIT_FLAG = false;
    }
}

pub(crate) fn win_create(title: &str, x: usize, y: usize, w: usize, h: usize) -> u64 {
    unsafe {
        for i in 0..MAX_WINS {
            if !WINS[i].active {
                WINS[i] = Win::new();
                let win = &mut WINS[i];
                win.active = true;
                win.visible = true;
                win.w = w.clamp(240, logical_w().saturating_sub(40));
                win.h = h.clamp(160, logical_h().saturating_sub(140));
                win.x = x.min(logical_w().saturating_sub(win.w + 10));
                win.y = y.clamp(56, logical_h().saturating_sub(win.h + 100).max(56));
                let n = title.len().min(63);
                win.title[..n].copy_from_slice(&title.as_bytes()[..n]);
                win.title_len = n;
                redraw();
                return (i + 1) as u64;
            }
        }
        0
    }
}

pub(crate) fn win_show(hwnd: u64) {
    if let Some(i) = win_slot(hwnd) {
        unsafe { WINS[i].visible = true; }
        redraw();
    }
}
pub(crate) fn win_redraw(hwnd: u64) {
    if win_slot(hwnd).is_some() {
        redraw();
    }
}
pub(crate) fn win_set_title(hwnd: u64, title: &str) {
    if let Some(i) = win_slot(hwnd) {
        unsafe {
            let win = &mut WINS[i];
            let n = title.len().min(63);
            win.title[..n].copy_from_slice(&title.as_bytes()[..n]);
            win.title_len = n;
        }
        redraw();
    }
}
pub(crate) fn win_destroy(hwnd: u64) {
    if let Some(i) = win_slot(hwnd) {
        unsafe { WINS[i].active = false; WINS[i].visible = false; }
        redraw();
    }
}
pub(crate) fn win_text_line(hwnd: u64, y: usize, text: &str) {
    if let Some(i) = win_slot(hwnd) {
        unsafe {
            let win = &mut WINS[i];
            let line = (y / 20).min(WIN_LINES - 1);
            let n = text.len().min(WIN_LINE_CAP);
            win.lines[line][..n].copy_from_slice(&text.as_bytes()[..n]);
            win.line_lens[line] = n;
        }
        redraw();
    }
}
pub(crate) fn win_client_size(hwnd: u64) -> (usize, usize) {
    if let Some(i) = win_slot(hwnd) {
        unsafe {
            let win = &WINS[i];
            (win.w.saturating_sub(32), win.h.saturating_sub(76))
        }
    } else {
        (0, 0)
    }
}

pub(crate) fn msgbox(caption: &str, text: &str) -> u64 {
    let hwnd = win_create(caption, 380, 220, 520, 220);
    if hwnd != 0 {
        for (i, line) in text.lines().take(WIN_LINES - 1).enumerate() {
            win_text_line(hwnd, i * 20 + 12, line);
        }
    }
    hwnd
}

pub(crate) fn key_push(c: u8) {
    unsafe {
        let next = (KEY_TAIL + 1) % 64;
        if next != KEY_HEAD {
            KEY_Q[KEY_TAIL] = c;
            KEY_TAIL = next;
        }
    }
}
pub(crate) fn key_pop() -> Option<u8> {
    unsafe {
        if KEY_HEAD == KEY_TAIL {
            None
        } else {
            let c = KEY_Q[KEY_HEAD];
            KEY_HEAD = (KEY_HEAD + 1) % 64;
            Some(c)
        }
    }
}
pub(crate) fn request_quit() {
    unsafe { QUIT_FLAG = true; }
}
pub(crate) fn quit_requested() -> bool {
    unsafe { QUIT_FLAG }
}

pub(crate) fn redraw() {
    if FB.load(Ordering::Relaxed) != 0 {
        draw_desktop();
    }
}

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
        'D' => ["######..", "#.....#.", "#......#", "#......#", "#......#", "#......#", "#.....#.", "######.."],
        'G' => [".######.", "#......#", "#.......", "#.......", "#....###", "#......#", "#......#", ".######."],
        'J' => ["..######", "......#.", "......#.", "......#.", "......#.", "#.....#.", "#.....#.", ".#####.."],
        'X' => ["#......#", "#......#", ".#....#.", "..#..#..", "...#....", "..#..#..", ".#....#.", "#......#"],
        'Z' => ["########", "......#.", ".....#..", "....#...", "...#....", "..#.....", ".#......", "########"],
        '!' => ["...#....", "...#....", "...#....", "...#....", "...#....", "........", "...#....", "...#...."],
        '(' => ["....#...", "...#....", "..#.....", "..#.....", "..#.....", "..#.....", "...#....", "....#..."],
        ')' => ["..#.....", "...#....", "....#...", "....#...", "....#...", "....#...", "...#....", "..#....."],
        '[' => ["..####..", "..#.....", "..#.....", "..#.....", "..#.....", "..#.....", "..#.....", "..####.."],
        ']' => ["..####..", ".....#..", ".....#..", ".....#..", ".....#..", ".....#..", ".....#..", "..####.."],
        '_' => ["........", "........", "........", "........", "........", "........", "........", "########"],
        '?' => [".######.", "#......#", ".......#", "......#.", ".....#..", "....#...", "........", "....#..."],
        '"' => ["..#..#..", "..#..#..", "..#..#..", "........", "........", "........", "........", "........"],
        ';' => ["........", "...#....", "........", "........", "...#....", "...#....", "..#.....", "........"],
        '#' => [".#..#...", ".#..#...", "#######.", ".#..#...", ".#..#...", "#######.", ".#..#...", ".#..#..."],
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
    if fb != 0 && x < logical_w() && y < logical_h() {
        let px = x + OFF_X.load(Ordering::Relaxed);
        let py = y + OFF_Y.load(Ordering::Relaxed);
        unsafe { *((fb + py * PITCH.load(Ordering::Relaxed) + px * 4) as *mut u32) = rgb };
    }
}
fn blend(x: usize, y: usize, rgb: u32, alpha: u32) {
    let fb = FB.load(Ordering::Relaxed);
    if fb == 0 || x >= logical_w() || y >= logical_h() { return; }
    unsafe {
        let px = x + OFF_X.load(Ordering::Relaxed);
        let py = y + OFF_Y.load(Ordering::Relaxed);
        let p = (fb + py * PITCH.load(Ordering::Relaxed) + px * 4) as *mut u32;
        let bg = *p;
        let mix = |s: u32, d: u32| (s * alpha + d * (255 - alpha)) / 255;
        *p = (mix(rgb >> 16 & 255, bg >> 16 & 255) << 16)
            | (mix(rgb >> 8 & 255, bg >> 8 & 255) << 8)
            | mix(rgb & 255, bg & 255);
    }
}
fn rect(x: usize, y: usize, w: usize, h: usize, rgb: u32, alpha: u32) {
    for yy in y..(y + h).min(logical_h()) {
        for xx in x..(x + w).min(logical_w()) {
            if alpha >= 255 { pixel(xx, yy, rgb) } else { blend(xx, yy, rgb, alpha) }
        }
    }
}
fn rrect(x: usize, y: usize, w: usize, h: usize, r: usize, rgb: u32, alpha: u32) {
    for yy in y..(y + h).min(logical_h()) {
        for xx in x..(x + w).min(logical_w()) {
            let dx = if xx < x + r { x + r - xx } else if xx >= x + w - r { xx - (x + w - r - 1) } else { 0 };
            let dy = if yy < y + r { y + r - yy } else if yy >= y + h - r { yy - (y + h - r - 1) } else { 0 };
            if dx * dx + dy * dy <= r * r {
                if alpha >= 255 { pixel(xx, yy, rgb) } else { blend(xx, yy, rgb, alpha) }
            }
        }
    }
}
fn circle(cx: usize, cy: usize, r: usize, rgb: u32) {
    for yy in cy.saturating_sub(r)..(cy + r).min(logical_h()) {
        for xx in cx.saturating_sub(r)..(cx + r).min(logical_w()) {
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
    for y in 0..logical_h() {
        for x in 0..logical_w() {
            let t = (y * 255 / logical_h().max(1)) as u32;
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
    rrect(logical_w() - 192, 12, 176, 38, 19, 0x10121A, 210);
    circle(logical_w() - 168, 31, 5, 0x4ADE80);
    text(logical_w() - 152, 27, 2, 0xFFFFFF, if FA.load(Ordering::Relaxed) { "FA" } else { "EN" });
    text(logical_w() - 100, 27, 2, 0xB4B4BC, "x86-64");
    // Glass terminal window.
    rrect(36, 58, 760, 500, 26, 0x10121A, 222);
    rrect(52, 68, 28, 28, 8, 0x1C1C22, 255);
    text(60, 74, 2, 0x4ADE80, ">");
    text(92, 74, 2, 0xFFFFFF, "Terminal - ParsaOS x86-64");
    circle(36 + 760 - 24, 82, 12, 0xFF7A1A);
    circle(36 + 760 - 58, 82, 12, 0xFFD60A);
    rect(48, 106, 736, 440, 0x000000, 96);
    text(64, 122, 2, 0xCCCCCC, "ParsaOS desktop on x86-64 - M20");
    text(64, 150, 2, 0xCCCCCC, "VBE/GOP framebuffer + PS/2 keyboard");
    text(64, 178, 2, 0xCCCCCC, "Type something and press Enter.");
    draw_line();
    draw_windows();
    // Floating dock.
    let dock_x = (logical_w() - 452) / 2;
    rrect(dock_x, logical_h() - 88, 452, 72, 24, 0x10121A, 220);
    let tiles = [0x1C1C22u32, 0x0A84FF, 0x8652FF, 0x3A3A42];
    for (i, tile) in tiles.iter().enumerate() {
        rrect(dock_x + 20 + i * 64, logical_h() - 80, 48, 48, 13, *tile, 255);
    }
    text(dock_x + 32, logical_h() - 66, 2, 0x4ADE80, ">");
    text(dock_x + 96, logical_h() - 66, 2, 0xFFFFFF, "F");
    text(dock_x + 160, logical_h() - 66, 2, 0xFFFFFF, "P");
    text(dock_x + 224, logical_h() - 66, 2, 0xCCCCCC, "S");
    text(dock_x + 316, logical_h() - 66, 2, 0xFFFFFF, "ParsaOS");
}

fn draw_windows() {
    unsafe {
        for win in WINS.iter() {
            if !win.active || !win.visible {
                continue;
            }
            let (x, y, w, h) = (win.x, win.y, win.w, win.h);
            rrect(x, y, w, h, 24, 0x10121A, 235);
            rrect(x + 12, y + 10, 28, 28, 8, 0x0A84FF, 255);
            text(x + 21, y + 16, 2, 0xFFFFFF, "W");
            let title = core::str::from_utf8_unchecked(&win.title[..win.title_len]);
            text(x + 52, y + 16, 2, 0xFFFFFF, title);
            circle(x + w - 24, y + 24, 12, 0xFF7A1A);
            rect(x + 16, y + 50, w - 32, h - 66, 0x000000, 120);
            for (i, line) in win.lines.iter().enumerate() {
                let len = win.line_lens[i];
                if len > 0 {
                    let s = core::str::from_utf8_unchecked(&line[..len]);
                    text(x + 28, y + 64 + i * 20, 2, 0xE8E8EC, s);
                }
            }
        }
    }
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

/// Fill the whole hardware framebuffer with the wallpaper base colour
/// so letterbox bars around the centered 1280x720 desktop are clean.
fn clear_fb(fb: &BootFb) {
    for y in 0..fb.height {
        let row = fb.addr + y * fb.pitch;
        for x in 0..fb.width {
            unsafe { *((row + x * 4) as *mut u32) = 0x05070F };
        }
    }
}

pub(crate) fn init(boot_fb: Option<BootFb>) {
    if let Some(fb) = boot_fb {
        let (lw, lh) = if fb.width >= BASE_W && fb.height >= BASE_H {
            (BASE_W, BASE_H)
        } else {
            (fb.width.min(BASE_W), fb.height.min(768))
        };
        WIDTH.store(lw, Ordering::Relaxed);
        HEIGHT.store(lh, Ordering::Relaxed);
        FB.store(fb.addr, Ordering::Relaxed);
        PITCH.store(fb.pitch, Ordering::Relaxed);
        OFF_X.store((fb.width - lw) / 2, Ordering::Relaxed);
        OFF_Y.store((fb.height - lh) / 2, Ordering::Relaxed);
        clear_fb(&fb);
        draw_desktop();
        kprintln!(
            "[desktop] x86_64 glass desktop ready {}x{} (multiboot framebuffer {:#x} pitch {}, {}x{}, offset +{},+{}, PS/2 keyboard)",
            lw, lh, fb.addr, fb.pitch, fb.width, fb.height,
            OFF_X.load(Ordering::Relaxed), OFF_Y.load(Ordering::Relaxed)
        );
        return;
    }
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
    WIDTH.store(BASE_W, Ordering::Relaxed);
    HEIGHT.store(BASE_H, Ordering::Relaxed);
    vbe_write(4, 0);            // disable
    vbe_write(1, BASE_W as u16);     // XRES
    vbe_write(2, BASE_H as u16);     // YRES
    vbe_write(3, 32);           // BPP
    vbe_write(6, BASE_W as u16);     // VIRT_WIDTH
    vbe_write(4, 0x41);         // enable + LFB
    FB.store(lfb as usize, Ordering::Relaxed);
    PITCH.store(BASE_W * 4, Ordering::Relaxed);
    OFF_X.store(0, Ordering::Relaxed);
    OFF_Y.store(0, Ordering::Relaxed);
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

pub(crate) fn type_char(c: u8) {
    unsafe {
        if app_active() {
            key_push(c);
        } else if LINE_LEN < 96 {
            LINE[LINE_LEN] = c;
            LINE_LEN += 1;
            draw_line();
        }
    }
}

pub(crate) fn press_enter() {
    unsafe {
        if app_active() {
            key_push(b'\r');
        } else {
            let line = core::str::from_utf8_unchecked(&LINE[..LINE_LEN]);
            kprintln!("[kbd] {}", line);
            LINE_LEN = 0;
            draw_line();
        }
    }
}

pub(crate) fn press_backspace() {
    unsafe {
        if app_active() {
            key_push(8);
        } else if LINE_LEN > 0 {
            LINE_LEN -= 1;
            draw_line();
        }
    }
}

pub(crate) fn press_escape() {
    unsafe {
        if app_active() {
            key_push(27);
        }
    }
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
            0x01 => press_escape(),
            0x0E => press_backspace(),
            0x1C => press_enter(),
            _ if code & 0x80 == 0 => {
                if let Some(mut c) = scancode_char(code, SHIFT) {
                    if SHIFT && c.is_ascii_lowercase() { c -= 32; }
                    type_char(c);
                }
            }
            _ => {}
        }
        outb(0x20, 0x20);
    }
}
