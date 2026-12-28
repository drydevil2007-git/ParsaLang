//! ParsaOS kernel module: shell (split from main.rs; no behavior change).

use crate::*;

// ---------------------------------------------------------------------
// Ramfs + shell — milestone 11.
//
// Ramfs: a heap BTreeMap from absolute path to file contents
// (String). Directories are implicit in paths and limited to one
// level (/notes/fa.txt is the deepest shape): no directory entries
// are stored, `ls` derives them from key prefixes. Files vanish on
// reboot — there is no storage driver yet. The API below
// (ramfs_read/write/list) is what the shell uses; a future VFS can
// sit in front of the same calls. Only the shell task touches the
// map after boot, so it needs no lock (single core; the heap lock
// still protects the allocations inside it).
//
// Shell: a kernel task (spawned by sched_init) consuming the key
// ring. It owns the edit line, the scrollback history (capped at
// 200 lines; the terminal shows the last 10 rows, i.e. scrolling,
// not clear-on-full) and all terminal drawing. Every history line
// is mirrored to serial as "[shell] ..." so QEMU logs carry the
// same evidence as the screenshot. Commands: help, echo, ls, cat,
// write, touch, uname, uptime/tick, clear. Persian works end to
// end: ISIRI 9147 input (Alt+Shift), shaped RTL output via
// fb_text_shaped (pure-Persian lines right-align, mixed lines keep
// one baseline). Known limit: the shell shares the round-robin
// with busy tasks A/B/C + idle, so a key can wait up to ~4 quanta
// (~400 ms) to appear; the ring makes sure none are lost.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub(crate) static mut RAMFS: Option<BTreeMap<String, String>> = None;

pub(crate) fn ramfs() -> &'static mut BTreeMap<String, String> {
    unsafe {
        let slot = &mut *(&raw mut RAMFS);
        slot.get_or_insert_with(BTreeMap::new)
    }
}

/// Seed the filesystem. Called from kernel_main after heap init.
pub(crate) fn ramfs_init(uart: &mut Uart) {
    let fs = ramfs();
    fs.insert(
        "/welcome.txt".to_string(),
        "Welcome to ParsaOS!\nسلام، به پارسا خوش آمدید\nType 'help' to see shell commands.\n"
            .to_string(),
    );
    fs.insert(
        "/readme".to_string(),
        "ParsaOS ramfs: files live in heap memory only, gone on reboot.\nTry: ls, cat /welcome.txt, write /notes/hello.txt hi\n"
            .to_string(),
    );
    fs.insert(
        "/notes/fa.txt".to_string(),
        "یادداشت: فارسی در پارسا درجه‌یک است\n".to_string(),
    );
    fs.insert(
        "/notes/todo.txt".to_string(),
        "todo: GUI windows, storage driver, x86_64 port\n".to_string(),
    );
    let _ = writeln!(
        uart,
        "  ramfs: {} files seeded (/welcome.txt /readme /notes/fa.txt /notes/todo.txt)",
        fs.len()
    );
}

/// Normalise a user path: leading '/' added if missing, trailing
/// '/' stripped (except root). No '.'/'..' resolution (flat shell).
pub(crate) fn ramfs_normalize(path: &str) -> String {
    let mut p = String::new();
    if !path.starts_with('/') {
        p.push('/');
    }
    p.push_str(path);
    while p.len() > 1 && p.ends_with('/') {
        p.pop();
    }
    p
}

/// Validate a path for creation: /name or /dir/name, name chars
/// [A-Za-z0-9._-]. Returns Err(reason) for anything deeper/odd.
pub(crate) fn ramfs_validate(path: &str) -> Result<String, &'static str> {
    let p = ramfs_normalize(path);
    let parts: Vec<&str> = p[1..].split('/').collect();
    if parts.len() > 2 || parts.iter().any(|c| c.is_empty()) {
        return Err("path must be /name or /dir/name");
    }
    if !parts
        .iter()
        .all(|c| c.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')))
    {
        return Err("names use letters, digits, '.', '_', '-'");
    }
    Ok(p)
}

pub(crate) fn ramfs_read(path: &str) -> Option<String> {
    ramfs().get(&ramfs_normalize(path)).cloned()
}

/// Create/overwrite a file; returns byte count written.
pub(crate) fn ramfs_write(path: &str, content: &str) -> Result<usize, &'static str> {
    let p = ramfs_validate(path)?;
    let n = content.len();
    ramfs().insert(p, content.to_string());
    Ok(n)
}

/// List one directory ("/" or "/notes"): file basenames plus
/// "dir/" entries derived from deeper keys, sorted, de-duplicated.
/// None if the directory has no files under it (and is not root).
pub(crate) fn ramfs_list(dir: &str) -> Option<Vec<String>> {
    let dir = ramfs_normalize(dir);
    let prefix = if dir == "/" {
        "/".to_string()
    } else {
        format!("{}/", dir)
    };
    let mut out: Vec<String> = Vec::new();
    for key in ramfs().keys() {
        let Some(rest) = key.strip_prefix(prefix.as_str()) else {
            continue;
        };
        let entry = match rest.split_once('/') {
            Some((d, _)) => format!("{}/", d),
            None => rest.to_string(),
        };
        if !out.contains(&entry) {
            out.push(entry);
        }
    }
    if out.is_empty() && dir != "/" {
        None
    } else {
        Some(out)
    }
}

// --- Shell state + terminal rendering -------------------------------

pub(crate) const TERM_X: usize = 60;
pub(crate) const TERM_Y: usize = 240;
pub(crate) const TERM_W: usize = FB_WIDTH - 120;
pub(crate) const TERM_H: usize = 420;
pub(crate) const TERM_ROWS: usize = 10; // history rows + prompt row visible
pub(crate) const TERM_LINE_H: i32 = 36;
pub(crate) const SHELL_HISTORY_CAP: usize = 200;
pub(crate) const SHELL_LINE_CAP: usize = 200; // chars

pub(crate) static mut SHELL_HISTORY: Vec<String> = Vec::new();
pub(crate) static mut SHELL_LINE: String = String::new();
pub(crate) static mut SHELL_FA: bool = false;

/// Seed banner lines (kernel_main, before the shell task runs, so
/// the first frame already shows the terminal). Not mirrored to
/// serial here; the shell task prints its ready line on start.
pub(crate) fn shell_init_state() {
    unsafe {
        let h = &mut *(&raw mut SHELL_HISTORY);
        h.push("ParsaOS shell - ramfs mounted at /".to_string());
        h.push("type 'help' - Alt+Shift toggles EN/FA".to_string());
    }
}

/// Append one output line to scrollback + mirror it to serial.
pub(crate) fn shell_out(line: &str) {
    unsafe {
        let h = &mut *(&raw mut SHELL_HISTORY);
        h.push(line.to_string());
        if h.len() > SHELL_HISTORY_CAP {
            h.drain(0..h.len() - SHELL_HISTORY_CAP);
        }
    }
    kprintln!("[shell] {}", line);
}

/// Redraw the whole terminal: header (layout), last TERM_ROWS-1
/// history lines, then the prompt + edit line with cursor. IRQs
/// masked for the draw (same protocol as draw_sched_status) so the
/// mouse/tick IRQ redraws and cursor save/restore cannot race it;
/// the shaping allocations inside are heap-lock safe.
pub(crate) fn fb_draw_shell() {
    if FB_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    let daif: u64;
    unsafe {
        asm!("mrs {}, DAIF", out(reg) daif);
        asm!("msr DAIFSet, #2");
    }
    cursor_hide();
    let (history, line, fa) = unsafe {
        (
            (*(&raw const SHELL_HISTORY)).clone(),
            (*(&raw const SHELL_LINE)).clone(),
            SHELL_FA,
        )
    };
    fb_rect(TERM_X, TERM_Y, TERM_W, TERM_H, 0x081A2E);
    fb_rect(TERM_X, TERM_Y, TERM_W, 4, 0xFFD166);
    fb_text(TERM_X + 24, TERM_Y + 14, 2, 0xFFD166, "shell");
    fb_text(
        TERM_X + 150,
        TERM_Y + 14,
        2,
        0x7FD4FF,
        if fa { "FA - Alt+Shift for EN" } else { "EN - Alt+Shift for FA" },
    );
    let left = (TERM_X + 24) as i32;
    let right = (TERM_X + TERM_W - 24) as i32;
    let first_baseline = TERM_Y as i32 + 72;
    // Scrolling: only the tail of history that fits above the prompt.
    let show = TERM_ROWS - 1;
    let start = history.len().saturating_sub(show);
    for (i, text) in history[start..].iter().enumerate() {
        let color = if text.starts_with("parsa> ") {
            0x7FD4FF
        } else {
            0xD7E8F5
        };
        fb_text_shaped(
            left,
            right,
            first_baseline + i as i32 * TERM_LINE_H,
            color,
            text,
            fa,
        );
    }
    // Prompt follows the history until the screen fills, then pins
    // to the bottom row while history scrolls above it.
    let prompt_row = core::cmp::min(history.len(), show);
    let prompt_baseline = first_baseline + prompt_row as i32 * TERM_LINE_H;
    let prompt = format!("parsa> {}", line);
    let cursor_x = fb_text_shaped(left, right, prompt_baseline, 0xFFFFFF, &prompt, fa);
    if cursor_x >= left - 4 && cursor_x + 3 < right + 20 {
        fb_rect(
            cursor_x.max(TERM_X as i32 + 4) as usize,
            (prompt_baseline - 28) as usize,
            3,
            36,
            0x2EC4B6,
        );
    }
    let base = FB_ADDR.load(Ordering::Relaxed) as usize;
    cache_clean(base + TERM_Y * FB_STRIDE, TERM_H * FB_STRIDE);
    cursor_show();
    unsafe { asm!("msr DAIF, {}", in(reg) daif) };
}

/// Execute one command line; output goes through shell_out (except
/// clear, which wipes scrollback — the command itself was already
/// mirrored to serial by the caller).
pub(crate) fn shell_exec(cmdline: &str) {
    let cmdline = cmdline.trim();
    if cmdline.is_empty() {
        return;
    }
    let (cmd, rest) = match cmdline.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim_start()),
        None => (cmdline, ""),
    };
    match cmd {
        "help" => {
            for l in [
                "commands:",
                "  help            show this help",
                "  ls [dir]        list ramfs files",
                "  cat <path>      print a file",
                "  echo <text>     print text (Persian ok)",
                "  write <path> <text>  create/overwrite file",
                "  touch <path>    create empty file",
                "  uname | uptime  system info",
                "  clear           clear terminal",
            ] {
                shell_out(l);
            }
        }
        "echo" => shell_out(rest),
        "ls" => {
            let dir = if rest.is_empty() { "/" } else { rest };
            match ramfs_list(dir) {
                Some(entries) if entries.is_empty() => shell_out("(empty)"),
                Some(entries) => shell_out(&entries.join("  ")),
                None => shell_out(&format!("ls: {}: no such directory", ramfs_normalize(dir))),
            }
        }
        "cat" => {
            if rest.is_empty() {
                shell_out("usage: cat <path>");
            } else {
                match ramfs_read(rest) {
                    Some(content) => {
                        for l in content.lines() {
                            shell_out(l);
                        }
                    }
                    None => shell_out(&format!(
                        "cat: {}: no such file",
                        ramfs_normalize(rest)
                    )),
                }
            }
        }
        "write" => match rest.split_once(char::is_whitespace) {
            Some((path, text)) => {
                let content = format!("{}\n", text.trim_start());
                match ramfs_write(path, &content) {
                    Ok(n) => shell_out(&format!(
                        "wrote {} ({} bytes)",
                        ramfs_normalize(path),
                        n
                    )),
                    Err(e) => shell_out(&format!("write: {}", e)),
                }
            }
            None => shell_out("usage: write <path> <text>"),
        },
        "touch" => {
            if rest.is_empty() {
                shell_out("usage: touch <path>");
            } else if ramfs_read(rest).is_some() {
                shell_out(&format!("{} exists", ramfs_normalize(rest)));
            } else {
                match ramfs_write(rest, "") {
                    Ok(_) => shell_out(&format!("created {}", ramfs_normalize(rest))),
                    Err(e) => shell_out(&format!("touch: {}", e)),
                }
            }
        }
        "uname" => shell_out("ParsaOS 0.11 aarch64 (QEMU virt) ramfs+shell"),
        "uptime" | "tick" => shell_out(&format!(
            "up {}s (sched ticks {}, switches {}, keys dropped {})",
            TICK_COUNT.load(Ordering::Relaxed),
            SCHED_TICKS.load(Ordering::Relaxed),
            SCHED_SWITCHES.load(Ordering::Relaxed),
            KEY_DROPPED.load(Ordering::Relaxed)
        )),
        "clear" => unsafe {
            (*(&raw mut SHELL_HISTORY)).clear();
        },
        other => shell_out(&format!("unknown command: {} (try help)", other)),
    }
}

/// Shell task entry: consume key events, edit the line, run
/// commands on Enter. Batches all pending keys, redraws once, then
/// yields + wfi (timer IRQ wakes it at worst every 10 ms, and the
/// round-robin brings it back within ~4 quanta).
pub(crate) fn shell_task() -> ! {
    kprintln!("[shell] ParsaOS shell ready (ramfs at /, type 'help')");
    fb_draw_shell();
    loop {
        let mut dirty = false;
        while let Some(ev) = key_pop() {
            dirty = true;
            match ev {
                KEY_LAYOUT_EN | KEY_LAYOUT_FA => {
                    let fa = ev == KEY_LAYOUT_FA;
                    unsafe { SHELL_FA = fa };
                    kprintln!("[layout: {}]", if fa { "FA" } else { "EN" });
                }
                KEY_BACKSPACE => unsafe {
                    (*(&raw mut SHELL_LINE)).pop();
                },
                KEY_ENTER => {
                    let line = unsafe {
                        let l = (*(&raw const SHELL_LINE)).clone();
                        (*(&raw mut SHELL_LINE)).clear();
                        l
                    };
                    // Command echo into scrollback + serial, then run.
                    // (clear wipes the scrollback copy; serial keeps it.)
                    shell_out(&format!("parsa> {}", line));
                    shell_exec(&line);
                }
                _ => {
                    if let Some(c) = char::from_u32(ev) {
                        unsafe {
                            let l = &mut *(&raw mut SHELL_LINE);
                            if l.chars().count() < SHELL_LINE_CAP {
                                l.push(c);
                            }
                        }
                    }
                }
            }
        }
        if dirty {
            fb_draw_shell();
        } else {
            sched_yield();
            unsafe { asm!("wfi") };
        }
    }
}

// --- Mouse, cursor and clickable button — milestone 8 --------------
//
// Pointer events arrive as evdev: EV_ABS ABS_X/ABS_Y (tablet, scaled
// from the device range read via ABS_INFO) or EV_REL REL_X/REL_Y
// (mouse, deltas), EV_KEY BTN_LEFT/RIGHT/MIDDLE, each batch closed
// by EV_SYN/SYN_REPORT. Position is accumulated in PENDING_* and
// committed to the screen on SYN (or before a button event, so a
// click always lands where the pointer actually is).
//
// The cursor is a 12x18 arrow drawn at 2x with the framebuffer
// underneath saved first and restored on move — no flicker, no
// corruption of text. Every other framebuffer redraw (tick, typed
// line, button, coords) lifts the cursor first and puts it back
// after, so the saved background can never go stale. All drawing
// is serialised: IRQ handlers run with IRQs masked and the main
// loop masks IRQs around its polls.

// Milestone 11: button moved from (840,448) in the old title panel
// into the header's right side (860,140,320x56; mouse_test.py updated), so
// the shell terminal owns the full width below the header.
pub(crate) const BTN_X: usize = 860;
pub(crate) const BTN_Y: usize = 140;
pub(crate) const BTN_W: usize = 320;
pub(crate) const BTN_H: usize = 56;

pub(crate) static mut MOUSE_PRESENT: bool = false;
pub(crate) static mut MOUSE_ABS: bool = true;
pub(crate) static mut MOUSE_ABS_X: (u32, u32) = (0, 32767);
pub(crate) static mut MOUSE_ABS_Y: (u32, u32) = (0, 32767);
pub(crate) static mut MOUSE_X: i32 = (FB_WIDTH / 2) as i32;
pub(crate) static mut MOUSE_Y: i32 = (FB_HEIGHT / 2) as i32;
pub(crate) static mut PENDING_X: i32 = (FB_WIDTH / 2) as i32;
pub(crate) static mut PENDING_Y: i32 = (FB_HEIGHT / 2) as i32;
pub(crate) static mut CLICK_COUNT: u64 = 0;
pub(crate) static mut BTN_PRESSED: bool = false;
pub(crate) static mut BTN_HOVER: bool = false;
pub(crate) static mut LAST_PRINTED: (i32, i32) = (-1000, -1000);

// Arrow sprite, '#' = black outline, 'W' = white fill, '.' = clear.
// Hotspot is the tip at (0, 0).
pub(crate) const CURSOR: [&str; 18] = [
    "#...........",
    "##..........",
    "#W#.........",
    "#WW#........",
    "#WWW#.......",
    "#WWWW#......",
    "#WWWWW#.....",
    "#WWWWWW#....",
    "#WWWWWWW#...",
    "#WWWWWWWW#..",
    "#WWWWW#####.",
    "#WW#W#......",
    "#W#.#W#.....",
    "##..#W#.....",
    "#....#W#....",
    ".....#W#....",
    "......#W#...",
    ".......##...",
];
pub(crate) const CURSOR_SCALE: usize = 2;
pub(crate) const CURSOR_W: usize = 12 * CURSOR_SCALE;
pub(crate) const CURSOR_H: usize = 18 * CURSOR_SCALE;
pub(crate) static mut CURSOR_VISIBLE: bool = false;
pub(crate) static mut CURSOR_SAVED: [u32; CURSOR_W * CURSOR_H] = [0; CURSOR_W * CURSOR_H];
pub(crate) static mut CURSOR_SAVED_XY: (usize, usize, usize, usize) = (0, 0, 0, 0); // x, y, w, h

pub(crate) fn fb_clean_rows(y: usize, h: usize) {
    let base = FB_ADDR.load(Ordering::Relaxed) as usize;
    if base != 0 {
        let y = core::cmp::min(y, FB_HEIGHT - 1);
        let h = core::cmp::min(h, FB_HEIGHT - y);
        cache_clean(base + y * FB_STRIDE, h * FB_STRIDE);
    }
}

/// Restore the background under the cursor (no-op if not drawn).
pub(crate) fn cursor_hide() {
    unsafe {
        if !CURSOR_VISIBLE {
            return;
        }
        CURSOR_VISIBLE = false;
        let (x, y, w, h) = CURSOR_SAVED_XY;
        for row in 0..h {
            for col in 0..w {
                fb_pixel(x + col, y + row, CURSOR_SAVED[row * CURSOR_W + col]);
            }
        }
        fb_clean_rows(y, h);
    }
}

/// Save the background and draw the arrow at the current position.
pub(crate) fn cursor_show() {
    unsafe {
        if CURSOR_VISIBLE || !MOUSE_PRESENT || FB_ADDR.load(Ordering::Relaxed) == 0 {
            return;
        }
        let x = MOUSE_X.clamp(0, FB_WIDTH as i32 - 1) as usize;
        let y = MOUSE_Y.clamp(0, FB_HEIGHT as i32 - 1) as usize;
        let w = core::cmp::min(CURSOR_W, FB_WIDTH - x);
        let h = core::cmp::min(CURSOR_H, FB_HEIGHT - y);
        for row in 0..h {
            for col in 0..w {
                CURSOR_SAVED[row * CURSOR_W + col] = fb_get_pixel(x + col, y + row);
            }
        }
        CURSOR_SAVED_XY = (x, y, w, h);
        for (row, line) in CURSOR.iter().enumerate() {
            for (col, ch) in line.chars().enumerate() {
                let rgb = match ch {
                    '#' => 0x000000,
                    'W' => 0xFFFFFF,
                    _ => continue,
                };
                fb_rect(
                    x + col * CURSOR_SCALE,
                    y + row * CURSOR_SCALE,
                    CURSOR_SCALE,
                    CURSOR_SCALE,
                    rgb,
                );
            }
        }
        CURSOR_VISIBLE = true;
        fb_clean_rows(y, h);
    }
}

pub(crate) fn mouse_in_button(x: i32, y: i32) -> bool {
    x >= BTN_X as i32
        && x < (BTN_X + BTN_W) as i32
        && y >= BTN_Y as i32
        && y < (BTN_Y + BTN_H) as i32
}

/// Draw the counter button. Caller must have lifted the cursor
/// (fb_draw_button does); framebuffer_init calls this directly
/// before any cursor exists. No allocation: it runs pre-heap.
pub(crate) fn draw_button_inner() {
    if FB_ADDR.load(Ordering::Relaxed) == 0 {
        return;
    }
    let (hover, pressed, count) = unsafe { (BTN_HOVER, BTN_PRESSED, CLICK_COUNT) };
    let border = if hover { 0xFFD166 } else { 0x2EC4B6 };
    let fill = if pressed {
        0x1D7A6F
    } else if hover {
        0x17507E
    } else {
        0x123B63
    };
    fb_rect(BTN_X, BTN_Y, BTN_W, BTN_H, border);
    fb_rect(BTN_X + 3, BTN_Y + 3, BTN_W - 6, BTN_H - 6, fill);
    // Label "click me: N" built on the stack.
    let mut buf = [0u8; 32];
    let mut len = 0;
    for b in b"click me: " {
        buf[len] = *b;
        len += 1;
    }
    let mut digits = [0u8; 20];
    let mut d = 0;
    let mut v = count;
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
        let text_w = len * 27; // fb_text advance at scale 3
        fb_text(
            BTN_X + (BTN_W - text_w) / 2,
            BTN_Y + (BTN_H - 24) / 2,
            3,
            0xFFFFFF,
            s,
        );
    }
    fb_clean_rows(BTN_Y, BTN_H);
}

pub(crate) fn fb_draw_button() {
    cursor_hide();
    draw_button_inner();
    cursor_show();
}

/// Pointer coordinates in the status bar (right side; tick is left).
/// Caller must have lifted the cursor.
pub(crate) fn draw_coords_inner() {
    if FB_ADDR.load(Ordering::Relaxed) == 0 || !unsafe { MOUSE_PRESENT } {
        return;
    }
    let (x, y) = unsafe { (MOUSE_X, MOUSE_Y) };
    fb_rect(FB_WIDTH - 280, FB_HEIGHT - 36, 256, 28, 0x0B1D33);
    let mut buf = [0u8; 32];
    let mut len = 0;
    for b in b"mouse " {
        buf[len] = *b;
        len += 1;
    }
    for (i, v) in [x, y].iter().enumerate() {
        if i > 0 {
            buf[len] = b',';
            len += 1;
        }
        let mut digits = [0u8; 10];
        let mut d = 0;
        let mut v = (*v).max(0) as u32;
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
    }
    if let Ok(s) = core::str::from_utf8(&buf[..len]) {
        fb_text(FB_WIDTH - 272, FB_HEIGHT - 32, 2, 0x7FD4FF, s);
    }
    fb_clean_rows(FB_HEIGHT - 44, 44);
}

/// Commit PENDING_* to the screen: move cursor, update hover/coords.
pub(crate) fn mouse_commit() {
    unsafe {
        let (nx, ny) = (
            PENDING_X.clamp(0, FB_WIDTH as i32 - 1),
            PENDING_Y.clamp(0, FB_HEIGHT as i32 - 1),
        );
        if nx == MOUSE_X && ny == MOUSE_Y {
            return;
        }
        cursor_hide();
        MOUSE_X = nx;
        MOUSE_Y = ny;
        let hover = mouse_in_button(nx, ny);
        if hover != BTN_HOVER {
            BTN_HOVER = hover;
            draw_button_inner();
        }
        draw_coords_inner();
        cursor_show();
        // Serial evidence without spamming: first move, then every
        // ~100px of travel from the last printed position.
        let (lx, ly) = LAST_PRINTED;
        if (nx - lx).abs() >= 100 || (ny - ly).abs() >= 100 {
            LAST_PRINTED = (nx, ny);
            let mut uart = Uart;
            let _ = writeln!(uart, "[mouse] move ({}, {})", nx, ny);
        }
    }
}

pub(crate) fn scale_abs(value: u32, range: (u32, u32), extent: i32) -> i32 {
    let (min, max) = range;
    let v = value.clamp(min, max) as u64;
    // Round to nearest so an injected (1000, 451) lands on (1000, 451).
    let span = (max - min) as u64;
    (((v - min as u64) * (extent as u64 - 1) + span / 2) / span) as i32
}

/// Handle one evdev event from the pointer device.
pub(crate) fn mouse_handle_event(ev_type: u16, code: u16, value: u32) {
    let mut uart = Uart;
    unsafe {
        match ev_type {
            EV_ABS => match code {
                0 => PENDING_X = scale_abs(value, MOUSE_ABS_X, FB_WIDTH as i32),
                1 => PENDING_Y = scale_abs(value, MOUSE_ABS_Y, FB_HEIGHT as i32),
                _ => {} // ABS_PRESSURE etc.: ignored
            },
            EV_REL => match code {
                0 => {
                    PENDING_X =
                        (PENDING_X + value as i32).clamp(0, FB_WIDTH as i32 - 1)
                }
                1 => {
                    PENDING_Y =
                        (PENDING_Y + value as i32).clamp(0, FB_HEIGHT as i32 - 1)
                }
                _ => {} // wheel etc.: ignored for now
            },
            EV_KEY => {
                mouse_commit();
                let (x, y) = (MOUSE_X, MOUSE_Y);
                let inside = mouse_in_button(x, y);
                match (code, value) {
                    (BTN_LEFT, 1) => {
                        if inside {
                            CLICK_COUNT += 1;
                            BTN_PRESSED = true;
                            let _ = writeln!(
                                uart,
                                "[mouse] click at ({}, {}) inside button, count={}",
                                x, y, CLICK_COUNT
                            );
                        } else {
                            let _ = writeln!(
                                uart,
                                "[mouse] click at ({}, {}) outside button, count={}",
                                x, y, CLICK_COUNT
                            );
                        }
                        fb_draw_button();
                    }
                    (BTN_LEFT, 0) => {
                        BTN_PRESSED = false;
                        let _ = writeln!(uart, "[mouse] release at ({}, {})", x, y);
                        fb_draw_button();
                    }
                    (BTN_RIGHT, 1) => {
                        let _ = writeln!(uart, "[mouse] right click at ({}, {})", x, y);
                    }
                    (BTN_MIDDLE, 1) => {
                        let _ = writeln!(uart, "[mouse] middle click at ({}, {})", x, y);
                    }
                    _ => {}
                }
            }
            EV_SYN => mouse_commit(),
            _ => {}
        }
    }
}

/// Drain completed event buffers from one device's used ring,
/// dispatch to its handler, re-offer the buffers.
pub(crate) fn input_poll(mouse: bool) {
    let slot = if mouse {
        &raw mut MOUSE_DEV
    } else {
        &raw mut KBD_DEV
    };
    let Some(dev) = (unsafe { &mut *slot }) else {
        return;
    };
    // Acknowledge device interrupt if pending (also in IRQ path).
    let istatus = vmmio_read(dev.base, VMMIO_INTERRUPT_STATUS);
    if istatus != 0 {
        vmmio_write(dev.base, VMMIO_INTERRUPT_ACK, istatus);
    }
    cache_clean_invalidate(dev.used, PAGE_SIZE);
    cache_clean_invalidate(dev.buffers, PAGE_SIZE);
    let used_idx = unsafe { read_volatile((dev.used + 2) as *const u16) } as u64;
    let mut processed = 0usize;
    while dev.last_used != used_idx {
        let slot_idx = (dev.last_used as usize) % dev.qsize;
        // used ring entry: id u32, len u32 at used+4+slot*8
        let id = unsafe { read_volatile((dev.used + 4 + slot_idx * 8) as *const u32) } as usize;
        if id < dev.qsize {
            let buf = dev.buffers + id * EV_BUF_SIZE;
            let ev_type = unsafe { read_volatile(buf as *const u16) };
            let code = unsafe { read_volatile((buf + 2) as *const u16) };
            let value = unsafe { read_volatile((buf + 4) as *const u32) };
            if mouse {
                mouse_handle_event(ev_type, code, value);
            } else {
                kbd_handle_event(ev_type, code, value);
            }
            dev.requeue(id);
        }
        dev.last_used = dev.last_used.wrapping_add(1);
        processed += 1;
        if processed > dev.qsize * 4 {
            break; // safety: never spin forever on a corrupt ring
        }
    }
}

