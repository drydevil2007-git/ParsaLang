//! Heap-backed in-memory filesystem (ramfs) for ParsaOS.
//!
//! Milestone 11 introduced this as a `BTreeMap<String, String>`
//! inside `shell.rs`; milestone 13/14 (integrated from the PR stack)
//! split it into this module with byte contents, so the GUI viewer,
//! the shell and the ParsaFS snapshot layer in `blk.rs` share one
//! filesystem. The single global instance lives here; after boot
//! only the shell task mutates it (with IRQs masked, like every
//! other shared structure), the GUI viewer only reads it while
//! rendering (also IRQs masked), so it needs no lock.
//!
//! A flat `BTreeMap<String, Vec<u8>>` with implicit directories: a path
//! like `/notes/fa.txt` exists on its own; `list_dir` derives the
//! immediate children (directories shown with a trailing `/`). File
//! contents are bytes so binary files (e.g. ParsaLang bytecode in M15)
//! can live beside Persian/English text.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub(crate) struct Ramfs {
    files: BTreeMap<String, Vec<u8>>,
}

impl Ramfs {
    pub(crate) fn new() -> Self {
        Ramfs { files: BTreeMap::new() }
    }

    pub(crate) fn len(&self) -> usize {
        self.files.len()
    }

    pub(crate) fn put(&mut self, path: &str, data: &[u8]) -> usize {
        let p = normalize(path);
        self.files.insert(p, data.to_vec());
        data.len()
    }

    pub(crate) fn read(&self, path: &str) -> Option<&[u8]> {
        self.files.get(&normalize(path)).map(|v| v.as_slice())
    }

    pub(crate) fn read_string(&self, path: &str) -> Option<String> {
        self.read(path).map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub(crate) fn remove(&mut self, path: &str) -> bool {
        self.files.remove(&normalize(path)).is_some()
    }

    /// Immediate children of `dir` ("" or "/" is the root), sorted,
    /// with a trailing `/` for implicit subdirectories.
    pub(crate) fn list_dir(&self, dir: &str) -> Vec<String> {
        let d = normalize(dir);
        let prefix = if d == "/" { String::from("/") } else { format!("{}/", d) };
        let mut entries: Vec<String> = Vec::new();
        for path in self.files.keys() {
            if !path.starts_with(&prefix) {
                continue;
            }
            let rest = &path[prefix.len()..];
            if rest.is_empty() {
                continue;
            }
            let name = match rest.find('/') {
                Some(i) => {
                    let mut s = String::from(&rest[..i]);
                    s.push('/');
                    s
                }
                None => String::from(rest),
            };
            if !entries.iter().any(|e| e == &name) {
                entries.push(name);
            }
        }
        entries.sort();
        entries
    }

    #[allow(dead_code)] // fs API for future apps
    pub(crate) fn paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    pub(crate) fn clear(&mut self) {
        self.files.clear();
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Vec<u8>)> {
        self.files.iter()
    }

    pub(crate) fn seed(&mut self) {
        self.clear();
        self.put(
            "/welcome.txt",
            "Welcome to ParsaOS!\nسلام، به پارسا خوش آمدید\nType 'help' to see shell commands.\n"
                .as_bytes(),
        );
        self.put(
            "/readme",
            "ParsaOS ramfs (memory-backed; 'sync' persists it to ParsaFS on virtio-blk).\nCommands: help ls cat write touch rm open windows sync parsa uname uptime clear\n"
                .as_bytes(),
        );
        self.put(
            "/notes/fa.txt",
            "پارسا‌اواس؛ سیستم‌عامل کوچک ما\nسلام دنیا! این یک فایل فارسی است.\nParsaOS M13 - 1280x720 GUI\nعدد ۱۲۳ و English mixed: OK\n"
                .as_bytes(),
        );
        self.put(
            "/notes/todo.txt",
            "- GUI window manager\n- virtio-blk storage\n- ParsaLang VM\n".as_bytes(),
        );
    }
}

/// Normalize a path: leading `/`, no `//`, no trailing `/` (except root).
pub(crate) fn normalize(path: &str) -> String {
    let mut out = String::from("/");
    for part in path.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        if out.len() > 1 {
            out.push('/');
        }
        out.push_str(part);
    }
    out
}

// ---------------------------------------------------------------------
// The one global ramfs + boot seeding / ParsaFS restore.

use crate::Uart;
use core::fmt::Write;

pub(crate) static mut RAMFS: Option<Ramfs> = None;

pub(crate) fn ramfs() -> &'static mut Ramfs {
    unsafe {
        let slot = &mut *(&raw mut RAMFS);
        slot.get_or_insert_with(Ramfs::new)
    }
}

/// Seed the filesystem, then replace it with the ParsaFS snapshot
/// from virtio-blk if a valid one exists (milestone 14). Called
/// from kernel_main after heap + blk init, before the GUI/shell.
pub(crate) fn ramfs_init(uart: &mut Uart) {
    let fs = ramfs();
    fs.seed();
    let _ = writeln!(
        uart,
        "  ramfs: {} files seeded (/welcome.txt /readme /notes/fa.txt /notes/todo.txt)",
        fs.len()
    );
    if crate::blk::ready() {
        match crate::blk::load_ramfs(fs) {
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
                    fs.len()
                );
            }
            Err(e) => {
                let _ = writeln!(
                    uart,
                    "  pfs: load error: {} (keeping seeded ramfs, {} files)",
                    e,
                    fs.len()
                );
            }
        }
    } else {
        let _ = writeln!(
            uart,
            "  pfs: no block device, using seeded ramfs ({} files)",
            fs.len()
        );
    }
}

/// Validate a path for creation: /name or /dir/name, name chars
/// [A-Za-z0-9._-] (milestone-11 rule, kept over the PR's
/// accept-anything `put` for shell-created files).
pub(crate) fn validate(path: &str) -> Result<String, &'static str> {
    let p = normalize(path);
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
