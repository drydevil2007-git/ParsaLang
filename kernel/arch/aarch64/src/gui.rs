//! Milestone 13: GUI / window manager (integrated from the PR stack
//! onto the modular kernel).
//!
//! The compositor draws into a second 1280x720 XRGB8888 backbuffer
//! (900 frames from the frame allocator) and flushes it to the ramfb
//! buffer with one copy + cache clean. Windows live in a z-ordered
//! `Vec` (bottom..top): clicking a window raises/focuses it, its
//! titlebar drags it, and its close box removes it. Two windows host
//! the built-in apps: a terminal (the milestone-11 shell task owns
//! the edit line/history and command execution in `shell.rs`; this
//! module only renders them) and a viewer showing Persian/English
//! files such as `/notes/fa.txt` from the shared ramfs
//! (`ramfs.rs`), shaped with `kernel/text/rtl.rs` and the generated
//! glyph atlas (`font_fa.rs` chunks, 36px, drawn scaled 2/3 to the
//! 24px metrics this layout was designed for).
//!
//! Concurrency (single core, same protocol as the rest of the
//! kernel): every access to GUI state happens with IRQs masked —
//! mouse events in the IRQ handler / idle poll, shell commands
//! (`open`/`windows`/`terminal`) in the shell task's masked batch,
//! and rendering here masks IRQs itself — so no task can be
//! preempted mid-update and the compositor never sees torn state.
//! IRQs never render; they update state and set the dirty flag, and
//! the idle loop / shell task / task C repaint via
//! `render_if_dirty`. Keyboard decoding stays in `input.rs`
//! (key ring -> shell task), superseding the PR's unified event
//! ring and in-GUI shell.

use crate::*;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use core::sync::atomic::AtomicBool;
use alloc::vec::Vec;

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
    // Intersect with the clip rect, then fill rows directly (the
    // per-pixel path was the compositor's hot spot in TCG).
    let (cx0, cy0, cx1, cy1) = unsafe { *core::ptr::addr_of!(CLIP) };
    let x0 = x.max(cx0).max(0);
    let y0 = y.max(cy0).max(0);
    let x1 = (x + w).min(cx1).min(FB_WIDTH as i32);
    let y1 = (y + h).min(cy1).min(FB_HEIGHT as i32);
    let base = BACK_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 || x1 <= x0 || y1 <= y0 {
        return;
    }
    let rgb = rgb & 0x00FF_FFFF;
    for yy in y0..y1 {
        let row = unsafe {
            core::slice::from_raw_parts_mut(
                (base + (yy as usize * FB_WIDTH + x0 as usize) * 4) as *mut u32,
                (x1 - x0) as usize,
            )
        };
        row.fill(rgb);
    }
}

fn scr_frame(x: i32, y: i32, w: i32, h: i32, rgb: u32) {
    scr_rect(x, y, w, 2, rgb);
    scr_rect(x, y + h - 2, w, 2, rgb);
    scr_rect(x, y, 2, h, rgb);
    scr_rect(x + w - 2, y, 2, h, rgb);
}

/// The atlas is rendered at 36px (milestone 7); this layout's
/// metrics (LINE_H/TITLE_H/TOPBAR_H) assume 24px, so glyphs are
/// drawn scaled 2/3 with nearest-neighbour alpha sampling.
fn scale23(v: i32) -> i32 {
    (v * 2).div_euclid(3)
}

fn glyph_advance(ch: char) -> i32 {
    font_fa::glyph(ch).map_or(8, |g| scale23(g.advance as i32).max(1))
}

/// Draw one glyph with its pen at (x, baseline), returning its advance.
fn draw_glyph(x: i32, baseline: i32, ch: char, rgb: u32) -> i32 {
    let Some(g) = font_fa::glyph(ch) else {
        return 8;
    };
    let gx = x + scale23(g.x_off as i32);
    let gy = baseline + scale23(g.y_off as i32);
    let dw = scale23(g.w as i32).max(0);
    let dh = scale23(g.h as i32).max(0);
    for dy in 0..dh {
        let row = (dy * 3 / 2) as usize;
        for dx in 0..dw {
            let col = (dx * 3 / 2) as usize;
            let a = font_fa::alpha(g, col, row);
            if a > 0 {
                scr_blend(gx + dx, gy + dy, rgb, a);
            }
        }
    }
    glyph_advance(ch)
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
            w += glyph_advance(seen.ch);
        }
        w
    } else {
        let mut w = 0;
        for ch in text.chars() {
            if ch == '\t' {
                w += 32;
            } else if ch >= ' ' {
                w += glyph_advance(ch);
            }
        }
        w
    }
}

fn screen_flush() {
    let back = BACK_ADDR.load(Ordering::Relaxed) as usize;
    let front = FB_ADDR.load(Ordering::Relaxed) as usize;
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

struct GuiState {
    windows: Vec<Window>,
    next_id: u32,
    drag: Option<Drag>,
    cursor_x: i32,
    cursor_y: i32,
    mouse_down: bool,
    /// Pending pointer position (scaled to framebuffer pixels by
    /// the input layer's ABS_INFO ranges), committed on EV_SYN —
    /// the milestone-8 protocol, kept over the PR's raw 0..32767
    /// assumption.
    pending_x: i32,
    pending_y: i32,
}

impl GuiState {
    fn new() -> Self {
        GuiState {
            windows: Vec::new(),
            next_id: 1,
            drag: None,
            cursor_x: 360,
            cursor_y: 210,
            mouse_down: false,
            pending_x: 360,
            pending_y: 210,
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
        let full = crate::ramfs::normalize(path);
        let bytes = crate::ramfs::ramfs().read(&full)?.len();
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

/// Open (or retarget + raise) the viewer window for `path`.
/// Called by the shell `open` command with IRQs masked.
pub(crate) fn open_viewer(path: &str) -> bool {
    if unsafe { GUI_STATE.is_null() } {
        return false;
    }
    let ok = state().open_viewer(path).is_some();
    if ok {
        mark_dirty();
    }
    ok
}

/// Reopen the terminal window if it was closed (shell `terminal`
/// command; the shell task itself keeps running either way).
pub(crate) fn open_terminal() {
    if unsafe { GUI_STATE.is_null() } {
        return;
    }
    let st = state();
    if st.terminal_open() {
        if let Some(id) = st
            .windows
            .iter()
            .find(|w| w.kind == WinKind::Terminal)
            .map(|w| w.id)
        {
            st.raise(id);
        }
    } else {
        let id = st.alloc_id();
        st.windows.push(Window {
            id,
            kind: WinKind::Terminal,
            title: String::from("Terminal - ParsaOS shell"),
            path: String::new(),
            x: 36,
            y: 58,
            w: 620,
            h: 470,
        });
        serial_line("[gui]", &format!("open terminal (id {})", id));
    }
    mark_dirty();
}

/// `windows` shell command output: "terminal#1 (36,58 620x470) | ...".
pub(crate) fn windows_list() -> String {
    if unsafe { GUI_STATE.is_null() } {
        return String::from("(no gui)");
    }
    let st = state();
    if st.windows.is_empty() {
        return String::from("(none)");
    }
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
    parts.join(" | ")
}

pub(crate) fn mark_dirty() {
    DIRTY.store(true, Ordering::Relaxed);
}

pub(crate) fn take_dirty() -> bool {
    DIRTY.swap(false, Ordering::Relaxed)
}

fn state() -> &'static mut GuiState {
    unsafe { &mut *GUI_STATE }
}

/// Allocate the backbuffer and create the initial desktop windows.
pub(crate) fn init(uart: &mut Uart) -> bool {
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
    let layout = if unsafe { SHELL_FA } {
        "layout: FA"
    } else {
        "layout: EN"
    };
    scr_text(190, 24, 0xFFD166, layout);
    let focus_name = st
        .focused_id()
        .and_then(|id| st.find(id))
        .map(|w| w.kind.name())
        .unwrap_or("desktop");
    scr_text(390, 24, 0xD7E8F5, &format!("focus: {}", focus_name));
    scr_text(
        580,
        24,
        0xFFD166,
        &format!(
            "tasks A={} B={} C={} sw={}",
            TASK_COUNTERS[0].load(Ordering::Relaxed),
            TASK_COUNTERS[1].load(Ordering::Relaxed),
            TASK_COUNTERS[2].load(Ordering::Relaxed),
            SCHED_SWITCHES.load(Ordering::Relaxed)
        ),
    );
    let tick = TICK_COUNT.load(Ordering::Relaxed);
    let tick_s = format!("tick {}", tick);
    let tw = text_width(&tick_s);
    scr_text(FB_WIDTH as i32 - 16 - tw, 24, 0x7FD4FF, &tick_s);
}

/// Draw one line shaped + bidi-ordered between `left` and `right`
/// (milestone-7 semantics, backbuffer edition): right-aligned when
/// the line starts RTL, or when `prefer_rtl` (FA layout) and
/// nothing is strongly LTR yet; overlong lines shift so the logical
/// end stays visible when `keep_end` (the prompt row); history /
/// viewer lines instead clip at the far edge so their start stays
/// readable. Returns the cursor x for the logical end.
fn draw_text_shaped(
    left: i32,
    right: i32,
    baseline: i32,
    rgb: u32,
    text: &str,
    prefer_rtl: bool,
    keep_end: bool,
) -> i32 {
    let seen = rtl::line(text);
    let width: i32 = seen.iter().map(|v| glyph_advance(v.ch)).sum();
    let right_aligned =
        rtl::starts_rtl(text) || (prefer_rtl && !text.chars().any(|c| c.is_ascii_alphabetic()));
    let start = if right_aligned {
        if keep_end {
            (right - width).max(left)
        } else {
            right - width
        }
    } else if keep_end {
        left.min(right - width)
    } else {
        left
    };
    let mut pen = start;
    let mut prev: Option<(i32, i32)> = None; // (pen, advance) of last base glyph
    let mut cursor_x = if right_aligned { start - 4 } else { start + 2 };
    let mut cursor_at: Option<usize> = None;
    for v in &seen {
        if rtl::mark(v.ch) {
            // Zero-advance vowel mark: centre it over the previous glyph.
            if let Some((prev_pen, prev_adv)) = prev {
                let gw = font_fa::glyph(v.ch).map_or(0, |g| scale23(g.w as i32));
                let mx = prev_pen + (prev_adv - gw) / 2;
                draw_glyph(mx, baseline, v.ch, rgb);
            }
            continue;
        }
        let adv = draw_glyph(pen, baseline, v.ch, rgb);
        if cursor_at.is_none_or(|at| v.at >= at) {
            cursor_at = Some(v.at);
            cursor_x = if v.rtl { pen - 4 } else { pen + adv + 2 };
        }
        prev = Some((pen, adv));
        pen += adv;
    }
    cursor_x
}

fn draw_window_text_line(text: &str, left: i32, right: i32, top: i32, rgb: u32) {
    draw_text_shaped(left, right, top + FONT_BASELINE, rgb, text, false, false);
}

fn draw_terminal(st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    scr_rect(cx0, cy0, cx1 - cx0, cy1 - cy0, 0x07131F);
    // History + edit line are owned by the shell task (shell.rs);
    // rendering runs with IRQs masked, so they cannot change here.
    let (history, line, fa) = unsafe {
        (
            &*(&raw const SHELL_HISTORY),
            &*(&raw const SHELL_LINE),
            SHELL_FA,
        )
    };
    let rows = (((cy1 - cy0) - 8) / LINE_H).max(1) as usize;
    let history_rows = rows.saturating_sub(1);
    let start = history.len().saturating_sub(history_rows);
    for (i, text) in history[start..].iter().enumerate() {
        let top = cy0 + 4 + i as i32 * LINE_H;
        let color = if text.starts_with("parsa> ") {
            0x7FD4FF
        } else {
            0xD7E8F5
        };
        draw_text_shaped(cx0 + 8, cx1 - 8, top + FONT_BASELINE, color, text, fa, false);
    }
    // Input row at the bottom of the terminal content area.
    let top = cy0 + 4 + history_rows as i32 * LINE_H;
    let prompt = format!("parsa> {}", line);
    let cursor_x = draw_text_shaped(
        cx0 + 8,
        cx1 - 8,
        top + FONT_BASELINE,
        0xFFFFFF,
        &prompt,
        fa,
        true,
    );
    if st.focused_id() == Some(win.id) {
        scr_rect(cursor_x, top + 4, 2, 20, 0x2EC4B6);
    }
}

fn draw_viewer(_st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    // Paper-colored content area so the Persian shaping is easy to read.
    scr_rect(cx0, cy0, cx1 - cx0, cy1 - cy0, 0xF7F3EA);
    let content = crate::ramfs::ramfs().read_string(&win.path);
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
    let cb = 0xC0392B;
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

/// Compose the desktop into the backbuffer and flush it. Masks
/// IRQs for the whole compose so mouse/shell state cannot change
/// mid-frame (single-core serialization, see module docs).
pub(crate) fn render() {
    if unsafe { GUI_STATE.is_null() } || FB_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    let daif: u64;
    unsafe {
        core::arch::asm!("mrs {}, DAIF", out(reg) daif);
        core::arch::asm!("msr DAIFSet, #2");
    }
    let st = state();
    draw_desktop(st);
    let focused = st.focused_id();
    for i in 0..st.windows.len() {
        let win = &st.windows[i];
        draw_window(st, win, focused == Some(win.id));
    }
    draw_cursor(st);
    screen_flush();
    unsafe { core::arch::asm!("msr DAIF, {}", in(reg) daif) };
}

/// Repaint if anything marked the desktop dirty (tick, mouse,
/// shell output). Called from the idle loop, the shell task and
/// task C — never from IRQ context.
pub(crate) fn render_if_dirty() {
    if take_dirty() {
        render();
    }
}

// ---------------------------------------------------------------------
// Input processing (main loop).

/// Commit the pending pointer position (EV_SYN, or just before a
/// button event so a click lands where the pointer actually is).
fn on_mouse_sync(st: &mut GuiState) {
    let nx = st.pending_x.clamp(0, FB_WIDTH as i32 - 1);
    let ny = st.pending_y.clamp(0, FB_HEIGHT as i32 - 1);
    let moved = nx != st.cursor_x || ny != st.cursor_y;
    st.cursor_x = nx;
    st.cursor_y = ny;
    if !moved {
        return;
    }
    if let Some(drag) = st.drag.take() {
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
    } else {
        serial_line("[mouse]", &format!("move ({}, {})", nx, ny));
    }
    mark_dirty();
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

/// One evdev event from the pointer device, dispatched by
/// `input_poll` in `input.rs` (IRQ handler or idle poll, IRQs
/// masked either way). Absolute axes are scaled with the device
/// ranges from config space (milestone 8), relative deltas
/// accumulate; both commit on EV_SYN.
pub(crate) fn on_mouse_event(ev_type: u16, code: u16, value: u32) {
    if unsafe { GUI_STATE.is_null() } {
        return;
    }
    let st = state();
    match ev_type {
        EV_ABS => match code {
            0 => {
                st.pending_x =
                    scale_abs(value, unsafe { MOUSE_ABS_X }, FB_WIDTH as i32)
            }
            1 => {
                st.pending_y =
                    scale_abs(value, unsafe { MOUSE_ABS_Y }, FB_HEIGHT as i32)
            }
            _ => {} // ABS_PRESSURE etc.: ignored
        },
        EV_REL => match code {
            0 => {
                st.pending_x =
                    (st.pending_x + value as i32).clamp(0, FB_WIDTH as i32 - 1)
            }
            1 => {
                st.pending_y =
                    (st.pending_y + value as i32).clamp(0, FB_HEIGHT as i32 - 1)
            }
            _ => {} // wheel etc.: ignored for now
        },
        EV_KEY => {
            // BTN_LEFT and the touch/pen equivalents all press.
            if matches!(code, BTN_LEFT | 0x145 | 0x14a | 0x14b) {
                on_mouse_sync(st);
                if value != 0 {
                    if !st.mouse_down {
                        on_mouse_down(st);
                    }
                } else {
                    on_mouse_up(st);
                }
            } else if code == BTN_RIGHT && value == 1 {
                on_mouse_sync(st);
                serial_line(
                    "[mouse]",
                    &format!("right click at ({}, {})", st.cursor_x, st.cursor_y),
                );
            } else if code == BTN_MIDDLE && value == 1 {
                on_mouse_sync(st);
                serial_line(
                    "[mouse]",
                    &format!("middle click at ({}, {})", st.cursor_x, st.cursor_y),
                );
            }
        }
        EV_SYN => on_mouse_sync(st),
        _ => {}
    }
}

/// Read the raw backbuffer pointer for tests/debugging (unused in normal build).
#[allow(dead_code)]
pub(crate) fn backbuffer_addr() -> u64 {
    BACK_ADDR.load(Ordering::Relaxed)
}
