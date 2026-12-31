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

// Milestone 27: native database instance + boot-time table load.
static mut DB: Option<crate::db::Database> = None;

fn db() -> &'static mut crate::db::Database {
    unsafe {
        let slot = &mut *(&raw mut DB);
        slot.get_or_insert_with(crate::db::Database::new)
    }
}

pub(crate) fn db_load() {
    let fs = crate::ramfs::ramfs();
    let paths: Vec<String> = fs.paths();
    let mut loaded = 0usize;
    for p in paths {
        if p.starts_with("/var/lib/parsadb/") && p.ends_with(".db") {
            if let Some(bytes) = fs.read(&p) {
                match db().load(bytes) {
                    Ok(()) => loaded += 1,
                    Err(e) => kprintln!("[db] load {} failed: {}", p, e),
                }
            }
        }
    }
    if loaded > 0 {
        kprintln!("[db] loaded {} table(s) from /var/lib/parsadb", loaded);
    }
}

/// Seed banner lines (kernel_main, before the shell task runs, so
/// the first GUI frame already shows them in the terminal window).
pub(crate) fn shell_init_state() {
    unsafe {
        let h = &mut *(&raw mut SHELL_HISTORY);
        h.push("ParsaOS 0.22 shell ready - type 'help'".to_string());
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
                "  run <file> [..]  run .pbc or Linux ELF from ramfs",
                "  file <name>      detect format + compat profile",
                "  pkg list <file>  inspect .deb/.tar.gz/.tar.xz/.tar.zst/.tar package",
                "  install <file>   install package under /apps/<name>/",
                "                   resolves Depends from /var/cache/parsa/debs/",
                "  db <sql>         run SQL on the native database",
                "  db run <file>    run a .sql script from ramfs",
                "  print <f> [out]  render text to PDF (default /print/out.pdf)",
                "  dongle [verify f] verify the signed license dongle (or 'dongle usb')",
                "  ifconfig         show network config (virtio-net)",
                "  dhcp             acquire an IPv4 lease (DHCP discover/request)",
                "  netstat          show active TCP connections",
                "  ping <ip|host>   ICMP echo",
                "  wget <url> [out] HTTP GET into ramfs",
                "  browse <url>     fetch a page and open the browser",
                "  scroll <n>       scroll the browser page by n lines",
                "  sound            show the virtio-snd device",
                "  beep [freq] [ms] play a sine tone (default 440 Hz, 500 ms)",
                "  usb              show the xHCI USB keyboard",
                "  store [list|search <t>|info <n>|install <n>|remove <n>|open|sync <url>]",
                "                   App Store catalog, install/remove, GUI window",
                "  update [check|status|apply <file>|rollback]",
                "                   signed system updates + single-step rollback",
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
                shell_out("usage: run <file> [args...]");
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
        "pkg" => {
            let path = rest.strip_prefix("list ").map(|s| s.trim()).unwrap_or("");
            if path.is_empty() {
                shell_out("usage: pkg list <file.deb|file.tar.gz|file.tar.xz|file.tar.zst|file.tar>");
            } else if let Some(bytes) = fs.read(path) {
                let bytes = bytes.to_vec();
                match crate::pkg::inspect(&bytes) {
                    Ok(info) => print_pkg_info(&info, None),
                    Err(e) => shell_out(&format!("pkg: {}: {}", path, e)),
                }
            } else {
                shell_out(&format!("pkg: no such file: {}", path));
            }
        }
        "install" => {
            if rest.is_empty() {
                shell_out("usage: install <file.deb|file.tar.gz|file.tar.xz|file.tar.zst|file.tar>");
            } else {
                match install_from_cache(fs, rest) {
                    Ok((packages, files)) => shell_out(&format!("install ok: {} packages, {} files", packages, files)),
                    Err(e) => shell_out(&format!("install: {}", e)),
                }
            }
        }
        "db" => db_command(fs, rest),
        "print" => print_command(fs, rest),
        "dongle" => dongle_command(fs, rest),
        "ifconfig" | "ip" => ifconfig_command(),
        "dhcp" => dhcp_command(),
        "netstat" => netstat_command(),
        "ping" => ping_command(rest),
        "wget" => wget_command(rest),
        "browse" => browse_command(rest),
        "scroll" => scroll_command(rest),
        "sound" => shell_out(&format!("[sound] {}", crate::sound::summary())),
        "beep" => beep_command(rest),
        "usb" => shell_out(&format!("[usb] {}", crate::usb::summary())),
        "store" => store_command(fs, rest),
        "update" => update_command(fs, rest),
        "uname" => shell_out("ParsaOS 0.22 aarch64 (QEMU virt) gui+ramfs+shell+blk+parsavm"),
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

/// Milestone 27: SQL on the native database (`db`, `db run <file>`).
fn db_command(fs: &mut crate::ramfs::Ramfs, rest: &str) {
    let rest = rest.trim();
    if rest.is_empty() {
        let tables = db().table_list();
        if tables.is_empty() {
            shell_out("db: no tables (try: db CREATE TABLE ... or db run /sql/demo.sql)");
            return;
        }
        for (name, cols, rows) in tables {
            shell_out(&format!("table {} ({} columns, {} rows)", name, cols, rows));
        }
        return;
    }
    if let Some(path) = rest.strip_prefix("run ").map(|s| s.trim()) {
        if let Some(text) = fs.read_string(path) {
            for stmt in crate::db::split_statements(&text) {
                run_db_stmt(fs, &stmt);
            }
        } else {
            shell_out(&format!("db: no such file: {}", path));
        }
        return;
    }
    let stmt = rest.trim_end_matches(';').trim();
    run_db_stmt(fs, stmt);
}

fn run_db_stmt(fs: &mut crate::ramfs::Ramfs, stmt: &str) {
    if stmt.trim().is_empty() {
        return;
    }
    match db().execute(stmt) {
        Ok(out) => {
            if out.is_select {
                shell_out(&format!("[db] {}", out.columns.join(" | ")));
                for row in &out.rows {
                    shell_out(&format!("[db] {}", row.join(" | ")));
                }
                shell_out(&format!(
                    "[db] ({} row{})",
                    out.rows.len(),
                    if out.rows.len() == 1 { "" } else { "s" }
                ));
            } else {
                shell_out(&format!("[db] ok: {}", out.message));
            }
            if let Some(k) = &out.touched {
                if let Some(bytes) = db().serialize(k) {
                    fs.put(&format!("/var/lib/parsadb/{}.db", k), &bytes);
                }
            }
            if let Some(k) = &out.dropped {
                fs.remove(&format!("/var/lib/parsadb/{}.db", k));
            }
        }
        Err(e) => shell_out(&format!("[db] error: {}", e)),
    }
}

/// Milestone 27: render a text file to PDF (`print <file> [out.pdf]`).
fn print_command(fs: &mut crate::ramfs::Ramfs, rest: &str) {
    let mut words = rest.split_whitespace();
    let path = words.next().unwrap_or("");
    let out_path = words.next().unwrap_or("/print/out.pdf");
    if path.is_empty() {
        shell_out("usage: print <file> [out.pdf]");
        return;
    }
    let Some(text) = fs.read_string(path) else {
        shell_out(&format!("print: no such file: {}", path));
        return;
    };
    let out_norm = crate::ramfs::normalize(out_path);
    if let Err(e) = crate::ramfs::validate(&out_norm) {
        shell_out(&format!("print: {}", e));
        return;
    }
    let shown = crate::ramfs::normalize(path);
    let title = shown.rsplit('/').next().unwrap_or("document");
    let (pdf, st) = crate::print::render_pdf(&text, title);
    fs.put(&out_norm, &pdf);
    shell_out(&format!(
        "[print] wrote {} ({} bytes, {} page{}, {} lines, {} Persian RTL)",
        out_norm,
        st.bytes,
        st.pages,
        if st.pages == 1 { "" } else { "s" },
        st.lines,
        st.persian_lines
    ));
    shell_out(&format!(
        "[print] PDF 1.4 with embedded 612x792 RGB page image (render-to-PDF) + {} selectable Latin text line(s)",
        st.text_lines
    ));
}

/// Milestone 27: verify the signed software dongle license (file or
/// USB mass-storage token via `dongle usb`).
fn dongle_command(fs: &crate::ramfs::Ramfs, rest: &str) {
    if rest.trim() == "usb" {
        let Some(text) = crate::usb::dongle_token() else {
            shell_out("dongle: no USB dongle token found");
            return;
        };
        match crate::dongle::verify_license(&text) {
            Ok(info) => {
                let s = crate::dongle::summary(&info);
                let mut lines = s.lines();
                if let Some(first) = lines.next() {
                    shell_out(&format!(
                        "[dongle] USB token: {}",
                        first.trim_start_matches("dongle: ")
                    ));
                }
                for line in lines {
                    shell_out(line);
                }
                kprintln!(
                    "[dongle] valid USB token license for {} ({})",
                    info.app, info.vendor
                );
            }
            Err(e) => {
                shell_out(&format!(
                    "dongle: INVALID USB token license ({}): token missing or tampered",
                    e
                ));
                kprintln!("[dongle] rejected USB token: {}", e);
            }
        }
        return;
    }
    let path = if rest.is_empty() {
        "/etc/parsa-dongle.lic"
    } else if let Some(p) = rest.strip_prefix("verify ") {
        p.trim()
    } else {
        rest.trim()
    };
    let Some(text) = fs.read_string(path) else {
        shell_out(&format!("dongle: no license at {}", path));
        return;
    };
    match crate::dongle::verify_license(&text) {
        Ok(info) => {
            for line in crate::dongle::summary(&info).lines() {
                shell_out(line);
            }
            kprintln!("[dongle] valid license for {} ({})", info.app, info.vendor);
        }
        Err(e) => {
            shell_out(&format!(
                "dongle: INVALID license ({}): dongle missing or tampered",
                e
            ));
            kprintln!("[dongle] rejected {}: {}", path, e);
        }
    }
}

/// Print package metadata + entries + refused entries (m19).
fn print_pkg_info(info: &crate::pkg::PkgInfo, prefix: Option<&str>) {
    shell_out(&format!(
        "package format: {} ({} entries, {} bytes)",
        info.format,
        info.entries.len(),
        info.total_bytes
    ));
    if let Some(c) = &info.control {
        shell_out(&format!(
            "  Package: {} {} ({})",
            c.package, c.version, c.architecture
        ));
        if !c.depends.is_empty() {
            shell_out(&format!("  Depends: {}", c.depends));
        }
        if !c.pre_depends.is_empty() {
            shell_out(&format!("  Pre-Depends: {}", c.pre_depends));
        }
    }
    for e in &info.entries {
        if e.is_dir {
            shell_out(&format!("  dir  {}", e.path));
        } else {
            shell_out(&format!("  file {} ({} bytes, mode {:o})", e.path, e.size, e.mode));
        }
    }
    for s in &info.skipped {
        shell_out(&format!("  refused: {}", s));
    }
    if let Some(p) = prefix {
        shell_out(&format!("  install prefix: {}", p));
    }
}

/// Filename stem for the install dir: /hello-tar.tar.gz -> hello-tar.
fn pkg_stem(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let stem = base
        .strip_suffix(".tar.gz")
        .or_else(|| base.strip_suffix(".tar.xz"))
        .or_else(|| base.strip_suffix(".tar.zst"))
        .or_else(|| base.strip_suffix(".tar.zstd"))
        .or_else(|| base.strip_suffix(".tgz"))
        .or_else(|| base.strip_suffix(".txz"))
        .or_else(|| base.strip_suffix(".deb"))
        .or_else(|| base.strip_suffix(".tar"))
        .unwrap_or(base);
    stem.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' })
        .collect()
}

fn install_from_cache(fs: &mut crate::ramfs::Ramfs, requested: &str) -> Result<(usize, usize), String> {
    const CACHE: &str = "/var/cache/parsa/debs/";
    const STATUS: &str = "/var/lib/dpkg/status";
    let requested_path = crate::ramfs::normalize(requested);
    let root_bytes = fs.read(&requested_path)
        .ok_or_else(|| format!("no such package file: {}", requested_path))?.to_vec();

    let status_bytes = fs.read(STATUS).unwrap_or(&[]).to_vec();
    let installed = crate::pkg::parse_status(&status_bytes)?;
    let root_info = crate::pkg::inspect(&root_bytes)?;
    if let Some(control) = root_info.control.as_ref() {
        if crate::pkg::already_installed(control, &installed) {
            shell_out(&format!("{} {} is already installed", control.package, control.version));
            return Ok((0, 0));
        }
        if installed.iter().any(|old| old.package == control.package) {
            return Err(format!("{} is already installed at another version; package upgrades are not implemented", control.package));
        }
    }

    // Only explicitly staged files are considered as dependency sources.
    // This keeps resolver behavior deterministic and avoids treating every
    // arbitrary .deb elsewhere on ramfs as an install repository.
    let mut packages: Vec<(String, Vec<u8>)> = alloc::vec![(requested_path.clone(), root_bytes)];
    let mut cache_bytes = 0usize;
    for path in fs.paths() {
        if path == requested_path || !path.starts_with(CACHE) || !path.ends_with(".deb") { continue; }
        if packages.len() >= 64 { return Err(String::from("local deb cache has more than 63 candidates")); }
        if let Some(bytes) = fs.read(&path) {
            cache_bytes = cache_bytes.checked_add(bytes.len()).ok_or_else(|| String::from("local deb cache size overflow"))?;
            if cache_bytes > 4 * 1024 * 1024 { return Err(String::from("local deb cache exceeds 4 MiB resolver limit")); }
            packages.push((path, bytes.to_vec()));
        }
    }
    let order = crate::pkg::resolve_order(&packages, 0, &installed)?;

    const MAX_STAGED_PAYLOAD: usize = 4 * 1024 * 1024;
    let mut staged: Vec<(String, Vec<u8>)> = Vec::new();
    let mut staged_bytes = 0usize;
    let mut status_add = Vec::new();
    let mut infos = Vec::new();
    for &index in &order {
        let (source, bytes) = &packages[index];
        let info = crate::pkg::inspect(bytes)?;
        let name = info.control.as_ref().map(|c| c.package.clone()).unwrap_or_else(|| pkg_stem(source));
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-')) {
            return Err(format!("invalid package name {:?}", name));
        }
        let prefix = format!("/apps/{}", name);
        let mut package_files = Vec::new();
        let extracted = crate::pkg::extract(bytes, &mut |relative, data| {
            package_files.push((format!("{}/{}", prefix, relative), data.to_vec()));
        })?;
        let package_bytes = package_files.iter().try_fold(0usize, |total, (_, data)| {
            total.checked_add(data.len()).ok_or_else(|| String::from("package payload size overflow"))
        })?;
        staged_bytes = staged_bytes.checked_add(package_bytes)
            .ok_or_else(|| String::from("staged payload size overflow"))?;
        if staged_bytes > MAX_STAGED_PAYLOAD {
            return Err(String::from("resolved package payloads exceed 4 MiB install limit"));
        }
        if let Some(control) = extracted.control.clone() { status_add.push(control); }
        infos.push((info, prefix));
        staged.extend(package_files);
    }

    for (i, (dest, _)) in staged.iter().enumerate() {
        if fs.read(dest).is_some() { return Err(format!("install would overwrite existing file {}", dest)); }
        if staged[..i].iter().any(|(earlier, _)| earlier == dest) {
            return Err(format!("multiple packages provide {}", dest));
        }
    }
    for (info, prefix) in &infos { print_pkg_info(info, Some(prefix)); }

    let mut status_text = String::from_utf8_lossy(&status_bytes).into_owned();
    if !status_text.is_empty() && !status_text.ends_with("\n\n") {
        while status_text.ends_with('\n') { status_text.pop(); }
        status_text.push_str("\n\n");
    }
    for control in &status_add { status_text.push_str(&crate::pkg::status_record(control)); }
    for (dest, data) in &staged { fs.put(dest, data); }
    if !status_add.is_empty() { fs.put(STATUS, status_text.as_bytes()); }
    Ok((order.len(), staged.len()))
}


// ---------------------------------------------------------------------
// Milestone 30: App Store (catalog + install/remove) and signed system
// updates (apply + single-step rollback).

const UPDATE_DIR: &str = "/var/cache/parsa/updates/";
const UPDATE_STATE: &str = "/var/lib/parsa/update/state";
const RELEASE_PATH: &str = "/etc/parsaos-release";

fn installed_packages(fs: &crate::ramfs::Ramfs) -> Vec<crate::pkg::Control> {
    let status = fs.read("/var/lib/dpkg/status").unwrap_or(&[]);
    crate::pkg::parse_status(status).unwrap_or_default()
}

fn apps_dir_has(fs: &crate::ramfs::Ramfs, name: &str) -> bool {
    let prefix = format!("/apps/{}/", name);
    fs.paths().iter().any(|p| p.starts_with(&prefix))
}

fn store_is_installed_fs(fs: &crate::ramfs::Ramfs, name: &str) -> bool {
    installed_packages(fs).iter().any(|c| c.package == name) || apps_dir_has(fs, name)
}

/// Public probe used by the App Store window.
pub(crate) fn store_is_installed(name: &str) -> bool {
    store_is_installed_fs(crate::ramfs::ramfs(), name)
}

const REMOTE_CATALOG: &str = "/etc/store/catalog-remote.tsv";

/// Catalog entries: the built-in catalog merged with a synced remote
/// catalog (remote entries override built-in entries with the same name).
pub(crate) fn store_entries() -> Vec<crate::store::Entry> {
    let mut entries = crate::store::catalog();
    let fs = crate::ramfs::ramfs();
    if let Some(text) = fs.read_string(REMOTE_CATALOG) {
        if let Ok(remote) = crate::store::parse_catalog(&text) {
            for e in remote {
                if let Some(pos) = entries.iter().position(|x| x.name == e.name) {
                    entries[pos] = e;
                } else {
                    entries.push(e);
                }
            }
        }
    }
    entries
}

fn dependency_names(field: &str) -> Vec<String> {
    field
        .split(|c: char| {
            !(c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '+' | '.' | '-'))
        })
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .collect()
}

/// Install a catalog app (and its dependencies from the local cache).
pub(crate) fn store_install_app(
    fs: &mut crate::ramfs::Ramfs,
    name: &str,
) -> Result<String, String> {
    let entries = store_entries();
    let entry = crate::store::find(&entries, name)
        .ok_or_else(|| format!("no such app: {}", name))?;
    if store_is_installed_fs(fs, name) {
        return Err(format!("{} {} is already installed", entry.name, entry.version));
    }
    let package_path = if entry.package.starts_with("http://") {
        let dest = format!("/var/cache/parsa/debs/{}.deb", entry.name);
        match crate::net::http_get(&entry.package, 8000) {
            Ok((_, resp)) => {
                if resp.status != 200 {
                    return Err(format!(
                        "download failed: HTTP {} {} for {}",
                        resp.status, resp.reason, entry.package
                    ));
                }
                kprintln!(
                    "[store] downloaded {} ({} bytes) -> {}",
                    entry.package,
                    resp.body.len(),
                    dest
                );
                fs.put(&dest, &resp.body);
                dest
            }
            Err(e) => return Err(format!("download failed: {}: {}", entry.package, e)),
        }
    } else if entry.package.starts_with("https://") {
        return Err(String::from("https:// package URLs are not supported (no TLS yet)"));
    } else {
        entry.package.clone()
    };
    let (packages, files) = install_from_cache(fs, &package_path)?;
    let msg = format!(
        "[store] installed {} {} ({} packages, {} files)",
        entry.name, entry.version, packages, files
    );
    kprintln!("{}", msg);
    Ok(msg)
}

/// Remove an installed app: its /apps/<name>/ files and status record,
/// refusing when another installed package still depends on it.
pub(crate) fn store_remove_app(
    fs: &mut crate::ramfs::Ramfs,
    name: &str,
) -> Result<String, String> {
    let installed = installed_packages(fs);
    let in_status = installed.iter().any(|c| c.package == name);
    let prefix = format!("/apps/{}/", name);
    let files: Vec<String> = fs
        .paths()
        .into_iter()
        .filter(|p| p.starts_with(&prefix))
        .collect();
    if !in_status && files.is_empty() {
        return Err(format!("{} is not installed", name));
    }
    for other in &installed {
        if other.package == name {
            continue;
        }
        let needed = dependency_names(&other.depends).iter().any(|d| d == name)
            || dependency_names(&other.pre_depends).iter().any(|d| d == name);
        if needed {
            return Err(format!("{} is required by {}", name, other.package));
        }
    }
    for p in &files {
        fs.remove(p);
    }
    if in_status {
        let remaining: Vec<&crate::pkg::Control> = installed
            .iter()
            .filter(|c| c.package != name)
            .collect();
        if remaining.is_empty() {
            fs.remove("/var/lib/dpkg/status");
        } else {
            let mut text = String::new();
            for c in remaining {
                text.push_str(&crate::pkg::status_record(c));
            }
            fs.put("/var/lib/dpkg/status", text.as_bytes());
        }
    }
    let msg = format!("[store] removed {} ({} files)", name, files.len());
    kprintln!("{}", msg);
    Ok(msg)
}

/// Toggle install/remove from the GUI store window.
pub(crate) fn store_toggle(name: &str) -> Result<String, String> {
    let fs = crate::ramfs::ramfs();
    if store_is_installed_fs(fs, name) {
        store_remove_app(fs, name)
    } else {
        store_install_app(fs, name)
    }
}

fn store_command(fs: &mut crate::ramfs::Ramfs, rest: &str) {
    let rest = rest.trim();
    let (sub, arg) = match rest.split_once(char::is_whitespace) {
        Some((a, b)) => (a, b.trim()),
        None => (rest, ""),
    };
    if sub == "sync" {
        if arg.is_empty() {
            shell_out("usage: store sync <http://catalog-url>");
            return;
        }
        kprintln!("[store] syncing catalog from {}", arg);
        match crate::net::http_get(arg, 8000) {
            Ok((_, resp)) => {
                if resp.status != 200 {
                    shell_out(&format!(
                        "[store] sync failed: HTTP {} {}",
                        resp.status, resp.reason
                    ));
                    return;
                }
                let text = String::from_utf8_lossy(&resp.body).into_owned();
                match crate::store::parse_catalog(&text) {
                    Ok(remote) => {
                        fs.put(REMOTE_CATALOG, &resp.body);
                        let msg = format!(
                            "[store] synced {} remote app(s) from {} into {}",
                            remote.len(), arg, REMOTE_CATALOG
                        );
                        kprintln!("{}", msg);
                        shell_out(&msg);
                    }
                    Err(e) => shell_out(&format!("[store] sync failed: bad catalog: {}", e)),
                }
            }
            Err(e) => shell_out(&format!("[store] sync failed: {}: {}", arg, e)),
        }
        return;
    }
    let entries = store_entries();
    match sub {
        "" | "list" => {
            let mut count = 0usize;
            for e in &entries {
                let is = store_is_installed_fs(fs, &e.name);
                if is {
                    count += 1;
                }
                shell_out(&crate::store::line(e, is));
            }
            shell_out(&format!("[store] {} apps, {} installed", entries.len(), count));
        }
        "search" => {
            if arg.is_empty() {
                shell_out("usage: store search <term>");
                return;
            }
            let hits = crate::store::search(&entries, arg);
            if hits.is_empty() {
                shell_out(&format!("[store] no apps match '{}'", arg));
                return;
            }
            for e in &hits {
                let is = store_is_installed_fs(fs, &e.name);
                shell_out(&crate::store::line(e, is));
            }
            shell_out(&format!("[store] {} match(es) for '{}'", hits.len(), arg));
        }
        "info" => {
            if arg.is_empty() {
                shell_out("usage: store info <name>");
                return;
            }
            match crate::store::find(&entries, arg) {
                Some(e) => {
                    let is = store_is_installed_fs(fs, &e.name);
                    for l in crate::store::info_lines(e, is) {
                        shell_out(&l);
                    }
                }
                None => shell_out(&format!("[store] no such app: {}", arg)),
            }
        }
        "install" => {
            if arg.is_empty() {
                shell_out("usage: store install <name>");
                return;
            }
            match store_install_app(fs, arg) {
                Ok(msg) => shell_out(&msg),
                Err(e) => shell_out(&format!("[store] {}", e)),
            }
        }
        "remove" => {
            if arg.is_empty() {
                shell_out("usage: store remove <name>");
                return;
            }
            match store_remove_app(fs, arg) {
                Ok(msg) => shell_out(&msg),
                Err(e) => shell_out(&format!("[store] {}", e)),
            }
        }
        "open" | "gui" => {
            if crate::gui::open_store() {
                shell_out("[store] opened App Store window");
            } else {
                shell_out("[store] GUI not available");
            }
        }
        _ => shell_out("usage: store [list|search <term>|info <name>|install <name>|remove <name>|open|sync <url>]"),
    }
}

fn current_version(fs: &crate::ramfs::Ramfs) -> String {
    fs.read_string(RELEASE_PATH)
        .and_then(|t| crate::update::parse_release(&t))
        .unwrap_or_else(|| String::from("unknown"))
}

fn update_bundles(fs: &crate::ramfs::Ramfs) -> Vec<String> {
    let mut paths: Vec<String> = fs
        .paths()
        .into_iter()
        .filter(|p| p.starts_with(UPDATE_DIR) && p.ends_with(".pupd"))
        .collect();
    paths.sort();
    paths
}

fn update_check(fs: &crate::ramfs::Ramfs) {
    let cur = current_version(fs);
    let paths = update_bundles(fs);
    if paths.is_empty() {
        shell_out("[update] no update bundles in /var/cache/parsa/updates/");
        return;
    }
    let mut available = 0usize;
    for p in &paths {
        let name = p.rsplit('/').next().unwrap_or(p);
        let Some(bytes) = fs.read(p) else { continue };
        match crate::update::verify(bytes) {
            Ok(u) => {
                if crate::update::version_gt(&u.version, &cur) {
                    available += 1;
                    shell_out(&format!(
                        "[update] available: {} (version {}, {} files) - {}",
                        name, u.version, u.records.len(), u.release
                    ));
                } else {
                    shell_out(&format!(
                        "[update] {}: version {} is not newer than {} (already applied)",
                        name, u.version, cur
                    ));
                }
            }
            Err(e) => shell_out(&format!("[update] rejected {}: {}", name, e)),
        }
    }
    shell_out(&format!(
        "[update] {} bundle(s), {} available for {}",
        paths.len(), available, cur
    ));
}

fn update_status(fs: &crate::ramfs::Ramfs) {
    let cur = current_version(fs);
    shell_out(&format!("[update] system version {} ({})", cur, RELEASE_PATH));
    match fs.read_string(UPDATE_STATE) {
        Some(text) => match crate::update::parse_state_step(&text) {
            Ok((step, prev, entries)) => {
                let backed_up = entries.iter().filter(|e| e.existed).count();
                shell_out(&format!(
                    "[update] active update from {} (rollback available: {} files, {} backed up)",
                    prev, entries.len(), backed_up
                ));
                shell_out(&format!("[update] rollback stack depth: {}", step));
            }
            Err(e) => shell_out(&format!("[update] state unreadable: {}", e)),
        },
        None => shell_out("[update] no active update (rollback unavailable)"),
    }
    for p in update_bundles(fs) {
        shell_out(&format!("[update] bundle: {}", p));
    }
}

fn update_apply(fs: &mut crate::ramfs::Ramfs, arg: &str) -> Result<(), String> {
    if arg.is_empty() {
        return Err(String::from("usage: update apply <file.pupd>"));
    }
    let path = crate::ramfs::normalize(arg);
    let bytes = fs
        .read(&path)
        .ok_or_else(|| format!("no such update bundle: {}", path))?
        .to_vec();
    let u = crate::update::verify(&bytes).map_err(|e| format!("{}: {}", path, e))?;
    let next_step = match fs.read_string(UPDATE_STATE) {
        Some(text) => match crate::update::parse_state_step(&text) {
            Ok((step, _, _)) => step + 1,
            Err(e) => return Err(format!("existing update state: {}", e)),
        },
        None => 1,
    };
    if next_step > 16 {
        return Err(String::from("update rollback stack is full (16 steps); roll back first"));
    }
    let cur = current_version(fs);
    if !crate::update::version_gt(&u.version, &cur) {
        return Err(format!(
            "version {} is not newer than installed {}",
            u.version, cur
        ));
    }
    let mut entries: Vec<crate::update::StateEntry> = Vec::new();
    for (i, r) in u.records.iter().enumerate() {
        let old = fs.read(&r.path).map(|b| b.to_vec());
        let existed = old.is_some();
        if let Some(data) = old {
            fs.put(&crate::update::backup_path_for(next_step, i), &data);
        }
        entries.push(crate::update::StateEntry {
            path: r.path.clone(),
            existed,
        });
    }
    let has_release = u.records.iter().any(|r| r.path == RELEASE_PATH);
    if !has_release {
        let idx = u.records.len();
        let old = fs.read(RELEASE_PATH).map(|b| b.to_vec());
        let existed = old.is_some();
        if let Some(data) = old {
            fs.put(&crate::update::backup_path_for(next_step, idx), &data);
        }
        entries.push(crate::update::StateEntry {
            path: String::from(RELEASE_PATH),
            existed,
        });
    }
    let mut updated = 0usize;
    let mut added = 0usize;
    let mut removed = 0usize;
    for (i, r) in u.records.iter().enumerate() {
        match &r.action {
            crate::update::Action::Write(data) => {
                fs.put(&r.path, data);
                if entries[i].existed {
                    updated += 1;
                } else {
                    added += 1;
                }
            }
            crate::update::Action::Delete => {
                if fs.remove(&r.path) {
                    removed += 1;
                }
            }
        }
    }
    if !has_release {
        fs.put(RELEASE_PATH, crate::update::release_file(&u.version).as_bytes());
    }
    let state_text = crate::update::format_state_step(next_step, &cur, &entries);
    fs.put(UPDATE_STATE, state_text.as_bytes());
    fs.put(&format!("{}.{}", UPDATE_STATE, next_step), state_text.as_bytes());
    let name = path.rsplit('/').next().unwrap_or(&path);
    shell_out(&format!(
        "[update] verified {} (version {}, {} records) - {}",
        name, u.version, u.records.len(), u.release
    ));
    shell_out(&format!(
        "[update] applied: {} updated, {} added, {} removed",
        updated, added, removed
    ));
    shell_out(&format!("[update] system version {} -> {}", cur, u.version));
    shell_out(&format!("[update] rollback stack depth: {}", next_step));
    Ok(())
}

fn update_rollback(fs: &mut crate::ramfs::Ramfs) -> Result<(), String> {
    let state_text = fs
        .read_string(UPDATE_STATE)
        .ok_or_else(|| String::from("no active update to roll back"))?;
    let (step, prev, entries) =
        crate::update::parse_state_step(&state_text).map_err(|e| format!("state: {}", e))?;
    let cur = current_version(fs);
    let prev_state = if step > 1 {
        fs.read_string(&format!("{}.{}", UPDATE_STATE, step - 1))
    } else {
        None
    };
    let mut restored = 0usize;
    for (i, e) in entries.iter().enumerate().rev() {
        if e.existed {
            let backup = crate::update::backup_path_for(step, i);
            let data = fs
                .read(&backup)
                .ok_or_else(|| format!("missing backup file {}", backup))?
                .to_vec();
            fs.put(&e.path, &data);
            fs.remove(&backup);
            restored += 1;
        } else {
            fs.remove(&e.path);
        }
    }
    fs.put(RELEASE_PATH, crate::update::release_file(&prev).as_bytes());
    fs.remove(UPDATE_STATE);
    fs.remove(&format!("{}.{}", UPDATE_STATE, step));
    if let Some(prev_text) = prev_state {
        fs.put(UPDATE_STATE, prev_text.as_bytes());
        shell_out(&format!("[update] rollback stack depth: {}", step - 1));
    } else {
        shell_out("[update] no active update (rollback unavailable)");
    }
    shell_out(&format!(
        "[update] rolled back {} -> {} ({} files restored)",
        cur, prev, restored
    ));
    Ok(())
}

fn update_command(fs: &mut crate::ramfs::Ramfs, rest: &str) {
    let rest = rest.trim();
    let (sub, arg) = match rest.split_once(char::is_whitespace) {
        Some((a, b)) => (a, b.trim()),
        None => (rest, ""),
    };
    match sub {
        "" => {
            update_status(fs);
            update_check(fs);
        }
        "check" => update_check(fs),
        "status" => update_status(fs),
        "apply" => {
            if let Err(e) = update_apply(fs, arg) {
                shell_out(&format!("[update] apply failed: {}", e));
            }
        }
        "rollback" => {
            if let Err(e) = update_rollback(fs) {
                shell_out(&format!("[update] rollback failed: {}", e));
            }
        }
        _ => shell_out("usage: update [check|status|apply <file>|rollback]"),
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

/// `run <file> [args...]` / `parsa <file>`: load a program from
/// ramfs and execute it. PBC1 bytecode (by magic, whatever the
/// name) runs on the VM; a Linux ELF (m18) runs as an EL0 process
/// under the Linux compatibility profile with the extra words as
/// argv[1..]. ParsaLang source cannot be compiled in-kernel yet:
/// the host `parsac` compiler in lang/ is a ~140 KB std-based
/// crate (lexer/parser/codegen), not a clean no_std port, so say
/// so honestly instead of pretending. Other formats get a pointer
/// to `file` for the compat profile that would handle them.
fn run_file(fs: &crate::ramfs::Ramfs, rest: &str) {
    let mut words = rest.split_whitespace();
    let path = words.next().unwrap_or("");
    let args: Vec<String> = words.map(|w| w.to_string()).collect();
    let shown = crate::ramfs::normalize(path);
    let Some(bytes) = fs.read(path) else {
        shell_out(&format!("run: no such file: {}", path));
        return;
    };
    // Copy out of ramfs: execution output goes through
    // shell_out/gui while we hold no fs borrow.
    let bytes = bytes.to_vec();
    let d = filetype::detect(&shown, &bytes);
    match d.kind {
        filetype::Kind::Pbc => run_pbc(&shown, &bytes),
        filetype::Kind::Elf => run_elf(&shown, &bytes, &args),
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

/// Run a Linux ELF under the compatibility profile (m18): spawn it
/// as an EL0 process, then wait — the shell batch normally runs
/// with IRQs masked, so the wait loop deliberately unmasks and
/// yields, letting the timer schedule the ELF (and the desktop)
/// while we drain its output lines into the terminal scrollback.
/// Raw output also went to serial at write() time. 15 s timeout:
/// a hung program is killed, never wedges the shell.
fn run_elf(path: &str, bytes: &[u8], args: &[String]) {
    match crate::elf::spawn(bytes, path, args) {
        Ok((pid, info)) => {
            shell_out(&format!("Linux profile: {} ({} bytes, pid {})", path, bytes.len(), pid));
            shell_out(&format!("  {}", info));
        }
        Err(e) => {
            shell_out(&format!("run: {}: {}", path, e));
            kprintln!("[linux] {} failed to load: {}", path, e);
            return;
        }
    }
    let deadline = SCHED_TICKS.load(Ordering::Relaxed) + 15 * TIMER_HZ;
    let (code, killed) = loop {
        // IRQs masked here (shell batch protocol): safe to drain
        // output into scrollback and check the done flag.
        for line in crate::elf::take_output_lines(false) {
            shell_out(&format!("  {}", line));
        }
        if let Some(done) = crate::elf::is_done() {
            break done;
        }
        if SCHED_TICKS.load(Ordering::Relaxed) >= deadline {
            shell_out("run: timeout after 15s, killing Linux process");
            crate::elf::kill();
            break crate::elf::is_done().unwrap_or((137, true));
        }
        // Unmask + yield so the ELF process (and everything else)
        // gets scheduled; wfi parks us until the next tick/key.
        unsafe { arch_asm::irq_unmask() };
        sched_yield();
        arch_asm::wfi();
        unsafe { arch_asm::irq_mask_save() };
    };
    for line in crate::elf::take_output_lines(true) {
        shell_out(&format!("  {}", line));
    }
    if killed {
        shell_out(&format!("[killed: exit code {}]", code));
        kprintln!("[linux] {} killed (exit code {})", path, code);
    } else {
        shell_out(&format!("[exit code {}]", code));
        kprintln!("[linux] {} exited with code {}", path, code);
    }
    crate::elf::reap();
}

/// Milestone 28: `ifconfig` / `ip` — network configuration summary.
fn ifconfig_command() {
    if !crate::net::ready() {
        shell_out("[net] no network device (run QEMU with -netdev user,id=n0 -device virtio-net-device,netdev=n0)");
        return;
    }
    shell_out(&format!("[net] device {}", crate::net::device_string()));
    shell_out(&format!("[net] ip {}", crate::net::ip_string()));
    shell_out(&format!("[net] gateway {}", crate::net::gateway_string()));
    shell_out(&format!("[net] dns {}", crate::net::dns_string()));
    shell_out(&format!("[net] mac {}", crate::net::mac_string()));
    let lease = crate::net::lease_secs();
    if lease > 0 {
        shell_out(&format!("[net] lease {}s (DHCP)", lease));
    }
    shell_out(&format!(
        "[net] frames rx={} tx={}",
        crate::net::rx_packets(),
        crate::net::tx_packets()
    ));
}

/// Milestone 28 follow-up: DHCPv4 lease acquisition.
fn dhcp_command() {
    if !crate::net::ready() {
        shell_out("[net] no network device (run QEMU with -netdev user,id=n0 -device virtio-net-device,netdev=n0)");
        return;
    }
    match crate::net::dhcp(5000) {
        Ok(l) => {
            let ip = crate::net::ip_to_string(l.ip);
            let gw = crate::net::ip_to_string(l.gateway);
            let dns = crate::net::ip_to_string(l.dns);
            kprintln!(
                "[net] DHCP lease {}/{} gateway {} dns {} ({}s)",
                ip, l.prefix, gw, dns, l.lease_secs
            );
            shell_out(&format!(
                "[net] DHCP lease {}/{} gateway {} dns {} ({}s)",
                ip, l.prefix, gw, dns, l.lease_secs
            ));
        }
        Err(e) => {
            kprintln!("[net] DHCP failed: {}", e);
            shell_out(&format!("dhcp: {}", e));
        }
    }
}

/// Milestone 28 follow-up: active TCP connection table summary.
fn netstat_command() {
    if !crate::net::ready() {
        shell_out("[net] no network device");
        return;
    }
    shell_out(&format!(
        "[net] tcp connections: {} active (table supports multiple simultaneous sockets)",
        crate::net::tcp_connections()
    ));
}

/// Milestone 28: `ping <ip|host>` — three ICMP echoes.
fn ping_command(rest: &str) {
    let target = rest.split_whitespace().next().unwrap_or("");
    if target.is_empty() {
        shell_out("usage: ping <ip|host>");
        return;
    }
    let ip = match crate::net::resolve(target, 3000) {
        Ok(ip) => ip,
        Err(e) => {
            shell_out(&format!("ping: {}: {}", target, e));
            return;
        }
    };
    let ip_s = crate::net::ip_to_string(ip);
    shell_out(&format!("PING {} ({}): 3 echoes", target, ip_s));
    let mut ok = 0u32;
    for seq in 1..=3u16 {
        match crate::net::ping(ip, 1500) {
            Ok(ms) => {
                ok += 1;
                shell_out(&format!(
                    "[net] ping {}: reply seq={} time={}ms",
                    ip_s, seq, ms
                ));
            }
            Err(e) => {
                shell_out(&format!("[net] ping {}: seq={} {}", ip_s, seq, e));
                break;
            }
        }
    }
    if ok > 0 {
        shell_out(&format!("[net] ping {}: {}/3 replies", ip_s, ok));
    }
}

/// Milestone 28: `wget <url> [out]` — HTTP GET into ramfs.
fn wget_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    let url = parts.next().unwrap_or("");
    if url.is_empty() {
        shell_out("usage: wget <http-url> [out-file]");
        return;
    }
    let out = parts.next().unwrap_or("/downloads/index.html");
    let path = match crate::ramfs::validate(out) {
        Ok(p) => p,
        Err(e) => {
            shell_out(&format!("wget: {}: {}", out, e));
            return;
        }
    };
    kprintln!("[net] GET {}", url);
    match crate::net::http_get(url, 8000) {
        Ok((u, resp)) => {
            let bytes = resp.body.len();
            kprintln!(
                "[net] {} -> HTTP {} {} ({} bytes) from {}:{}",
                url,
                resp.status,
                resp.reason,
                bytes,
                u.host,
                u.port
            );
            shell_out(&format!(
                "[net] GET {} -> HTTP {} {} ({} bytes)",
                url, resp.status, resp.reason, bytes
            ));
            if resp.status != 200 {
                shell_out(&format!("wget: HTTP status {}", resp.status));
                return;
            }
            crate::ramfs::ramfs().put(&path, &resp.body);
            shell_out(&format!("saved {} ({} bytes)", path, bytes));
        }
        Err(e) => {
            kprintln!("[net] GET {} failed: {}", url, e);
            shell_out(&format!("wget: {}: {}", url, e));
        }
    }
}

/// Milestone 28: `browse <url>` — fetch HTML, lay it out, open the
/// browser window.
fn browse_command(rest: &str) {
    let url = rest.split_whitespace().next().unwrap_or("");
    if url.is_empty() {
        shell_out("usage: browse <http-url>");
        return;
    }
    kprintln!("[browser] loading {}", url);
    match crate::net::http_get(url, 8000) {
        Ok((u, resp)) => {
            if resp.status != 200 {
                kprintln!("[browser] {} -> HTTP {}", url, resp.status);
                shell_out(&format!(
                    "[browser] error: HTTP {} {}",
                    resp.status, resp.reason
                ));
                return;
            }
            let html = String::from_utf8_lossy(&resp.body).into_owned();
            let (title, blocks) = crate::browser::parse_html(&html);
            let lines = crate::browser::layout(
                &blocks,
                crate::gui::browser_text_width(),
                &crate::gui::measure_styled,
            );
            let title = if title.is_empty() {
                blocks
                    .iter()
                    .find(|b| b.style == crate::browser::Style::H1)
                    .map(|b| b.text.clone())
                    .unwrap_or_else(|| u.host.clone())
            } else {
                title
            };
            let total = lines.len();
            kprintln!(
                "[browser] GET {} -> HTTP {} ({} bytes, {} blocks, {} lines)",
                url,
                resp.status,
                resp.body.len(),
                blocks.len(),
                total
            );
            kprintln!("[browser] title: {} | url: {}", title, url);
            crate::browser::set_page(url, &title, lines);
            if crate::gui::open_browser(url) {
                shell_out(&format!(
                    "[browser] {} - {} lines, {} bytes",
                    title,
                    total,
                    resp.body.len()
                ));
            } else {
                shell_out(&format!("[browser] {} - {} lines (no gui)", title, total));
            }
        }
        Err(e) => {
            kprintln!("[browser] error: {}: {}", url, e);
            shell_out(&format!("[browser] error: {}", e));
        }
    }
}

/// Milestone 28: `scroll <n>` — scroll the browser page.
fn scroll_command(rest: &str) {
    let arg = rest.trim();
    if arg.is_empty() {
        shell_out("usage: scroll <lines> (negative scrolls up)");
        return;
    }
    let Ok(n) = arg.parse::<i32>() else {
        shell_out("scroll: number expected");
        return;
    };
    match crate::browser::scroll_by(n) {
        Some((pos, total)) => {
            shell_out(&format!("[browser] scroll {}/{}", pos, total));
            crate::gui::mark_dirty();
        }
        None => shell_out("[browser] no page loaded"),
    }
}

/// Milestone 29: `beep [freq] [ms]` — play a sine tone through virtio-snd.
fn beep_command(rest: &str) {
    let mut parts = rest.split_whitespace();
    let freq: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(440);
    let ms: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(500);
    if freq < 20 || freq > 12000 {
        shell_out("beep: frequency must be 20..12000 Hz");
        return;
    }
    if ms == 0 || ms > 5000 {
        shell_out("beep: duration must be 1..5000 ms");
        return;
    }
    kprintln!("[sound] beep {} Hz {} ms", freq, ms);
    match crate::sound::play_tone(freq, ms) {
        Ok(st) => {
            let line = format!(
                "[sound] played {} frames ({} bytes, {} Hz, stereo S16 44100 Hz, {} chunks, {} ms)",
                st.frames, st.bytes, st.freq_hz, st.chunks, st.duration_ms
            );
            kprintln!("{}", line);
            shell_out(&line);
        }
        Err(e) => {
            kprintln!("[sound] beep failed: {}", e);
            shell_out(&format!("beep: {}", e));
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
