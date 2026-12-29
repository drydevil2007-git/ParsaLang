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
                "  dongle [verify f] verify the signed license dongle",
                "  ifconfig         show network config (virtio-net)",
                "  ping <ip|host>   ICMP echo",
                "  wget <url> [out] HTTP GET into ramfs",
                "  browse <url>     fetch a page and open the browser",
                "  scroll <n>       scroll the browser page by n lines",
                "  sound            show the virtio-snd device",
                "  beep [freq] [ms] play a sine tone (default 440 Hz, 500 ms)",
                "  usb              show the xHCI USB keyboard",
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
        "ping" => ping_command(rest),
        "wget" => wget_command(rest),
        "browse" => browse_command(rest),
        "scroll" => scroll_command(rest),
        "sound" => shell_out(&format!("[sound] {}", crate::sound::summary())),
        "beep" => beep_command(rest),
        "usb" => shell_out(&format!("[usb] {}", crate::usb::summary())),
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
    shell_out("[print] PDF 1.4 with embedded 612x792 RGB page image (render-to-PDF)");
}

/// Milestone 27: verify the signed software dongle license.
fn dongle_command(fs: &crate::ramfs::Ramfs, rest: &str) {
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
    shell_out(&format!(
        "[net] frames rx={} tx={}",
        crate::net::rx_packets(),
        crate::net::tx_packets()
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
