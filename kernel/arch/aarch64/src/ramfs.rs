//! Heap-backed in-memory filesystem (ramfs) for ParsaOS.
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

pub struct Ramfs {
    files: BTreeMap<String, Vec<u8>>,
}

impl Ramfs {
    pub fn new() -> Self {
        Ramfs { files: BTreeMap::new() }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn put(&mut self, path: &str, data: &[u8]) -> usize {
        let p = normalize(path);
        self.files.insert(p, data.to_vec());
        data.len()
    }

    pub fn read(&self, path: &str) -> Option<&[u8]> {
        self.files.get(&normalize(path)).map(|v| v.as_slice())
    }

    pub fn read_string(&self, path: &str) -> Option<String> {
        self.read(path).map(|b| String::from_utf8_lossy(b).into_owned())
    }

    pub fn remove(&mut self, path: &str) -> bool {
        self.files.remove(&normalize(path)).is_some()
    }

    /// Immediate children of `dir` ("" or "/" is the root), sorted,
    /// with a trailing `/` for implicit subdirectories.
    pub fn list_dir(&self, dir: &str) -> Vec<String> {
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

    pub fn paths(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    pub fn clear(&mut self) {
        self.files.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &Vec<u8>)> {
        self.files.iter()
    }

    pub fn seed(&mut self) {
        self.clear();
        self.put(
            "/welcome.txt",
            "سلام، به پارسا خوش آمدید\nWelcome to ParsaOS!\n".as_bytes(),
        );
        self.put(
            "/readme",
            "ParsaOS ramfs (memory-backed).\nCommands: help ls cat write touch rm open uname uptime clear\n"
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
pub fn normalize(path: &str) -> String {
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
