//! Milestone 13: GUI / window manager (integrated from the PR stack
//! onto the modular kernel). Milestone 17 redesigns the look after
//! justOS's design language (docs/design.md in justOS, GPL-3.0):
//! glass surfaces (#10121A at 84% over a rich mesh wallpaper, thin
//! light border, top sheen), black/white accent with colour only
//! for state and app icons, large outer corner radius (26) with
//! small inner corners, orange close control, and a floating
//! dynamic dock bar at the bottom. Design tokens borrowed with
//! attribution in NOTICE.md; rendering code is ParsaOS's own.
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

use alloc::string::ToString;
use core::sync::atomic::AtomicBool;
use alloc::vec::Vec;

const TOPBAR_H: i32 = 54;
const TITLE_H: i32 = 48;
const WIN_RAD: i32 = 26;
const DOCK_H: i32 = 72;
const DOCK_Y: i32 = FB_HEIGHT as i32 - 24 - DOCK_H;
const DOCK_W: i32 = 452;
const DOCK_X: i32 = (FB_WIDTH as i32 - DOCK_W) / 2;
// justOS design tokens (docs/design.md, dark glass).
const GLASS: u32 = 0x10121A;
const TEXT: u32 = 0xFFFFFF;
const MUTED: u32 = 0xB4B4BC;
const FAINT: u32 = 0xA6A6AE;
const DIM: u32 = 0xCCCCCC;
const SUCCESS: u32 = 0x4ADE80;
const CLOSE_ORANGE: u32 = 0xFF5A1F;
const LINE_H: i32 = 28;
const FONT_BASELINE: i32 = 20;

static BACK_ADDR: AtomicU64 = AtomicU64::new(0);
static WALL_ADDR: AtomicU64 = AtomicU64::new(0);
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


/// Alpha-blend with 0..=255 alpha (glass surfaces over wallpaper).
#[inline]
fn scr_blend255(x: i32, y: i32, rgb: u32, alpha: u32) {
    if !clip_contains(x, y) || alpha == 0 {
        return;
    }
    let base = BACK_ADDR.load(Ordering::Relaxed) as usize;
    if base == 0 {
        return;
    }
    unsafe {
        let p = (base + (y as usize * FB_WIDTH + x as usize) * 4) as *mut u32;
        if alpha >= 255 {
            *p = rgb & 0x00FF_FFFF;
            return;
        }
        let dst = *p;
        let inv = 255 - alpha;
        let r = (((rgb >> 16) & 0xFF) * alpha + ((dst >> 16) & 0xFF) * inv) / 255;
        let g = (((rgb >> 8) & 0xFF) * alpha + ((dst >> 8) & 0xFF) * inv) / 255;
        let b = ((rgb & 0xFF) * alpha + (dst & 0xFF) * inv) / 255;
        *p = (r << 16) | (g << 8) | b;
    }
}

/// Horizontal inset of a rounded rect at row `y` (corner radius r).
fn corner_inset(y: i32, top: i32, h: i32, r: i32) -> i32 {
    let dy = if y < top + r {
        top + r - 1 - y
    } else if y >= top + h - r {
        y - (top + h - r)
    } else {
        return 0;
    };
    if dy >= r {
        return r;
    }
    // inset = r - sqrt(r^2 - dy^2)
    let mut lo = 0i32;
    let mut hi = r;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if mid * mid + dy * dy < r * r {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    r - lo
}

/// Filled rounded rect, alpha-blended (glass). alpha 255 = solid.
fn scr_rrect(x: i32, y: i32, w: i32, h: i32, r: i32, rgb: u32, alpha: u32) {
    let r = r.min(w / 2).min(h / 2).max(0);
    for yy in y..y + h {
        let inset = corner_inset(yy, y, h, r);
        if alpha >= 255 {
            scr_rect(x + inset, yy, w - 2 * inset, 1, rgb);
        } else {
            for xx in x + inset..x + w - inset {
                scr_blend255(xx, yy, rgb, alpha);
            }
        }
    }
}

/// 1px rounded-rect border, alpha-blended.
fn scr_rframe(x: i32, y: i32, w: i32, h: i32, r: i32, rgb: u32, alpha: u32) {
    let r = r.min(w / 2).min(h / 2).max(0);
    for yy in y..y + h {
        let inset = corner_inset(yy, y, h, r);
        let inset_in = corner_inset(yy, y + 1, h - 2, (r - 1).max(0));
        if yy == y || yy == y + h - 1 {
            for xx in x + inset..x + w - inset {
                scr_blend255(xx, yy, rgb, alpha);
            }
        } else {
            for xx in x + inset..x + 1 + inset_in {
                scr_blend255(xx, yy, rgb, alpha);
            }
            for xx in x + w - 1 - inset_in..x + w - inset {
                scr_blend255(xx, yy, rgb, alpha);
            }
        }
    }
}

fn scr_circle(cx: i32, cy: i32, r: i32, rgb: u32, alpha: u32) {
    for yy in cy - r..=cy + r {
        for xx in cx - r..=cx + r {
            let dx = xx - cx;
            let dy = yy - cy;
            if dx * dx + dy * dy <= r * r {
                scr_blend255(xx, yy, rgb, alpha);
            }
        }
    }
}

/// Thick line (square brush), alpha-blended. For vector icons.
fn scr_line(x0: i32, y0: i32, x1: i32, y1: i32, thick: i32, rgb: u32, alpha: u32) {
    let steps = (x1 - x0).abs().max((y1 - y0).abs()).max(1);
    for i in 0..=steps {
        let x = x0 + (x1 - x0) * i / steps;
        let y = y0 + (y1 - y0) * i / steps;
        for dy in 0..thick {
            for dx in 0..thick {
                scr_blend255(x + dx, y + dy, rgb, alpha);
            }
        }
    }
}

/// Soft drop shadow: stacked translucent rounded rects, offset down.
fn scr_shadow(x: i32, y: i32, w: i32, h: i32, r: i32) {
    for i in (1..=10).rev() {
        scr_rrect(x - i / 2, y + i, w + i, h, r + i / 2, 0x000000, 14);
    }
}

/// Glass surface: translucent dark fill, thin light border, top sheen.
fn scr_glass(x: i32, y: i32, w: i32, h: i32, r: i32, alpha: u32) {
    scr_rrect(x, y, w, h, r, GLASS, alpha);
    // Sheen: white fading down from the top edge (justOS 18% -> 0).
    for i in 0..14 {
        let a = 46u32.saturating_sub(i as u32 * 3);
        if a == 0 {
            break;
        }
        let inset = corner_inset(y + i, y, h, r) + 1;
        for xx in x + inset..x + w - inset {
            scr_blend255(xx, y + i, 0xFFFFFF, a);
        }
    }
    scr_rframe(x, y, w, h, r, 0xFFFFFF, 34);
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
    draw_glyph_s(x, baseline, ch, rgb, 2, 3)
}

/// Glyph at scale num/den of the 36px atlas (2/3 = 24px body,
/// 1/1 = 36px display, 1/2 = 18px caption).
fn draw_glyph_s(x: i32, baseline: i32, ch: char, rgb: u32, num: i32, den: i32) -> i32 {
    let Some(g) = font_fa::glyph(ch) else {
        return 8 * num / den;
    };
    let sc = |v: i32| (v * num).div_euclid(den);
    let gx = x + sc(g.x_off as i32);
    let gy = baseline + sc(g.y_off as i32);
    let dw = sc(g.w as i32).max(0);
    let dh = sc(g.h as i32).max(0);
    for dy in 0..dh {
        let row = (dy * den / num) as usize;
        for dx in 0..dw {
            let col = (dx * den / num) as usize;
            let a = font_fa::alpha(g, col, row);
            if a > 0 {
                scr_blend(gx + dx, gy + dy, rgb, a);
            }
        }
    }
    (glyph_advance(ch) * 3 * num / (2 * den)).max(1)
}

fn text_width_s(text: &str, num: i32, den: i32) -> i32 {
    text_width(text) * 3 * num / (2 * den)
}

/// Shaped text at display/caption scale.
fn scr_text_s(x: i32, baseline: i32, rgb: u32, text: &str, num: i32, den: i32) -> i32 {
    let mut cx = x;
    if rtl::has(text) {
        for seen in rtl::line(text) {
            cx += draw_glyph_s(cx, baseline, seen.ch, rgb, num, den);
        }
    } else {
        for ch in text.chars() {
            if ch >= ' ' {
                cx += draw_glyph_s(cx, baseline, ch, rgb, num, den);
            }
        }
    }
    cx - x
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
    Settings,
    Browser,
    Store,
}

impl WinKind {
    fn name(self) -> &'static str {
        match self {
            WinKind::Terminal => "terminal",
            WinKind::Viewer => "viewer",
            WinKind::Settings => "settings",
            WinKind::Browser => "browser",
            WinKind::Store => "store",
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
    minimized: bool,
}

impl Window {
    fn close_hit(&self, x: i32, y: i32) -> bool {
        x >= self.x + self.w - 34
            && x < self.x + self.w - 4
            && y >= self.y + 2
            && y < self.y + TITLE_H - 2
    }

    fn min_hit(&self, x: i32, y: i32) -> bool {
        x >= self.x + self.w - 68 && x < self.x + self.w - 38
            && y >= self.y + 2 && y < self.y + TITLE_H - 2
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
    /// Wallpaper hue preset (m21 settings): 0 teal/violet,
    /// 1 sunset, 2 forest.
    wall_hue: u32,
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
            wall_hue: 0,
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
        self.windows.iter().rev().find(|w| !w.minimized).map(|w| w.id)
    }

    fn open_settings(&mut self) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.kind == WinKind::Settings) {
            w.minimized = false;
            let id = w.id;
            self.raise(id);
            serial_line("[gui]", "settings raise");
            return;
        }
        let id = self.alloc_id();
        self.windows.push(Window {
            id, kind: WinKind::Settings,
            title: String::from("Settings - تنظیمات"),
            path: String::new(), x: 390, y: 120, w: 500, h: 400, minimized: false,
        });
        serial_line("[gui]", &format!("open settings (id {})", id));
    }

    fn open_store(&mut self) {
        if let Some(w) = self.windows.iter_mut().find(|w| w.kind == WinKind::Store) {
            w.minimized = false;
            let id = w.id;
            self.raise(id);
            serial_line("[gui]", "store raise");
            return;
        }
        let id = self.alloc_id();
        self.windows.push(Window {
            id, kind: WinKind::Store,
            title: String::from("App Store - فروشگاه برنامه"),
            path: String::new(), x: 460, y: 110, w: 700, h: 440, minimized: false,
        });
        serial_line("[gui]", &format!("open store (id {})", id));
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
                w.minimized = false;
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
            minimized: false,
        });
        serial_line("[gui]", &format!("viewer path={} ({} bytes)", full, bytes));
        Some(id)
    }

    fn open_browser(&mut self, url: &str) -> Option<u32> {
        let title = format!("Browser - {}", crate::browser::title());
        if let Some(pos) = self.windows.iter().position(|w| w.kind == WinKind::Browser) {
            let id;
            {
                let w = &mut self.windows[pos];
                w.minimized = false;
                w.path = String::from(url);
                w.title = title;
                id = w.id;
            }
            self.raise(id);
            serial_line("[gui]", &format!("browser url={}", url));
            return Some(id);
        }
        let id = self.alloc_id();
        self.windows.push(Window {
            id,
            kind: WinKind::Browser,
            title,
            path: String::from(url),
            x: 170,
            y: 56,
            w: 940,
            h: 550,
            minimized: false,
        });
        serial_line("[gui]", &format!("open browser (id {})", id));
        Some(id)
    }
}

/// Open (or raise) the App Store window (milestone 30).
pub(crate) fn open_store() -> bool {
    if unsafe { GUI_STATE.is_null() } {
        return false;
    }
    state().open_store();
    mark_dirty();
    true
}

/// Open (or retarget + raise) the browser window for `url`.
/// Called by the shell `browse` command with IRQs masked.
pub(crate) fn open_browser(url: &str) -> bool {
    if unsafe { GUI_STATE.is_null() } {
        return false;
    }
    let ok = state().open_browser(url).is_some();
    if ok {
        mark_dirty();
    }
    ok
}

/// Text width available inside the browser window's content well.
pub(crate) fn browser_text_width() -> i32 {
    892
}

/// Width of `text` at scale `num/den` of the 36px glyph atlas,
/// shaped through the RTL engine — used by the HTML line wrapper.
pub(crate) fn measure_styled(text: &str, num: i32, den: i32) -> i32 {
    let seen = rtl::line(text);
    seen.iter()
        .map(|v| glyph_advance(v.ch) * 3 * num / (2 * den))
        .sum()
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
        if let Some(w) = st
            .windows
            .iter_mut()
            .find(|w| w.kind == WinKind::Terminal)
        {
            w.minimized = false;
            let id = w.id;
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
            minimized: false,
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
        if w.minimized {
            parts.last_mut().unwrap().push_str(" [minimized]");
        }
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


/// Rich mesh wallpaper, computed once into its own buffer and
/// copied each frame: deep navy base, teal glow top-left, violet
/// glow right, indigo/magenta low, hash dither against banding.
fn make_wallpaper(base: usize, hue: u32) {
    fn glow(x: i32, y: i32, cx: i32, cy: i32, rad: i32) -> u32 {
        let dx = x - cx;
        let dy = y - cy;
        let d2 = (dx * dx + dy * dy) as u32;
        let r2 = (rad * rad) as u32;
        if d2 >= r2 {
            0
        } else {
            let t = 255 - d2 * 255 / r2;
            t * t / 255
        }
    }
    for y in 0..FB_HEIGHT as i32 {
        for x in 0..FB_WIDTH as i32 {
            // Vertical base: #05070F -> #0B1030 -> #140B2E.
            let t = y as u32 * 255 / FB_HEIGHT as u32;
            let mut r = 5 + t * 15 / 255;
            let mut g = 7 + t * 6 / 255;
            let mut b = 15 + t * 33 / 255;
            let add = |r: &mut u32, g: &mut u32, b: &mut u32, cr: u32, cg: u32, cb: u32, a: u32| {
                *r += cr * a / 255;
                *g += cg * a / 255;
                *b += cb * a / 255;
            };
            // Hue presets (m21 settings swatches).
            let [c1, c2, c3, c4, c5]: [(u32,u32,u32); 5] = match hue {
                1 => [(92,38,4),(120,20,40),(80,30,10),(90,50,0),(60,16,60)],   // sunset
                2 => [(4,66,30),(10,80,60),(6,50,20),(0,60,66),(30,70,10)],     // forest
                _ => [(0,52,66),(42,18,92),(12,24,78),(52,6,42),(0,36,30)],     // teal/violet
            };
            add(&mut r, &mut g, &mut b, c1.0, c1.1, c1.2, glow(x, y, 180, 60, 760));
            add(&mut r, &mut g, &mut b, c2.0, c2.1, c2.2, glow(x, y, 1180, 140, 820));
            add(&mut r, &mut g, &mut b, c3.0, c3.1, c3.2, glow(x, y, 640, 780, 900));
            add(&mut r, &mut g, &mut b, c4.0, c4.1, c4.2, glow(x, y, 1120, 700, 620));
            add(&mut r, &mut g, &mut b, c5.0, c5.1, c5.2, glow(x, y, 60, 680, 560));
            // Dither.
            let h = ((x as u32).wrapping_mul(2654435761) ^ (y as u32).wrapping_mul(40503)) >> 28;
            let d = h % 3;
            r = (r + d).min(255);
            g = (g + d).min(255);
            b = (b + d).min(255);
            unsafe {
                let px = (base + (y as usize * FB_WIDTH + x as usize) * 4) as *mut u32;
                *px = (r << 16) | (g << 8) | b;
            }
        }
    }
}

fn alloc_fb_buffer(uart: &mut Uart, what: &str) -> Option<usize> {
    let frames_needed = (FB_WIDTH * FB_HEIGHT * 4 + PAGE_SIZE - 1) / PAGE_SIZE;
    let mut base = 0usize;
    for i in 0..frames_needed {
        match frame_alloc() {
            Some(pa) => {
                if i == 0 {
                    base = pa;
                } else if pa != base + i * PAGE_SIZE {
                    let _ = writeln!(uart, "  gui: {} frames not contiguous", what);
                    return None;
                }
            }
            None => {
                let _ = writeln!(uart, "  gui: out of frames for {}", what);
                return None;
            }
        }
    }
    Some(base)
}

/// Allocate the backbuffer and create the initial desktop windows.
pub(crate) fn init(uart: &mut Uart) -> bool {
    let Some(base) = alloc_fb_buffer(uart, "backbuffer") else {
        return false;
    };
    BACK_ADDR.store(base as u64, Ordering::Relaxed);
    let frames_needed = (FB_WIDTH * FB_HEIGHT * 4 + PAGE_SIZE - 1) / PAGE_SIZE;
    let _ = writeln!(
        uart,
        "  gui: backbuffer {}x{} at {:#x} ({} frames)",
        FB_WIDTH, FB_HEIGHT, base, frames_needed
    );
    if let Some(wall) = alloc_fb_buffer(uart, "wallpaper") {
        make_wallpaper(wall, 0);
        WALL_ADDR.store(wall as u64, Ordering::Relaxed);
        let _ = writeln!(uart, "  gui: mesh wallpaper ready");
    }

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
        minimized: false,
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
        minimized: false,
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
    // Wallpaper (precomputed mesh) or flat fallback.
    let wall = WALL_ADDR.load(Ordering::Relaxed) as usize;
    let back = BACK_ADDR.load(Ordering::Relaxed) as usize;
    if wall != 0 && back != 0 {
        unsafe {
            core::ptr::copy_nonoverlapping(wall as *const u32, back as *mut u32, FB_PIXELS);
        }
    } else {
        scr_rect(0, 0, FB_WIDTH as i32, FB_HEIGHT as i32, 0x0B1030);
    }
    // Big quiet wordmark low-left, above the dock.
    let wm_w = text_width_s("پارسا", 1, 1);
    scr_text_s(FB_WIDTH as i32 - 40 - wm_w, DOCK_Y - 30, 0x4A3D7A, "پارسا", 1, 1);
    let wm2 = text_width("ParsaOS");
    scr_text(FB_WIDTH as i32 - 40 - wm2, DOCK_Y - 8, 0x5A4E8F, "ParsaOS");

    // Top-left glass pill: brand.
    scr_shadow(16, 12, 252, 38, 19);
    scr_glass(16, 12, 252, 38, 19, 200);
    scr_circle(38, 31, 9, 0xFFFFFF, 255);
    let pw2 = text_width("P");
    scr_text(38 - pw2 / 2, 39, 0x10121A, "P");
    scr_text(56, 39, TEXT, "ParsaOS");
    let fa_w = text_width("پارسا");
    scr_text(252 - fa_w, 39, MUTED, "پارسا");

    // Top-right glass pill: layout + uptime clock.
    let layout = if unsafe { SHELL_FA } { "FA" } else { "EN" };
    let tick = TICK_COUNT.load(Ordering::Relaxed);
    let clock = format!("{:02}:{:02}", tick / 60, tick % 60);
    let pw = 176;
    let px = FB_WIDTH as i32 - 16 - pw;
    scr_shadow(px, 12, pw, 38, 19);
    scr_glass(px, 12, pw, 38, 19, 200);
    scr_circle(px + 24, 31, 5, SUCCESS, 255);
    scr_text(px + 40, 39, TEXT, layout);
    let cw = text_width(&clock);
    scr_text(px + pw - 16 - cw, 39, MUTED, &clock);
    let _ = st;
}

/// Dock app slots: (kind index) 0 terminal, 1 files, 2 ParsaLang, 3 settings.
fn dock_icon_rect(i: i32) -> (i32, i32, i32, i32) {
    let icon = 48;
    let gap = 16;
    let x = DOCK_X + 20 + i * (icon + gap);
    (x, DOCK_Y + 8, icon, icon)
}

fn draw_dock_icon(i: i32, x: i32, y: i32, hover: bool, pressed: bool) {
    // Icon tile: coloured rounded square (colour lives in app icons).
    let (tile, alpha) = match i {
        0 => (0x1C1C22, 255),
        1 => (0x0A84FF, 255),
        2 => (0x8652FF, 255),
        _ => (0x3A3A42, 255),
    };
    if hover {
        scr_rrect(x - 4, y - 6, 56, 56, 16, 0xFFFFFF, if pressed { 28 } else { 18 });
    }
    scr_rrect(x, y, 48, 48, 13, tile, alpha);
    scr_rframe(x, y, 48, 48, 13, 0xFFFFFF, 40);
    for k in 0..8 {
        let inset = corner_inset(y + k, y, 48, 13) + 1;
        for xx in x + inset..x + 48 - inset {
            scr_blend255(xx, y + k, 0xFFFFFF, 30u32.saturating_sub(k as u32 * 4));
        }
    }
    match i {
        0 => {
            // Terminal: >_ prompt.
            scr_line(x + 12, y + 15, x + 22, y + 24, 3, SUCCESS, 255);
            scr_line(x + 22, y + 24, x + 12, y + 33, 3, SUCCESS, 255);
            scr_rect(x + 26, y + 32, 12, 3, TEXT);
        }
        1 => {
            // Files: folder.
            scr_rrect(x + 9, y + 13, 18, 8, 3, 0xFFD60A, 255);
            scr_rrect(x + 9, y + 18, 30, 19, 4, 0xFFCC02, 255);
            scr_rrect(x + 9, y + 18, 30, 6, 3, 0xFFE680, 255);
        }
        2 => {
            // ParsaLang: white پ on violet.
            let w = text_width("پ");
            scr_text(x + (48 - w) / 2, y + 36, TEXT, "پ");
        }
        _ => {
            // Settings: gear (ring + spokes + hub).
            for a in 0..8 {
                let (dx, dy) = [(0,-15),(11,-11),(15,0),(11,11),(0,15),(-11,11),(-15,0),(-11,-11)][a];
                scr_circle(x + 24 + dx, y + 24 + dy, 4, DIM, 255);
            }
            scr_circle(x + 24, y + 24, 12, DIM, 255);
            scr_circle(x + 24, y + 24, 5, 0x3A3A42, 255);
        }
    }
}

fn draw_dock(st: &GuiState) {
    reset_clip();
    scr_shadow(DOCK_X, DOCK_Y, DOCK_W, DOCK_H, 24);
    scr_glass(DOCK_X, DOCK_Y, DOCK_W, DOCK_H, 24, 209);
    let labels = ["Terminal", "Files", "ParsaLang", "Settings"];
    for i in 0..4 {
        let (x, y, w, _h) = dock_icon_rect(i);
        let hover = st.cursor_x >= x - 4 && st.cursor_x < x + w + 4
            && st.cursor_y >= DOCK_Y && st.cursor_y < DOCK_Y + DOCK_H;
        draw_dock_icon(i, x, y, hover, hover && st.mouse_down);
        // Running indicator dot.
        let running = match i {
            0 | 2 => st.terminal_open(),
            1 => st.windows.iter().any(|win| win.kind == WinKind::Viewer),
            _ => st.windows.iter().any(|win| win.kind == WinKind::Settings),
        };
        if running {
            scr_circle(x + 24, DOCK_Y + DOCK_H - 7, 3, TEXT, 255);
        }
        if hover {
            // Tooltip pill above the dock.
            let label = labels[i as usize];
            let tw = text_width_s(label, 1, 2);
            let tx = (x + 24 - tw / 2 - 12).clamp(8, FB_WIDTH as i32 - tw - 32);
            scr_glass(tx, DOCK_Y - 40, tw + 24, 30, 15, 220);
            scr_text_s(tx + 12, DOCK_Y - 18, TEXT, label, 1, 2);
        }
    }
    // Divider + clock/layout block on the right of the dock.
    let dx = DOCK_X + 20 + 4 * 64 + 4;
    scr_rect(dx, DOCK_Y + 14, 1, DOCK_H - 28, 0x3A3F52);
    let tick = TICK_COUNT.load(Ordering::Relaxed);
    let clock = format!("{:02}:{:02}", tick / 60, tick % 60);
    scr_text_s(dx + 24, DOCK_Y + 40, TEXT, &clock, 1, 1);
    let layout = if unsafe { SHELL_FA } { "فارسی · FA" } else { "English · EN" };
    scr_text_s(dx + 24, DOCK_Y + 62, MUTED, layout, 1, 2);
}

/// Dock click: returns true if the click landed on the dock.
fn dock_click(st: &mut GuiState, x: i32, y: i32) -> bool {
    if x < DOCK_X || x >= DOCK_X + DOCK_W || y < DOCK_Y || y >= DOCK_Y + DOCK_H {
        return false;
    }
    for i in 0..4 {
        let (ix, iy, iw, ih) = dock_icon_rect(i);
        if x >= ix - 4 && x < ix + iw + 4 && y >= iy - 6 && y < iy + ih + 8 {
            match i {
                0 | 2 => {
                    serial_line("[gui]", "dock terminal");
                    // open_terminal needs &mut state; inline its logic.
                    if st.terminal_open() {
                        if let Some(w) = st.windows.iter_mut()
                            .find(|w| w.kind == WinKind::Terminal)
                        {
                            w.minimized = false;
                            let id = w.id;
                            st.raise(id);
                        }
                    } else {
                        let id = st.alloc_id();
                        st.windows.push(Window {
                            id, kind: WinKind::Terminal,
                            title: String::from("Terminal - ParsaOS shell"),
                            path: String::new(), x: 36, y: 58, w: 620, h: 470, minimized: false,
                        });
                        serial_line("[gui]", &format!("open terminal (id {})", id));
                    }
                }
                1 => {
                    serial_line("[gui]", "dock files");
                    st.open_viewer("/notes/fa.txt");
                }
                _ => {
                    serial_line("[gui]", "dock settings");
                    st.open_settings();
                }
            }
            mark_dirty();
            return true;
        }
    }
    serial_line("[gui]", "dock click");
    mark_dirty();
    true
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
    scr_rrect(cx0, cy0, cx1 - cx0, cy1 - cy0, 14, 0x000000, 96);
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
            SUCCESS
        } else {
            DIM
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
        TEXT,
        &prompt,
        fa,
        true,
    );
    if st.focused_id() == Some(win.id) {
        scr_rect(cursor_x, top + 4, 2, 20, SUCCESS);
    }
}

fn draw_viewer(_st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    // Dark well inside the glass (justOS well: black 35%).
    scr_rrect(cx0, cy0, cx1 - cx0, cy1 - cy0, 14, 0x000000, 96);
    let content = crate::ramfs::ramfs().read_string(&win.path);
    match content {
        None => {
            draw_window_text_line("file not found", cx0 + 10, cx1 - 10, cy0 + 8, 0xF87171);
        }
        Some(text) => {
            let mut y = cy0 + 8;
            let mut shown = 0usize;
            for line in text.lines() {
                if y + LINE_H > cy1 {
                    break;
                }
                draw_window_text_line(line, cx0 + 10, cx1 - 10, y, 0xEDEDF2);
                y += LINE_H;
                shown += 1;
            }
            if shown == 0 {
                draw_window_text_line("(empty)", cx0 + 10, cx1 - 10, cy0 + 8, FAINT);
            }
        }
    }
}

/// Browser window (m28): renders the loaded HTML page's wrapped
/// lines from the scroll offset, with a URL/position status bar and
/// a scrollbar thumb on the right edge.
fn draw_browser(_st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    scr_rrect(cx0, cy0, cx1 - cx0, cy1 - cy0, 14, 0x000000, 96);
    if !crate::browser::has_page() {
        draw_window_text_line(
            "No page loaded. Try: browse http://10.0.2.2:8000/",
            cx0 + 12,
            cx1 - 12,
            cy0 + 10,
            MUTED,
        );
        return;
    }
    let total = crate::browser::line_count();
    let scroll = crate::browser::scroll_pos();
    let left = cx0 + 12;
    let right = cx1 - 12;
    let bottom = cy1 - 34;
    let mut y = cy0 + 8;
    let mut i = scroll;
    let mut visible = 0usize;
    while i < total {
        let Some(line) = crate::browser::line_at(i) else {
            break;
        };
        let (num, den, line_h, color, base_off) = match line.style {
            crate::browser::Style::H1 => (1, 1, 46, 0xFFFFFF, 34),
            crate::browser::Style::H2 => (5, 6, 40, 0xFFFFFF, 28),
            crate::browser::Style::H3 => (2, 3, 32, 0xC7D2FE, 22),
            crate::browser::Style::Body => (2, 3, 28, 0xEDEDF2, 20),
            crate::browser::Style::ListItem => (2, 3, 28, 0xEDEDF2, 20),
            crate::browser::Style::Link => (2, 3, 28, 0x7AB8FF, 20),
            crate::browser::Style::Muted => (2, 3, 28, 0xA6A6AE, 20),
            crate::browser::Style::Code => (1, 2, 24, 0xA7F3D0, 17),
            crate::browser::Style::Rule => (2, 3, 16, 0x3A3F52, 0),
        };
        if y + line_h > bottom {
            break;
        }
        if line.style == crate::browser::Style::Rule {
            scr_rect(left, y + 8, right - left, 2, 0x3A3F52);
        } else if !line.text.is_empty() {
            draw_styled_line(
                left + line.indent,
                right,
                y + base_off,
                color,
                &line.text,
                num,
                den,
            );
        }
        y += line_h;
        i += 1;
        visible += 1;
    }
    // Status bar: URL and position/total lines.
    scr_rect(cx0 + 12, bottom + 4, cx1 - cx0 - 24, 1, 0x2A2F42);
    let url = crate::browser::url();
    let pos = format!(
        "{}  [{} / {}]",
        url,
        (scroll + 1).min(total.max(1)),
        total
    );
    draw_window_text_line(&pos, cx0 + 14, cx1 - 14, bottom + 10, MUTED);
    // Scrollbar track + thumb on the right edge.
    let track_x = cx1 - 8;
    let track_y = cy0 + 8;
    let track_h = (bottom - track_y).max(1);
    scr_rrect(track_x, track_y, 4, track_h, 2, 0xFFFFFF, 18);
    if total > 0 {
        let thumb_h = ((track_h as usize * visible.max(1)) / total).clamp(24, track_h as usize) as i32;
        let denom = total.saturating_sub(visible.max(1)).max(1) as i32;
        let thumb_y = track_y + ((track_h - thumb_h) * scroll as i32 / denom).clamp(0, track_h - thumb_h);
        scr_rrect(track_x, thumb_y, 4, thumb_h, 2, 0xFFFFFF, 150);
    }
    let _ = win;
}


// ---------------------------------------------------------------------
// Milestone 30: App Store window (catalog cards + install/remove
// buttons). Geometry helpers are shared by draw_store and store_click.

const STORE_ROW_H: i32 = 72;
const STORE_HEADER_H: i32 = 64;
const STORE_BTN_W: i32 = 112;
const STORE_BTN_H: i32 = 34;
const STORE_COLORS: [u32; 4] = [0x0A84FF, 0x5856D6, 0x30D158, 0xFF9F0A];

fn store_row_y(win: &Window, idx: usize) -> i32 {
    win.y + TITLE_H + 4 + STORE_HEADER_H + idx as i32 * STORE_ROW_H
}

fn store_btn_rect(win: &Window, idx: usize) -> (i32, i32, i32, i32) {
    let x = win.x + win.w - 12 - 12 - STORE_BTN_W;
    let y = store_row_y(win, idx) + (STORE_ROW_H - 12 - STORE_BTN_H) / 2;
    (x, y, STORE_BTN_W, STORE_BTN_H)
}

fn draw_store(_st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    scr_rrect(cx0, cy0, cx1 - cx0, cy1 - cy0, 14, 0x000000, 96);
    let entries = crate::store::catalog();
    let mut installed_count = 0usize;
    for e in &entries {
        if crate::shell::store_is_installed(&e.name) {
            installed_count += 1;
        }
    }
    scr_text(win.x + 26, cy0 + 32, TEXT, "ParsaOS App Store");
    let sub = format!(
        "{} apps - {} installed - files under /apps/<name>/",
        entries.len(),
        installed_count
    );
    scr_text_s(win.x + 26, cy0 + 54, MUTED, &sub, 1, 2);
    let row_x = win.x + 16;
    let row_w = win.w - 32;
    for (i, e) in entries.iter().enumerate() {
        let y = store_row_y(win, i);
        let h = STORE_ROW_H - 12;
        let installed = crate::shell::store_is_installed(&e.name);
        scr_rrect(row_x, y, row_w, h, 12, 0xFFFFFF, 12);
        let tile = STORE_COLORS[i % STORE_COLORS.len()];
        scr_rrect(row_x + 10, y + 10, 40, 40, 10, tile, 255);
        let letter = e.name.chars().next().unwrap_or('?').to_ascii_uppercase().to_string();
        let lw = text_width(&letter);
        scr_text(row_x + 10 + (40 - lw) / 2, y + 36, TEXT, &letter);
        scr_text(row_x + 64, y + 26, TEXT, &e.title);
        let state = if installed { "installed" } else { "available" };
        let info = format!("{} {} - {} - {}", e.name, e.version, e.category, state);
        scr_text_s(row_x + 64, y + 46, MUTED, &info, 1, 2);
        let (bx, by, bw, bh) = store_btn_rect(win, i);
        let fill = if installed { 0x3A3A42 } else { 0x1E7A46 };
        scr_rrect(bx, by, bw, bh, 10, fill, 255);
        scr_rframe(bx, by, bw, bh, 10, 0xFFFFFF, 40);
        let label = if installed { "Remove" } else { "Install" };
        let tw = text_width_s(label, 1, 2);
        scr_text_s(bx + (bw - tw) / 2, by + bh / 2 + 5, TEXT, label, 1, 2);
    }
    let hint = "Click Install / Remove to change the app set";
    scr_text_s(win.x + 26, cy1 - 8, FAINT, hint, 1, 2);
}

/// Store window button clicks: toggle install/remove for the row.
fn store_click(st: &mut GuiState, win_id: u32, x: i32, y: i32) -> bool {
    let Some(win) = st.find(win_id) else { return false };
    if win.kind != WinKind::Store {
        return false;
    }
    let entries = crate::store::catalog();
    for (i, e) in entries.iter().enumerate() {
        let (bx, by, bw, bh) = store_btn_rect(win, i);
        if x >= bx && x < bx + bw && y >= by && y < by + bh {
            match crate::shell::store_toggle(&e.name) {
                Ok(msg) => serial_line("[store]", msg.strip_prefix("[store] ").unwrap_or(&msg)),
                Err(err) => serial_line("[store]", &format!("failed: {}", err)),
            }
            mark_dirty();
            return true;
        }
    }
    false
}

/// Draw a shaped, bidi-ordered line at scale `num/den` of the 36px
/// atlas; RTL lines align to `right`, LTR to `left`.
fn draw_styled_line(
    left: i32,
    right: i32,
    baseline: i32,
    rgb: u32,
    text: &str,
    num: i32,
    den: i32,
) {
    let seen = rtl::line(text);
    let width: i32 = seen
        .iter()
        .map(|v| glyph_advance(v.ch) * 3 * num / (2 * den))
        .sum();
    let start = if rtl::starts_rtl(text) {
        (right - width).max(left)
    } else {
        left
    };
    let mut pen = start;
    let mut prev: Option<(i32, i32)> = None;
    for v in &seen {
        if rtl::mark(v.ch) {
            if let Some((prev_pen, prev_adv)) = prev {
                let gw = font_fa::glyph(v.ch).map_or(0, |g| g.w as i32 * num / den);
                draw_glyph_s(prev_pen + (prev_adv - gw) / 2, baseline, v.ch, rgb, num, den);
            }
            continue;
        }
        let adv = draw_glyph_s(pen, baseline, v.ch, rgb, num, den);
        prev = Some((pen, adv));
        pen += adv;
    }
}

/// Settings window (m21): wallpaper hue swatches, keyboard layout
/// toggle, about. Click regions mirror settings_click().
fn draw_settings(st: &GuiState, win: &Window, cx0: i32, cy0: i32, cx1: i32, cy1: i32) {
    scr_rrect(cx0, cy0, cx1 - cx0, cy1 - cy0, 14, 0x000000, 96);
    let x = win.x + 40;
    scr_text(x, cy0 + 36, TEXT, "Wallpaper - پس‌زمینه");
    let swatches = [(0x0E5A6E, "Teal"), (0xB3541E, "Sunset"), (0x1E7A46, "Forest")];
    for (i, (col, label)) in swatches.iter().enumerate() {
        let sx = x + i as i32 * 110;
        let sy = cy0 + 52;
        scr_rrect(sx, sy, 88, 52, 12, *col, 255);
        if st.wall_hue == i as u32 {
            scr_rframe(sx - 3, sy - 3, 94, 58, 14, 0xFFFFFF, 220);
        }
        scr_text_s(sx + 8, sy + 76, MUTED, label, 1, 2);
    }
    let ly = cy0 + 150;
    scr_text(x, ly, TEXT, "Keyboard layout - چیدمان صفحه‌کلید");
    let fa = unsafe { SHELL_FA };
    scr_rrect(x, ly + 14, 240, 46, 14, 0x2A2E3E, 255);
    scr_rframe(x, ly + 14, 240, 46, 14, 0xFFFFFF, 60);
    scr_text(x + 20, ly + 46, TEXT, if fa { "فارسی · FA" } else { "English · EN" });
    scr_text_s(x + 260, ly + 44, MUTED, "click to toggle / Alt+Shift", 1, 2);
    let ay = ly + 104;
    scr_text(x, ay, TEXT, "About - درباره");
    scr_text_s(x, ay + 30, MUTED, "ParsaOS - multi-arch OS, Persian-first, GPL-3.0", 1, 2);
    scr_text_s(x, ay + 54, MUTED, "ARM64 + x86_64 - ParsaLang - compat profiles", 1, 2);
}

/// Settings content click (m21). Returns true if handled.
fn settings_click(st: &mut GuiState, win_id: u32, x: i32, y: i32) -> bool {
    let Some(win) = st.find(win_id) else { return false };
    if win.kind != WinKind::Settings {
        return false;
    }
    let (wx, wy) = (win.x, win.y);
    let cy0 = wy + TITLE_H + 4;
    // Wallpaper swatches.
    for i in 0..3i32 {
        let sx = wx + 40 + i * 110;
        let sy = cy0 + 52;
        if x >= sx && x < sx + 88 && y >= sy && y < sy + 52 {
            st.wall_hue = i as u32;
            let wall = WALL_ADDR.load(Ordering::Relaxed) as usize;
            if wall != 0 {
                make_wallpaper(wall, st.wall_hue);
            }
            serial_line("[gui]", &format!("settings wallpaper hue {}", i));
            mark_dirty();
            return true;
        }
    }
    // Layout toggle button.
    let ly = cy0 + 150;
    if x >= wx + 40 && x < wx + 280 && y >= ly + 14 && y < ly + 60 {
        unsafe {
            SHELL_FA = !SHELL_FA;
            serial_line("[gui]", if SHELL_FA { "settings layout FA" } else { "settings layout EN" });
        }
        mark_dirty();
        return true;
    }
    false
}

fn draw_window(st: &GuiState, win: &Window, focused: bool) {
    reset_clip();
    scr_shadow(win.x, win.y, win.w, win.h, WIN_RAD);
    // Glass body; unfocused windows sit a little more transparent.
    scr_glass(win.x, win.y, win.w, win.h, WIN_RAD, if focused { 218 } else { 196 });
    if focused {
        scr_rframe(win.x, win.y, win.w, win.h, WIN_RAD, 0xFFFFFF, 56);
    }
    // Titlebar: app icon chip + title left, orange close right.
    let (chip, glyph) = match win.kind {
        WinKind::Terminal => (0x1C1C22, ">"),
        WinKind::Viewer => (0x0A84FF, "F"),
        WinKind::Settings => (0x3A3A42, "S"),
        WinKind::Browser => (0x5856D6, "B"),
        WinKind::Store => (0x30D158, "A"),
    };
    scr_rrect(win.x + 16, win.y + 10, 28, 28, 8, chip, 255);
    scr_rframe(win.x + 16, win.y + 10, 28, 28, 8, 0xFFFFFF, 40);
    let gw = text_width(glyph);
    scr_text(win.x + 16 + (28 - gw) / 2, win.y + 32,
             if win.kind == WinKind::Terminal { SUCCESS } else { TEXT }, glyph);
    scr_text(win.x + 56, win.y + 32, if focused { TEXT } else { MUTED }, &win.title);
    // Close: orange circle with x (justOS CTL_CLOSE), hit area unchanged.
    let ccx = win.x + win.w - 24;
    let ccy = win.y + TITLE_H / 2;
    let hover = (st.cursor_x - ccx).abs() <= 14 && (st.cursor_y - ccy).abs() <= 14;
    scr_circle(ccx, ccy, if hover { 13 } else { 12 }, CLOSE_ORANGE, 255);
    scr_line(ccx - 4, ccy - 4, ccx + 3, ccy + 3, 2, TEXT, 255);
    scr_line(ccx + 3, ccy - 4, ccx - 4, ccy + 3, 2, TEXT, 255);
    // Minimize: yellow circle left of close (m21); dock restores.
    let mcx = ccx - 34;
    let mhover = (st.cursor_x - mcx).abs() <= 14 && (st.cursor_y - ccy).abs() <= 14;
    scr_circle(mcx, ccy, if mhover { 13 } else { 12 }, 0xFFD60A, 255);
    scr_line(mcx - 4, ccy, mcx + 3, ccy, 2, 0x10121A, 255);
    // Title separator.
    for xx in win.x + 16..win.x + win.w - 16 {
        scr_blend255(xx, win.y + TITLE_H - 1, 0xFFFFFF, 22);
    }
    // Content well, inset on the 8px grid (small inner corners).
    let cx0 = win.x + 12;
    let cy0 = win.y + TITLE_H + 4;
    let cx1 = win.x + win.w - 12;
    let cy1 = win.y + win.h - 12;
    set_clip(cx0, cy0, cx1, cy1);
    match win.kind {
        WinKind::Terminal => draw_terminal(st, win, cx0, cy0, cx1, cy1),
        WinKind::Viewer => draw_viewer(st, win, cx0, cy0, cx1, cy1),
        WinKind::Settings => draw_settings(st, win, cx0, cy0, cx1, cy1),
        WinKind::Browser => draw_browser(st, win, cx0, cy0, cx1, cy1),
        WinKind::Store => draw_store(st, win, cx0, cy0, cx1, cy1),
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
    let fill = if st.mouse_down { 0xB4B4BC } else { 0xFFFFFF };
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
        if !win.minimized {
            draw_window(st, win, focused == Some(win.id));
        }
    }
    draw_dock(st);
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
            let max_y = DOCK_Y - 8 - win.h;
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
    if dock_click(st, x, y) {
        return;
    }
    // Hit-test topmost first.
    let hit = st
        .windows
        .iter()
        .rev()
        .find(|w| !w.minimized && w.contains(x, y))
        .map(|w| w.id);
    let Some(id) = hit else {
        serial_line("[gui]", &format!("click desktop at ({}, {})", x, y));
        mark_dirty();
        return;
    };
    let (name, close, titlebar, off_x, off_y, min) = {
        let w = st.find(id).unwrap();
        (
            w.kind.name(),
            w.close_hit(x, y),
            w.titlebar(x, y),
            x - w.x,
            y - w.y,
            w.min_hit(x, y),
        )
    };
    if min {
        if let Some(w) = st.find_mut(id) {
            w.minimized = true;
        }
        st.drag = None;
        serial_line("[gui]", &format!("minimize {} (id {})", name, id));
        mark_dirty();
        return;
    }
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
    if settings_click(st, id, x, y) {
        return;
    }
    if store_click(st, id, x, y) {
        return;
    }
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
            8 => {
                // REL_WHEEL: scroll the browser page under the cursor.
                if value != 0 {
                    if let Some((pos, total)) = crate::browser::scroll_by(-(value as i32) * 3) {
                        serial_line("[browser]", &format!("wheel scroll {}/{}", pos, total));
                        mark_dirty();
                    }
                }
            }
            _ => {}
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
