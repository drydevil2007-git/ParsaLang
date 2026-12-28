//! ParsaOS kernel module: shell — milestone 11, extended by
//! milestones 13-15.
//!
//! The shell is a kernel task (spawned by `sched_init`) consuming
//! the key ring from `input.rs`. It owns the edit line and the
//! scrollback history; the GUI compositor (`gui.rs`) renders them
//! inside the terminal window. Every history line is mirrored to
//! serial as "[shell] ..." so QEMU logs carry the same evidence as
//! the screenshot. Commands: help, echo, ls, cat, write, touch, rm,
//! open (viewer window), windows, terminal (reopen), sync (ParsaFS
//! snapshot to virtio-blk, m14), parsa (run the embedded ParsaLang
//! bytecode app, m15), run/file (run a .pbc from ramfs + magic-byte
//! format detection, m16 part 2), uname, uptime/tick, clear.
//! Persian works end to end: ISIRI 9147 input (Alt+Shift), shaped
//! RTL output in the
//! terminal window.
//!
//! Concurrency: the whole key batch (line editing + command
//! execution, including ramfs/gui/blk/vm access) runs with IRQs
//! masked, the kernel-wide serialization protocol — the compositor
//! and mouse IRQ therefore never observe torn shell/ramfs/gui
//! state. The price is a delayed quantum during long commands
//! (sync/parsa), never a lost tick or key (rings + pending IRQs).

use crate::*;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub(crate) const SHELL_HISTORY_CAP: usize = 200;
pub(crate) const SHELL_LINE_CAP: usize = 200; // chars

pub(crate) static mut SHELL_HISTORY: Vec<String> = Vec::new();
pub(crate) static mut SHELL_LINE: String = String::new();
pub(crate) static mut SHELL_FA: bool = false;

/// Seed banner lines (kernel_main, before the shell task runs, so
/// the first GUI frame already shows them in the terminal window).
pub(crate) fn shell_init_state() {
    unsafe {
        let h = &mut *(&raw mut SHELL_HISTORY);
        h.push("ParsaOS 0.15 shell ready - type 'help'".to_string());
        h.push("Click a titlebar to drag; X closes.".to_string());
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
    gui::mark_dirty();
}

/// Execute one command line; output goes through shell_out (except
/// clear, which wipes scrollback — the command itself was already
/// mirrored to serial by the caller). Runs with IRQs masked (see
/// module docs).
pub(crate) fn shell_exec(cmdline: &str) {
    let cmdline = cmdline.trim();
    if cmdline.is_empty() {
        return;
    }
    let (cmd, rest) = match cmdline.split_once(char::is_whitespace) {
        Some((c, r)) => (c, r.trim_start()),
        None => (cmdline, ""),
    };
    let fs = crate::ramfs::ramfs();
    match cmd {
        "help" => {
            for l in [
                "ParsaOS shell commands:",
                "  help             this list",
                "  ls [dir]         list ramfs files",
                "  cat <file>       print a file",
                "  write <f> <text> write text to a file",
                "  touch <file>     create empty file",
                "  rm <file>        remove a file",
                "  echo <text>      print text (FA/EN)",
                "  open <file>      show file in viewer",
                "  windows          list open windows",
                "  terminal         reopen terminal window",
                "  sync             save ramfs to ParsaFS disk",
                "  parsa [file]     run ParsaLang demo or .pbc file",
                "  run <file>       run a .pbc program from ramfs",
                "  file <name>      detect format + compat profile",
                "  pkg list <file>  inspect .deb or .tar.gz",
                "  install <file>   install a safe package under /apps",
                "  uname / uptime   system info",
                "  clear            clear terminal",
            ] {
                shell_out(l);
            }
        }
        "echo" => shell_out(rest),
        "ls" => {
            let dir = if rest.is_empty() { "/" } else { rest };
            let entries = fs.list_dir(dir);
            if entries.is_empty() && crate::ramfs::normalize(dir) != "/" {
                shell_out(&format!(
                    "ls: {}: no such directory",
                    crate::ramfs::normalize(dir)
                ));
            } else if entries.is_empty() {
                shell_out("(empty)");
            } else {
                shell_out(&entries.join("  "));
            }
        }
        "cat" => {
            if rest.is_empty() {
                shell_out("usage: cat <file>");
            } else if let Some(text) = fs.read_string(rest) {
                let mut count = 0usize;
                for l in text.lines() {
                    if count >= 40 {
                        shell_out("... (truncated)");
                        break;
                    }
                    shell_out(l);
                    count += 1;
                }
            } else {
                shell_out(&format!("cat: no such file: {}", rest));
            }
        }
        "write" => match rest.split_once(char::is_whitespace) {
            Some((path, text)) => match crate::ramfs::validate(path) {
                Ok(p) => {
                    let n = fs.put(&p, text.trim_start().as_bytes());
                    shell_out(&format!("wrote {} ({} bytes)", p, n));
                }
                Err(e) => shell_out(&format!("write: {}", e)),
            },
            None => shell_out("usage: write <file> <text>"),
        },
        "touch" => {
            if rest.is_empty() {
                shell_out("usage: touch <file>");
            } else if fs.read(rest).is_some() {
                shell_out(&format!("{} exists", crate::ramfs::normalize(rest)));
            } else {
                match crate::ramfs::validate(rest) {
                    Ok(p) => {
                        fs.put(&p, b"");
                        shell_out(&format!("created {}", p));
                    }
                    Err(e) => shell_out(&format!("touch: {}", e)),
                }
            }
        }
        "rm" => {
            if rest.is_empty() {
                shell_out("usage: rm <file>");
            } else if fs.remove(rest) {
                shell_out(&format!("removed {}", crate::ramfs::normalize(rest)));
            } else {
                shell_out(&format!("rm: no such file: {}", rest));
            }
        }
        "open" => {
            if rest.is_empty() {
                shell_out("usage: open <file>");
            } else if fs.read(rest).is_some() {
                let shown = crate::ramfs::normalize(rest);
                gui::open_viewer(&shown);
                shell_out(&format!("opened {} in viewer", shown));
            } else {
                shell_out(&format!("open: no such file: {}", rest));
            }
        }
        "windows" => shell_out(&gui::windows_list()),
        "terminal" => {
            gui::open_terminal();
            shell_out("terminal window open");
        }
        "sync" => {
            if !blk::ready() {
                shell_out("sync: no virtio-blk device attached");
            } else {
                match blk::save_ramfs(fs) {
                    Ok((files, bytes)) => shell_out(&format!(
                        "synced {} files ({} bytes) to ParsaFS on virtio-blk",
                        files, bytes
                    )),
                    Err(e) => shell_out(&format!("sync failed: {}", e)),
                }
            }
        }
        "parsa" => {
            if rest.is_empty() || rest == "hello" {
                run_pbc("embedded hello.pbc", vm::HELLO_PBC);
            } else {
                run_file(fs, rest);
            }
        }
        "run" => {
            if rest.is_empty() {
                shell_out("usage: run <file.pbc>");
            } else {
                run_file(fs, rest);
            }
        }
        "file" => {
            if rest.is_empty() {
                shell_out("usage: file <name>");
            } else if let Some(bytes) = fs.read(rest) {
                let shown = crate::ramfs::normalize(rest);
                let d = filetype::detect(&shown, bytes);
                // Split lines so nothing clips in the 620px terminal.
                shell_out(&format!("{} ({} bytes)", shown, bytes.len()));
                shell_out(&format!("  {}", d.format));
                shell_out(&format!("  profile: {}", d.profile));
            } else {
                shell_out(&format!("file: no such file: {}", rest));
            }
        }
        "pkg" => match rest.split_once(char::is_whitespace) {
            Some(("list", path)) if !path.trim().is_empty() => {
                let path = path.trim();
                if let Some(bytes) = fs.read(path).map(|b| b.to_vec()) {
                    match pkg::list(&bytes) {
                        Ok(lines) => for line in lines { shell_out(&line); },
                        Err(e) => shell_out(&format!("pkg: {}", e)),
                    }
                } else {
                    shell_out(&format!("pkg: no such file: {}", path));
                }
            }
            _ => shell_out("usage: pkg list <file>"),
        },
        "install" => {
            if rest.is_empty() {
                shell_out("usage: install <file.deb|file.tar.gz>");
            } else if let Some(bytes) = fs.read(rest).map(|b| b.to_vec()) {
                match pkg::install(fs, &bytes) {
                    Ok((name, count, total, refused)) => {
                        shell_out(&format!("installed {} files ({} bytes) under /apps/{}", count, total, name));
                        for entry in refused { shell_out(&format!("install refused: {}", entry)); }
                    }
                    Err(e) => shell_out(&format!("install: {}", e)),
                }
            } else {
                shell_out(&format!("install: no such file: {}", rest));
            }
        }
        "uname" => shell_out("ParsaOS 0.15 aarch64 (QEMU virt) gui+ramfs+shell+blk+parsavm"),
        "uptime" | "tick" => shell_out(&format!(
            "up {}s (sched ticks {}, switches {}, keys dropped {})",
            TICK_COUNT.load(Ordering::Relaxed),
            SCHED_TICKS.load(Ordering::Relaxed),
            SCHED_SWITCHES.load(Ordering::Relaxed),
            KEY_DROPPED.load(Ordering::Relaxed)
        )),
        "clear" => unsafe {
            (*(&raw mut SHELL_HISTORY)).clear();
            gui::mark_dirty();
        },
        other => shell_out(&format!("unknown command: {} (try help)", other)),
    }
}

/// Run ParsaLang bytecode on the in-kernel VM (milestone 15 for
/// the embedded demo, milestone 16 part 2 for ramfs files);
/// output to serial as "[parsa] ..." and into the terminal
/// scrollback.
fn run_pbc(name: &str, bytes: &[u8]) {
    kprintln!("[parsa] running {} ({} bytes)", name, bytes.len());
    shell_out(&format!("ParsaLang VM: {} ({} bytes)", name, bytes.len()));
    match vm::run(bytes) {
        Ok((output, steps)) => {
            for line in output.lines() {
                kprintln!("[parsa] {}", line);
                shell_out(&format!("  {}", line));
            }
            let ok = format!("ok: ran in {} instructions", steps);
            kprintln!("[parsa] {}", ok);
            shell_out(&format!("[{}]", ok));
        }
        Err(e) => {
            kprintln!("[parsa] error: {}", e);
            shell_out(&format!("run: {}: {}", name, e));
        }
    }
}

/// `run <file>` / `parsa <file>`: load a program from ramfs and
/// execute it. PBC1 bytecode (by magic, whatever the name) runs on
/// the VM. ParsaLang source cannot be compiled in-kernel yet: the
/// host `parsac` compiler in lang/ is a ~140 KB std-based crate
/// (lexer/parser/codegen), not a clean no_std port, so say so
/// honestly instead of pretending. Other formats get a pointer to
/// `file` for the compat profile that would handle them.
fn run_file(fs: &crate::ramfs::Ramfs, path: &str) {
    let shown = crate::ramfs::normalize(path);
    let Some(bytes) = fs.read(path) else {
        shell_out(&format!("run: no such file: {}", path));
        return;
    };
    // Copy out of ramfs: VM output goes through shell_out/gui while
    // we hold no fs borrow, and the copy is tiny (bytecode apps).
    let bytes = bytes.to_vec();
    let d = filetype::detect(&shown, &bytes);
    match d.kind {
        filetype::Kind::Pbc => run_pbc(&shown, &bytes),
        filetype::Kind::ParsaSource => {
            shell_out(&format!("run: {} is ParsaLang source", shown));
            shell_out("  in-kernel compile not available yet");
            shell_out("  host: parsac hello.parsa -o hello.pbc, then run the .pbc");
        }
        _ if shown.to_ascii_lowercase().ends_with(".pbc") => {
            shell_out(&format!("run: {}: bad magic (expected PBC1)", shown));
            shell_out(&format!("  detected: {}", d.format));
        }
        _ => {
            shell_out(&format!("run: {}: not a Parsa program", shown));
            shell_out(&format!("  {} -> profile: {}", d.format, d.profile));
        }
    }
}

/// Shell task entry: consume key events, edit the line, run
/// commands on Enter. Batches all pending keys with IRQs masked
/// (see module docs), repaints the desktop if dirty, then yields +
/// wfi (timer IRQ wakes it at worst every 10 ms, and the
/// round-robin brings it back within ~4 quanta).
pub(crate) fn shell_task() -> ! {
    kprintln!("[shell] ParsaOS shell ready (ramfs at /, type 'help')");
    gui::mark_dirty();
    loop {
        let mut dirty = false;
        let daif: u64;
        unsafe {
            asm!("mrs {}, DAIF", out(reg) daif);
            asm!("msr DAIFSet, #2");
        }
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
            gui::mark_dirty();
        }
        unsafe { asm!("msr DAIF, {}", in(reg) daif) };
        // Repaint here too (not only idle) so typed keys and shell
        // output appear without waiting for the idle quantum; also
        // picks up tick/mouse dirty flags when no keys arrived.
        gui::render_if_dirty();
        if !dirty {
            sched_yield();
            unsafe { asm!("wfi") };
        }
    }
}
