//! Milestone 13: simple GUI / window manager, ramfs shell and file viewer.
//!
//! The compositor draws into a second 1280x720 XRGB8888 backbuffer (900
//! frames from the frame allocator) and flushes it to the ramfb buffer
//! with one copy + cache clean. Windows live in a z-ordered `Vec`
//! (bottom..top): clicking a window raises/focuses it, its titlebar
//! drags it, and its close box removes it. Two windows host the built-in
//! apps: a terminal running the ramfs shell and a viewer showing
//! Persian/English files such as `/notes/fa.txt` (shaped with
//! `kernel/text/rtl.rs` and the generated `font_fa.rs` atlas).
//!
//! Input events arrive from `input.rs`'s ring in the main loop; IRQs
//! never render or allocate, they only fill virtqueue buffers and push
//! into that ring.

use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use super::font_fa;
use super::input::InputEvent;
use super::ramfs::{self, Ramfs};
use super::rtl;
use super::{frame_alloc, Uart, FB_HEIGHT, FB_WIDTH, PAGE_SIZE, TICK_COUNT};

const TOPBAR_H: i32 = 34;
const TITLE_H: i32 = 32;
const LINE_H: i32 = 28;
const FONT_BASELINE: i32 = 20;

static BACK_ADDR: AtomicU64 = AtomicU64::new(0);
static DIRTY: AtomicBool = AtomicBool::new(false);
static mut GUI_STATE: *mut GuiState = core::ptr::null_mut();

const FB_PIXELS: usize = FB_WIDTH * FB_HEIGHT;

// Clip rectangle used by the low-level blitter (x0,y0,x1,y1 exclusive).
static mut CLIP: (i32, i32, i32, i32) = (0, 0, FB_WIDTH as i32, FB_HEIGHT as i32);

fn set_clip(x0: i32, y0: i32, x1: i32, y1: i32) {
    unsafe {
        let c = &raw mut CLIP;
        (*c).0 = x0.max(0);
        (*c).1 = y0.max(0);
        (*c).2 = x1.min(FB_WIDTH as i32);
        (*c).3 = y1.min(FB_HEIGHT as i32);
    }
}

fn reset_clip() {
    set_clip(0, 0, FB_WIDTH as i32, FB_HEIGHT as i32);
}

#[inline]
fn clip_contains(x: i32, y: i32) -> bool {
    unsafe {
        let c = &*core::ptr::addr_of!(CLIP);
        x >= c.0 && x < c.2 && y >= c.1 && y < c.3
    }
}

#[inline]
fn scr_pixel(x: i32, y: i32, rgb: u32) {
    if !clip_contains(x, y) {
        return;
    }
    let base = BACK_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    unsafe {
        let p = (base + (y as usize * FB_WIDTH + x as usize) * 4) as *mut u32;
        *p = rgb & 0x00FF_FFFF;
    }
}

#[inline]
fn scr_blend(x: i32, y: i32, rgb: u32, alpha: u8) {
    if !clip_contains(x, y) || alpha == 0 {
        return;
    }
    let base = BACK_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    unsafe {
        let p = (base + (y as usize * FB_WIDTH + x as usize) * 4) as *mut u32;
        let dst = *p;
        let a = alpha as u32;
        let inv = 15 - a;
        let r = (((rgb >> 16) & 0xFF) * a + ((dst >> 16) & 0xFF) * inv) / 15;
        let g = (((rgb >> 8) & 0xFF) * a + ((dst >> 8) & 0xFF) * inv) / 15;
        let b = ((rgb & 0xFF) * a + (dst & 0xFF) * inv) / 15;
        *p = (r << 16) | (g << 8) | b;
    }
}

fn scr_rect(x: i32, y: i32, w: i32, h: i32, rgb: u32) {
    let x0 = x.max(0);
    let y0 = y.max(0);
    let x1 = (x + w).min(FB_WIDTH as i32);
    let y1 = (y + h).min(FB_HEIGHT as i32);
    for yy in y0..y1 {
        for xx in x0..x1 {
            scr_pixel(xx, yy, rgb);
        }
    }
}

fn scr_frame(x: i32, y: i32, w: i32, h: i32, rgb: u32) {
    scr_rect(x, y, w, 2, rgb);
    scr_rect(x, y + h - 2, w, 2, rgb);
    scr_rect(x, y, 2, h, rgb);
    scr_rect(x + w - 2, y, 2, h, rgb);
}

/// Draw one glyph with its pen at (x, baseline), returning its advance.
fn draw_glyph(x: i32, baseline: i32, ch: char, rgb: u32) -> i32 {
    let Some(g) = font_fa::glyph(ch) else {
        return 8;
    };
    let gx = x + g.x_off as i32;
    let gy = baseline + g.y_off as i32;
    for row in 0..g.h as usize {
        for col in 0..g.w as usize {
            let a = font_fa::alpha(g, col, row);
            if a > 0 {
                scr_blend(gx + col as i32, gy + row as i32, rgb, a);
            }
        }
    }
    g.advance as i32
}

/// Draw a (possibly mixed EN/FA) string at pen x and baseline y. Arabic
/// lines are shaped + bidi-ordered by the vendored RTL module.
fn scr_text(x: i32, baseline: i32, rgb: u32, text: &str) -> i32 {
    let mut cx = x;
    if rtl::has(text) {
        for seen in rtl::line(text) {
            cx += draw_glyph(cx, baseline, seen.ch, rgb);
        }
    } else {
        for ch in text.chars() {
            if ch == '\t' {
                cx += 32;
            } else if ch >= ' ' {
                cx += draw_glyph(cx, baseline, ch, rgb);
            }
        }
    }
    cx - x
}

fn text_width(text: &str) -> i32 {
    if rtl::has(text) {
        let mut w = 0;
        for seen in rtl::line(text) {
            w += font_fa::glyph(seen.ch).map(|g| g.advance as i32).unwrap_or(8);
        }
        w
    } else {
        let mut w = 0;
        for ch in text.chars() {
            if ch == '\t' {
                w += 32;
            } else if ch >= ' ' {
                w += font_fa::glyph(ch).map(|g| g.advance as i32).unwrap_or(8);
            }
        }
        w
    }
}

fn cache_clean(addr: usize, len: usize) {
    let mut p = addr & !63;
    let end = addr + len;
    while p < end {
        unsafe { core::arch::asm!("dc cvac, {}", in(reg) p) };
        p += 64;
    }
    unsafe { core::arch::asm!("dsb sy") };
}

fn screen_flush() {
    let back = BACK_ADDR.load(Ordering::Relaxed) as usize;
    let front = super::FB_ADDR.load(Ordering::Relaxed) as usize;
    if back == 0 || front == 0 {
        return;
    }
    unsafe {
        core::ptr::copy_nonoverlapping(
            back as *const u32,
            front as *mut u32,
            FB_PIXELS,
        );
    }
    cache_clean(front, FB_PIXELS * 4);
}

fn serial_line(prefix: &str, text: &str) {
    let mut uart = Uart;
    let _ = writeln!(uart, "{} {}", prefix, text);
}

// ---------------------------------------------------------------------
// Window model.

#[derive(Clone, Copy, PartialEq, Eq)]
enum WinKind {
    Terminal,
    Viewer,
}

impl WinKind {
    fn name(self) -> &'static str {
        match self {
            WinKind::Terminal => "terminal",
            WinKind::Viewer => "viewer",
        }
    }
}

struct Window {
    id: u32,
    kind: WinKind,
    title: String,
    path: String,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
}

impl Window {
    fn close_hit(&self, x: i32, y: i32) -> bool {
        x >= self.x + self.w - 34
            && x < self.x + self.w - 4
            && y >= self.y + 2
            && y < self.y + TITLE_H - 2
    }

    fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn titlebar(&self, x: i32, y: i32) -> bool {
        self.contains(x, y) && y < self.y + TITLE_H
    }
}

struct Drag {
    id: u32,
    off_x: i32,
    off_y: i32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum KbdLayout {
    En,
    Fa,
}

struct GuiState {
    windows: Vec<Window>,
    next_id: u32,
    drag: Option<Drag>,
    cursor_x: i32,
    cursor_y: i32,
    mouse_down: bool,
    abs_x: i32,
    abs_y: i32,
    has_abs: bool,
    rel_x: i32,
    rel_y: i32,
    layout: KbdLayout,
    shift: bool,
    alt: bool,
    altgr: bool,
    caps: bool,
    term_lines: Vec<String>,
    term_input: String,
    ramfs: Ramfs,
}

impl GuiState {
    fn new() -> Self {
        let mut ramfs = Ramfs::new();
        ramfs.seed();
        GuiState {
            windows: Vec::new(),
            next_id: 1,
            drag: None,
            cursor_x: 360,
            cursor_y: 210,
            mouse_down: false,
            abs_x: 16384,
            abs_y: 16384,
            has_abs: false,
            rel_x: 0,
            rel_y: 0,
            layout: KbdLayout::En,
            shift: false,
            alt: false,
            altgr: false,
            caps: false,
            term_lines: Vec::new(),
            term_input: String::new(),
            ramfs,
        }
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn find(&self, id: u32) -> Option<&Window> {
        self.windows.iter().find(|w| w.id == id)
    }

    fn find_mut(&mut self, id: u32) -> Option<&mut Window> {
        self.windows.iter_mut().find(|w| w.id == id)
    }

    fn focused_id(&self) -> Option<u32> {
        self.windows.last().map(|w| w.id)
    }

    fn terminal_open(&self) -> bool {
        self.windows.iter().any(|w| w.kind == WinKind::Terminal)
    }

    fn raise(&mut self, id: u32) {
        if let Some(pos) = self.windows.iter().position(|w| w.id == id) {
            let w = self.windows.remove(pos);
            self.windows.push(w);
        }
    }

    fn open_viewer(&mut self, path: &str) -> Option<u32> {
        let full = ramfs::normalize(path);
        let bytes = self.ramfs.read(&full)?.len();
        if let Some(pos) = self.windows.iter().position(|w| w.kind == WinKind::Viewer) {
            let id;
            {
                let w = &mut self.windows[pos];
                w.path = full.clone();
                w.title = format!("Viewer: {}", full);
                w.x = w.x.min(FB_WIDTH as i32 - w.w);
                w.y = w.y.min(FB_HEIGHT as i32 - w.h);
                id = w.id;
            }
            self.raise(id);
            serial_line("[gui]", &format!("viewer path={} ({} bytes)", full, bytes));
            return Some(id);
        }
        let id = self.alloc_id();
        let x = 690;
        let y = 104;
        let w = 550;
        let h = 420;
        self.windows.push(Window {
            id,
            kind: WinKind::Viewer,
            title: format!("Viewer: {}", full),
            path: full.clone(),
            x,
            y,
            w,
            h,
        });
        serial_line("[gui]", &format!("viewer path={} ({} bytes)", full, bytes));
        Some(id)
    }
}

pub fn mark_dirty() {
    DIRTY.store(true, Ordering::Relaxed);
}

pub fn take_dirty() -> bool {
    DIRTY.swap(false, Ordering::Relaxed)
}

fn state() -> &'static mut GuiState {
    unsafe { &mut *GUI_STATE }
}

/// Allocate the backbuffer and create the initial desktop windows.
pub fn init(uart: &mut Uart) -> bool {
    let frames_needed = (FB_WIDTH * FB_HEIGHT * 4 + PAGE_SIZE - 1) / PAGE_SIZE;
    let mut base = 0usize;
    for i in 0..frames_needed {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    base = pa;
                } else if pa != base + i * PAGE_SIZE {
                    let _ = writeln!(uart, "  gui: backbuffer frames not contiguous");
                    return false;
                }
            }
            None => {
                let _ = writeln!(uart, "  gui: out of frames for backbuffer");
                return false;
            }
        }
    }
    BACK_ADDR.store(base as u64, Ordering::Relaxed);
    let _ = writeln!(
        uart,
        "  gui: backbuffer {}x{} at {:#x} ({} frames)",
        FB_WIDTH, FB_HEIGHT, base, frames_needed
    );

    let mut st = Box::new(GuiState::new());
    let _ = writeln!(uart, "  ramfs: {} files seeded", st.ramfs.len());
    // If a ParsaFS snapshot is present on virtio-blk, it replaces the
    // seeded ramfs so files persist across reboots.
    if super::blk::ready() {
        match super::blk::load_ramfs(&mut st.ramfs) {
            Ok((n, bytes)) => {
                let _ = writeln!(
                    uart,
                    "  pfs: loaded {} files ({} bytes) from ParsaFS on virtio-blk",
                    n, bytes
                );
            }
            Err("empty") => {
                let _ = writeln!(
                    uart,
                    "  pfs: no ParsaFS snapshot on disk yet, using seeded ramfs ({} files)",
                    st.ramfs.len()
                );
            }
            Err(e) => {
                let _ = writeln!(
                    uart,
                    "  pfs: load error: {} (keeping seeded ramfs, {} files)",
                    e,
                    st.ramfs.len()
                );
            }
        }
    } else {
        let _ = writeln!(
            uart,
            "  pfs: no block device, using seeded ramfs ({} files)",
            st.ramfs.len()
        );
    }

    // Terminal window (bottom of the z-order); viewer on top/right.
    let term_id = st.alloc_id();
    st.windows.push(Window {
        id: term_id,
        kind: WinKind::Terminal,
        title: String::from("Terminal - ParsaOS shell"),
        path: String::new(),
        x: 36,
        y: 58,
        w: 620,
        h: 470,
    });
    let viewer_id = st.alloc_id();
    st.windows.push(Window {
        id: viewer_id,
        kind: WinKind::Viewer,
        title: String::from("Viewer: /notes/fa.txt"),
        path: String::from("/notes/fa.txt"),
        x: 690,
        y: 104,
        w: 550,
        h: 420,
    });
    // Terminal is focused initially (top of z-order).
    st.raise(term_id);
    let _ = writeln!(
        uart,
        "  gui: terminal window id={} 620x470, viewer id={} 550x420 (/notes/fa.txt)",
        term_id, viewer_id
    );
    st.term_lines.push(String::from("ParsaOS 0.15 shell ready - type 'help'"));
    st.term_lines.push(String::from("Click a titlebar to drag; X closes."));

    unsafe {
        GUI_STATE = Box::into_raw(st);
    }
    DIRTY.store(false, Ordering::Relaxed);
    render();
    true
}

// ---------------------------------------------------------------------
// Rendering.

fn draw_desktop(st: &GuiState) {
    reset_clip();
    // Background: deep navy with a few horizontal gradient bands.
    scr_rect(0, 0, FB_WIDTH as i32, FB_HEIGHT as i32, 0x061226);
    let bands = 16;
    for b in 0..bands {
        let t = b as u32;
        let r = 0x06 + t * 0x04 / bands as u32;
        let g = 0x12 + t * 0x08 / bands as u32;
        let bl = 0x26 + t * 0x14 / bands as u32;
        let y = TOPBAR_H + (b * (FB_HEIGHT as i32 - TOPBAR_H)) / bands;
        let h = (FB_HEIGHT as i32 - TOPBAR_H) / bands + 1;
        scr_rect(0, y, FB_WIDTH as i32, h, (r << 16) | (g << 8) | bl);
    }
    // Subtle desktop hint below the windows.
    scr_text(24, 606, 0x1C5270, "ParsaOS M15 desktop");
    scr_text(24, 634, 0x163E57, "drag titlebar / click to raise / X closes");

    // Top bar.
    scr_rect(0, 0, FB_WIDTH as i32, TOPBAR_H, 0x0B1D33);
    scr_rect(0, TOPBAR_H - 2, FB_WIDTH as i32, 2, 0x2EC4B6);
    scr_text(16, 24, 0x7FD4FF, "ParsaOS 0.15");
    let layout = match st.layout {
        KbdLayout::En => "layout: EN",
        KbdLayout::Fa => "layout: FA",
    };
    scr_text(190, 24, 0xFFD166, layout);
    let focus_name = st
        .focused_id()
        .and_then(|id| st.find(id))
        .map(|w| w.kind.name())
        .unwrap_or("desktop");
    scr_text(390, 24, 0xD7E8F5, &format!("focus: {}", focus_name));
    let tick = TICK_COUNT.load(Ordering::Relaxed);
    let tick_s = format!("tick {}", tick);
    let tw = text_width(&tick_s);
    scr_text(FB_WIDTH as i32 - 16 - tw, 24, 0x7FD4FF, &tick_s);
}

fn draw_window_text_line(text: &str, left: i32, right: i32, top: i32, rgb: u32) {
    let baseline = top + FONT_BASELINE;
    if rtl::starts_rtl(text) {
        let w = text_width(text);
        let x = (right - w).max(left);
        scr_text(x, baseline, rgb, text);
    } else {
        scr_text(left, baseline, rgb, text);
    }
}

fn draw_terminal(st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    scr_rect(cx0, cy0, cx1 - cx0, cy1 - cy0, 0x07131F);
    let rows = (((cy1 - cy0) - 8) / LINE_H).max(1) as usize;
    let history_rows = rows.saturating_sub(1);
    let start = st.term_lines.len().saturating_sub(history_rows);
    for (i, line) in st.term_lines[start..].iter().enumerate() {
        let top = cy0 + 4 + i as i32 * LINE_H;
        draw_window_text_line(line, cx0 + 8, cx1 - 8, top, 0xD7E8F5);
    }
    // Input row at the bottom of the terminal content area.
    let top = cy0 + 4 + history_rows as i32 * LINE_H;
    let prompt = format!("parsa> {}", st.term_input);
    let pw = scr_text(cx0 + 8, top + FONT_BASELINE, 0x7FD4FF, &prompt);
    let focused = st.focused_id() == Some(win.id);
    if focused {
        scr_rect(cx0 + 8 + pw + 2, top + 4, 2, 20, 0xFFFFFF);
    }
}

fn draw_viewer(st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    // Paper-colored content area so the Persian shaping is easy to read.
    scr_rect(cx0, cy0, cx1 - cx0, cy1 - cy0, 0xF7F3EA);
    let content = st.ramfs.read_string(&win.path);
    match content {
        None => {
            draw_window_text_line("file not found", cx0 + 10, cx1 - 10, cy0 + 8, 0xA02020);
        }
        Some(text) => {
            let mut y = cy0 + 8;
            let mut shown = 0usize;
            for line in text.lines() {
                if y + LINE_H > cy1 {
                    break;
                }
                draw_window_text_line(line, cx0 + 10, cx1 - 10, y, 0x16202B);
                y += LINE_H;
                shown += 1;
            }
            if shown == 0 {
                draw_window_text_line("(empty)", cx0 + 10, cx1 - 10, cy0 + 8, 0x555555);
            }
        }
    }
}

fn draw_window(st: &GuiState, win: &Window, focused: bool) {
    // Drop shadow.
    set_clip(0, 0, FB_WIDTH as i32, FB_HEIGHT as i32);
    scr_rect(win.x + 6, win.y + 6, win.w, win.h, 0x030A14);
    // Window body + border.
    set_clip(win.x, win.y, win.x + win.w, win.y + win.h);
    scr_rect(win.x, win.y, win.w, win.h, 0x0E2238);
    scr_frame(win.x, win.y, win.w, win.h, if focused { 0x2EC4B6 } else { 0x2A4A66 });
    // Titlebar.
    let bar = if focused { 0x164A6A } else { 0x14293E };
    scr_rect(win.x + 2, win.y + 2, win.w - 4, TITLE_H - 2, bar);
    scr_text(win.x + 12, win.y + 23, 0xF2F8FF, &win.title);
    // Close box.
    let cb_hover = false;
    let cb = if cb_hover { 0xE74C3C } else { 0xC0392B };
    scr_rect(win.x + win.w - 28, win.y + 6, 20, 20, cb);
    scr_text(win.x + win.w - 25, win.y + 24, 0xFFFFFF, "x");

    // Content.
    let cx0 = win.x + 2;
    let cy0 = win.y + TITLE_H;
    let cx1 = win.x + win.w - 2;
    let cy1 = win.y + win.h - 2;
    set_clip(cx0, cy0, cx1, cy1);
    match win.kind {
        WinKind::Terminal => draw_terminal(st, win, cx0, cy0, cx1, cy1),
        WinKind::Viewer => draw_viewer(st, win, cx0, cy0, cx1, cy1),
    }
    reset_clip();
}

const CURSOR: [&str; 20] = [
    "BB..............",
    "BWB.............",
    "BWWB............",
    "BWWWB...........",
    "BWWWWB..........",
    "BWWWWWB.........",
    "BWWWWWWB........",
    "BWWWWWWWB.......",
    "BWWWWWWWWB......",
    "BWWWWWWWWWB.....",
    "BWWWWWWWWWWB....",
    "BWWWWWWWWWWWB...",
    "BWWWWWWBBBWWWB..",
    "BWWWWB...BWWWB..",
    "BWWWB.....BWWWB.",
    "BWWB.......BWWWB",
    "BWB.........BWWB",
    "BB...........BBB",
    "B.............B.",
    "................",
];

fn draw_cursor(st: &GuiState) {
    reset_clip();
    let fill = if st.mouse_down { 0x7FD4FF } else { 0xFFFFFF };
    for (row, line) in CURSOR.iter().enumerate() {
        for (col, ch) in line.bytes().enumerate() {
            match ch {
                b'B' => scr_pixel(st.cursor_x + col as i32, st.cursor_y + row as i32, 0x000000),
                b'W' => scr_pixel(st.cursor_x + col as i32, st.cursor_y + row as i32, fill),
                _ => {}
            }
        }
    }
}

pub fn render() {
    unsafe {
        if GUI_STATE.is_null() {
            return;
        }
    }
    let st = state();
    draw_desktop(st);
    let focused = st.focused_id();
    // Copy the window list references out via index loop to satisfy the
    // borrow checker while drawing (draw only reads state).
    for i in 0..st.windows.len() {
        let win = &st.windows[i];
        draw_window(st, win, focused == Some(win.id));
    }
    draw_cursor(st);
    screen_flush();
}

// ---------------------------------------------------------------------
// Input processing (main loop).

fn on_mouse_sync(st: &mut GuiState) {
    let (nx, ny) = if st.has_abs {
        let px = (st.abs_x.clamp(0, 32767) * (FB_WIDTH as i32 - 1) + 16383) / 32767;
        let py = (st.abs_y.clamp(0, 32767) * (FB_HEIGHT as i32 - 1) + 16383) / 32767;
        (px, py)
    } else {
        (
            (st.cursor_x + st.rel_x).clamp(0, FB_WIDTH as i32 - 1),
            (st.cursor_y + st.rel_y).clamp(0, FB_HEIGHT as i32 - 1),
        )
    };
    st.rel_x = 0;
    st.rel_y = 0;
    let moved = nx != st.cursor_x || ny != st.cursor_y;
    st.cursor_x = nx;
    st.cursor_y = ny;
    if !moved {
        return;
    }
    if let Some(mut drag) = st.drag.take() {
        if let Some(win) = st.find_mut(drag.id) {
            let max_x = FB_WIDTH as i32 - win.w;
            let max_y = FB_HEIGHT as i32 - win.h;
            win.x = (nx - drag.off_x).clamp(0, max_x);
            win.y = (ny - drag.off_y).clamp(TOPBAR_H, max_y.max(TOPBAR_H));
            let kind = win.kind.name();
            let (wx, wy) = (win.x, win.y);
            serial_line(
                "[gui]",
                &format!("drag {} -> ({}, {}) at ({}, {})", kind, wx, wy, nx, ny),
            );
        }
        st.drag = Some(drag);
        mark_dirty();
    } else {
        serial_line("[mouse]", &format!("move ({}, {})", nx, ny));
        mark_dirty();
    }
}

fn on_mouse_down(st: &mut GuiState) {
    st.mouse_down = true;
    let (x, y) = (st.cursor_x, st.cursor_y);
    serial_line("[mouse]", &format!("click at ({}, {})", x, y));
    // Hit-test topmost first.
    let hit = st
        .windows
        .iter()
        .rev()
        .find(|w| w.contains(x, y))
        .map(|w| w.id);
    let Some(id) = hit else {
        serial_line("[gui]", &format!("click desktop at ({}, {})", x, y));
        mark_dirty();
        return;
    };
    let (name, close, titlebar, off_x, off_y) = {
        let w = st.find(id).unwrap();
        (
            w.kind.name(),
            w.close_hit(x, y),
            w.titlebar(x, y),
            x - w.x,
            y - w.y,
        )
    };
    if close {
        if let Some(pos) = st.windows.iter().position(|w| w.id == id) {
            st.windows.remove(pos);
        }
        st.drag = None;
        serial_line("[gui]", &format!("close {} (id {})", name, id));
        mark_dirty();
        return;
    }
    st.raise(id);
    serial_line("[gui]", &format!("focus {} (id {})", name, id));
    if titlebar {
        st.drag = Some(Drag { id, off_x, off_y });
        serial_line("[gui]", &format!("drag start {} at ({}, {})", name, x, y));
    }
    mark_dirty();
}

fn on_mouse_up(st: &mut GuiState) {
    st.mouse_down = false;
    let (x, y) = (st.cursor_x, st.cursor_y);
    serial_line("[mouse]", &format!("release at ({}, {})", x, y));
    if let Some(drag) = st.drag.take() {
        if let Some(win) = st.find(drag.id) {
            serial_line(
                "[gui]",
                &format!("drag end {} at ({}, {}) -> ({}, {})", win.kind.name(), x, y, win.x, win.y),
            );
        }
    }
    mark_dirty();
}

fn toggle_layout(st: &mut GuiState) {
    st.layout = if st.layout == KbdLayout::En {
        KbdLayout::Fa
    } else {
        KbdLayout::En
    };
    let mut uart = Uart;
    let _ = writeln!(
        uart,
        "\n[layout: {}]",
        if st.layout == KbdLayout::Fa { "FA" } else { "EN" }
    );
    mark_dirty();
}

fn evdev_to_hid(code: u16) -> u8 {
    match code {
        30 => 0x04,
        48 => 0x05,
        46 => 0x06,
        32 => 0x07,
        18 => 0x08,
        33 => 0x09,
        34 => 0x0A,
        35 => 0x0B,
        23 => 0x0C,
        36 => 0x0D,
        37 => 0x0E,
        38 => 0x0F,
        50 => 0x10,
        49 => 0x11,
        24 => 0x12,
        25 => 0x13,
        16 => 0x14,
        19 => 0x15,
        31 => 0x16,
        20 => 0x17,
        22 => 0x18,
        47 => 0x19,
        17 => 0x1A,
        45 => 0x1B,
        21 => 0x1C,
        44 => 0x1D,
        2..=10 => 0x1E + (code - 2) as u8,
        11 => 0x27,
        12 => 0x2D,
        13 => 0x2E,
        26 => 0x2F,
        27 => 0x30,
        43 => 0x31,
        39 => 0x33,
        40 => 0x34,
        41 => 0x35,
        51 => 0x36,
        52 => 0x37,
        53 => 0x38,
        57 => 0x2C,
        _ => 0,
    }
}

fn latin_char(hid: u8, shift: bool, caps: bool) -> Option<char> {
    let upper = shift ^ caps;
    let c = match hid {
        0x04..=0x1D => {
            let base = if upper { b'A' } else { b'a' };
            (base + (hid - 0x04)) as char
        }
        0x1E..=0x27 => {
            let digits = b"1234567890";
            let shifted = b"!@#$%^&*()";
            if shift {
                shifted[(hid - 0x1E) as usize] as char
            } else {
                digits[(hid - 0x1E) as usize] as char
            }
        }
        0x2C => ' ',
        0x2D => if shift { '_' } else { '-' },
        0x2E => if shift { '+' } else { '=' },
        0x2F => if shift { '{' } else { '[' },
        0x30 => if shift { '}' } else { ']' },
        0x31 => if shift { '|' } else { '\\' },
        0x33 => if shift { ':' } else { ';' },
        0x34 => if shift { '"' } else { '\'' },
        0x35 => if shift { '~' } else { '`' },
        0x36 => if shift { '<' } else { ',' },
        0x37 => if shift { '>' } else { '.' },
        0x38 => if shift { '?' } else { '/' },
        _ => return None,
    };
    Some(c)
}

fn fa_char(hid: u8, shift: bool, altgr: bool) -> Option<char> {
    let pick = |e: super::keymap_fa::Entry| {
        let c = if altgr { e.3 } else if shift { e.2 } else { e.1 };
        if c == super::keymap_fa::N {
            None
        } else {
            Some(c)
        }
    };
    if (0x04..=0x1D).contains(&hid) {
        let (n, s, a) = super::keymap_fa::FA_LETTERS[(hid - 0x04) as usize];
        return pick((hid, n, s, a));
    }
    for &e in super::keymap_fa::FA.iter().chain(super::keymap_fa::COMMON.iter()) {
        if e.0 == hid {
            return pick(e);
        }
    }
    None
}

fn on_key(st: &mut GuiState, code: u16, value: u32) {
    let pressed = value == 1;
    let repeated = value == 2;
    let mut uart = Uart;
    match code {
        42 | 54 => {
            if pressed && st.alt {
                toggle_layout(st);
            }
            st.shift = pressed || repeated;
        }
        56 => {
            if pressed && st.shift {
                toggle_layout(st);
            }
            st.alt = pressed || repeated;
        }
        100 => {
            st.altgr = pressed || repeated;
        }
        58 => {
            if pressed {
                st.caps = !st.caps;
            }
        }
        14 => {
            if (pressed || repeated) && !st.term_input.is_empty() {
                st.term_input.pop();
                mark_dirty();
            }
        }
        28 => {
            if pressed {
                submit_terminal_line(st);
            }
        }
        _ => {
            if !pressed && !repeated {
                return;
            }
            let hid = evdev_to_hid(code);
            if hid == 0 {
                return;
            }
            let c = match st.layout {
                KbdLayout::En => latin_char(hid, st.shift, st.caps),
                KbdLayout::Fa => fa_char(hid, st.shift, st.altgr),
            };
            if let Some(c) = c {
                if st.terminal_open() {
                    st.term_input.push(c);
                    let _ = write!(uart, "{}", c);
                    mark_dirty();
                }
            }
        }
    }
}

pub fn on_input(ev: InputEvent) {
    unsafe {
        if GUI_STATE.is_null() {
            return;
        }
    }
    let st = state();
    match ev {
        InputEvent::Key { code, value, .. } => on_key(st, code, value),
        InputEvent::MouseAbs { axis, value } => {
            if axis == 0 {
                st.abs_x = value;
            } else if axis == 1 {
                st.abs_y = value;
            }
            st.has_abs = true;
        }
        InputEvent::MouseRel { axis, value } => {
            if axis == 0 {
                st.rel_x += value;
            } else if axis == 1 {
                st.rel_y += value;
            }
            st.has_abs = false;
        }
        InputEvent::MouseBtn { down } => {
            if down {
                if !st.mouse_down {
                    on_mouse_down(st);
                }
            } else {
                on_mouse_up(st);
            }
        }
        InputEvent::MouseSyn => on_mouse_sync(st),
    }
}

// ---------------------------------------------------------------------
// Shell.

fn push_term_line(st: &mut GuiState, line: &str) {
    st.term_lines.push(line.to_string());
    if st.term_lines.len() > 300 {
        let drop_n = st.term_lines.len() - 300;
        st.term_lines.drain(0..drop_n);
    }
}

fn shell_log(st: &mut GuiState, line: &str) {
    push_term_line(st, line);
    let mut uart = Uart;
    let _ = writeln!(uart, "[shell] {}", line);
}

fn submit_terminal_line(st: &mut GuiState) {
    let line = core::mem::take(&mut st.term_input);
    let trimmed = line.trim();
    let mut uart = Uart;
    let _ = writeln!(uart, "[shell] parsa> {}", trimmed);
    push_term_line(st, &format!("parsa> {}", trimmed));
    shell_exec(st, trimmed);
    mark_dirty();
}

fn shell_exec(st: &mut GuiState, line: &str) {
    if line.is_empty() {
        return;
    }
    let mut split = line.splitn(2, ' ');
    let cmd = split.next().unwrap_or("");
    let arg = split.next().unwrap_or("").trim();
    match cmd {
        "help" => {
            shell_log(st, "ParsaOS shell commands:");
            shell_log(st, "  help             this list");
            shell_log(st, "  ls [dir]         list ramfs files");
            shell_log(st, "  cat <file>       print a file");
            shell_log(st, "  write <f> <text> write text to a file");
            shell_log(st, "  touch <file>     create empty file");
            shell_log(st, "  rm <file>        remove a file");
            shell_log(st, "  echo <text>      print text (FA/EN)");
            shell_log(st, "  open <file>      show file in viewer");
            shell_log(st, "  windows          list open windows");
            shell_log(st, "  uname / uptime   system info");
            shell_log(st, "  sync             save ramfs to ParsaFS disk");
            shell_log(st, "  parsa            run ParsaLang demo (hello.pbc)");
            shell_log(st, "  clear            clear terminal");
        }
        "ls" => {
            let dir = if arg.is_empty() { "/" } else { arg };
            let entries = st.ramfs.list_dir(dir);
            if entries.is_empty() {
                shell_log(st, "(empty)");
            } else {
                let joined = entries.join("  ");
                shell_log(st, &joined);
            }
        }
        "cat" => {
            if arg.is_empty() {
                shell_log(st, "usage: cat <file>");
            } else if let Some(text) = st.ramfs.read_string(arg) {
                let mut count = 0usize;
                for l in text.lines() {
                    if count >= 40 {
                        shell_log(st, "... (truncated)");
                        break;
                    }
                    shell_log(st, l);
                    count += 1;
                }
            } else {
                shell_log(st, &format!("cat: no such file: {}", arg));
            }
        }
        "echo" => {
            shell_log(st, arg);
        }
        "write" => {
            let mut it = arg.splitn(2, ' ');
            let path = it.next().unwrap_or("").trim();
            let data = it.next().unwrap_or("");
            if path.is_empty() {
                shell_log(st, "usage: write <file> <text>");
            } else {
                let n = st.ramfs.put(path, data.as_bytes());
                shell_log(
                    st,
                    &format!("wrote {} ({} bytes)", ramfs::normalize(path), n),
                );
            }
        }
        "touch" => {
            if arg.is_empty() {
                shell_log(st, "usage: touch <file>");
            } else {
                st.ramfs.put(arg, b"");
                shell_log(st, &format!("touched {}", ramfs::normalize(arg)));
            }
        }
        "rm" => {
            if arg.is_empty() {
                shell_log(st, "usage: rm <file>");
            } else if st.ramfs.remove(arg) {
                shell_log(st, &format!("removed {}", ramfs::normalize(arg)));
            } else {
                shell_log(st, &format!("rm: no such file: {}", arg));
            }
        }
        "open" => {
            if arg.is_empty() {
                shell_log(st, "usage: open <file>");
            } else if st.ramfs.read(arg).is_some() {
                let shown = ramfs::normalize(arg);
                st.open_viewer(&shown);
                shell_log(st, &format!("opened {} in viewer", shown));
            } else {
                shell_log(st, &format!("open: no such file: {}", arg));
            }
        }
        "windows" => {
            let mut parts: Vec<String> = Vec::new();
            for w in &st.windows {
                parts.push(format!(
                    "{}#{} ({},{} {}x{})",
                    w.kind.name(),
                    w.id,
                    w.x,
                    w.y,
                    w.w,
                    w.h
                ));
            }
            let s = if parts.is_empty() {
                String::from("(none)")
            } else {
                parts.join(" | ")
            };
            shell_log(st, &s);
        }
        "sync" => {
            if !super::blk::ready() {
                shell_log(st, "sync: no virtio-blk device attached");
            } else {
                match super::blk::save_ramfs(&st.ramfs) {
                    Ok((files, bytes)) => {
                        let msg = format!(
                            "synced {} files ({} bytes) to ParsaFS on virtio-blk",
                            files, bytes
                        );
                        shell_log(st, &msg);
                    }
                    Err(e) => {
                        let msg = format!("sync failed: {}", e);
                        shell_log(st, &msg);
                    }
                }
            }
        }
        "parsa" => {
            if !arg.is_empty() && arg != "hello" && arg != "/app/hello.pbc" {
                shell_log(st, "parsa: usage: parsa   (runs embedded hello.pbc)");
            } else {
                run_parsa_demo(st);
            }
        }
        "uname" => {
            shell_log(st, "ParsaOS 0.15 aarch64 (QEMU virt) gui+ramfs+shell+blk+parsavm");
        }
        "uptime" => {
            let ticks = TICK_COUNT.load(Ordering::Relaxed);
            let s = format!("up {}s ({} ticks)", ticks, ticks);
            shell_log(st, &s);
        }
        "clear" => {
            st.term_lines.clear();
        }
        _ => {
            shell_log(st, &format!("unknown command: {} (try help)", cmd));
        }
    }
}


fn run_parsa_demo(st: &mut GuiState) {
    let bytes = super::vm::HELLO_PBC;
    let mut uart = Uart;
    let _ = writeln!(
        uart,
        "[parsa] running embedded hello.pbc ({} bytes)",
        bytes.len()
    );
    push_term_line(
        st,
        &format!("ParsaLang VM: hello.pbc ({} bytes)", bytes.len()),
    );
    match super::vm::run(bytes) {
        Ok((output, steps)) => {
            for line in output.lines() {
                let _ = writeln!(uart, "[parsa] {}", line);
                push_term_line(st, &format!("  {}", line));
            }
            let ok = format!("ok: ran in {} instructions", steps);
            let _ = writeln!(uart, "[parsa] {}", ok);
            push_term_line(st, &format!("[{}]", ok));
        }
        Err(e) => {
            let _ = writeln!(uart, "[parsa] error: {}", e);
            push_term_line(st, &format!("parsa: error: {}", e));
        }
    }
}

/// Read the raw backbuffer pointer for tests/debugging (unused in normal build).
#[allow(dead_code)]
pub fn backbuffer_addr() -> u64 {
    BACK_ADDR.load(Ordering::Relaxed)
}
