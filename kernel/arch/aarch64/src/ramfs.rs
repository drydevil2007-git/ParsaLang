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

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

pub(crate) struct Ramfs {
    files: BTreeMap<String, Vec<u8>>,
    dirs: BTreeSet<String>,
}

impl Ramfs {
    pub(crate) fn new() -> Self {
        Ramfs { files: BTreeMap::new(), dirs: BTreeSet::new() }
    }

    pub(crate) fn len(&self) -> usize {
        self.files.len()
    }

    pub(crate) fn put(&mut self, path: &str, data: &[u8]) -> usize {
        let p = normalize(path);
        self.insert_parents(&p);
        self.files.insert(p, data.to_vec());
        data.len()
    }

    fn insert_parents(&mut self, path: &str) {
        let mut cur = String::new();
        let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        for part in parts.iter().take(parts.len().saturating_sub(1)) {
            cur.push('/');
            cur.push_str(part);
            self.dirs.insert(cur.clone());
        }
    }

    pub(crate) fn is_dir(&self, path: &str) -> bool {
        let p = normalize(path);
        if p == "/" || self.dirs.contains(&p) {
            return true;
        }
        let prefix = format!("{}/", p);
        self.files.keys().any(|k| k.starts_with(&prefix))
    }

    pub(crate) fn mkdir(&mut self, path: &str) -> Result<(), &'static str> {
        let p = validate_any(path)?;
        if self.is_dir(&p) || self.files.contains_key(&p) {
            return Err("exists");
        }
        self.insert_parents(&format!("{}/x", p));
        self.dirs.insert(p);
        Ok(())
    }

    pub(crate) fn remove_dir(&mut self, path: &str) -> bool {
        let p = normalize(path);
        if p == "/" {
            return false;
        }
        let prefix = format!("{}/", p);
        if self.files.keys().any(|k| k.starts_with(&prefix)) {
            return false;
        }
        self.dirs.remove(&p)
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

    pub(crate) fn truncate(&mut self, path: &str, len: usize) -> bool {
        let p = normalize(path);
        match self.files.get_mut(&p) {
            Some(v) => {
                v.resize(len, 0);
                true
            }
            None => false,
        }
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
        for d in self.dirs.iter() {
            if !d.starts_with(&prefix) {
                continue;
            }
            let rest = &d[prefix.len()..];
            if rest.is_empty() {
                continue;
            }
            let name = match rest.find('/') {
                Some(i) => format!("{}/", &rest[..i]),
                None => format!("{}/", rest),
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
        self.dirs.clear();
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
            "ParsaOS ramfs (memory-backed; 'sync' persists it to ParsaFS on virtio-blk).\nCommands: help ls cat write touch rm open windows sync parsa run file uname uptime clear\nTry: run /hello.pbc   run /hello.elf   run /hello-dyn.elf   file /samples/app.exe\n"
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
        // Milestone 16 (part 2): the ParsaLang sample app as real
        // files — source text + compiled bytecode (same bytes the
        // embedded `parsa` demo runs) — so `run /hello.pbc` and
        // `file /hello.parsa` work on ramfs contents, not only on
        // the embedded copy.
        self.put(
            "/hello.parsa",
            include_str!("../../../../lang/examples/hello.parsa").as_bytes(),
        );
        self.put("/hello.pbc", crate::vm::HELLO_PBC);
        // Milestone 18: a real static aarch64 Linux ELF (PIE,
        // freestanding, raw syscalls), built from
        // apps/hello-linux/hello.c by tools/build_hello_elf.sh and
        // checked in as a binary. `run /hello.elf` loads it under
        // the Linux compatibility profile (elf.rs).
        self.put(
            "/hello.elf",
            include_bytes!("../../../../apps/hello-linux/hello.elf"),
        );
        // Writable-fs/pipe syscall fixture (apps/hello-linux/fs.c,
        // built by tools/build_hello_elf.sh): /fs.elf exercises
        // openat create/trunc/append, getdents64, mkdirat/unlinkat/
        // renameat, pipe2, dup/dup3, fcntl, ftruncate and nanosleep.
        self.put(
            "/fs.elf",
            include_bytes!("../../../../apps/hello-linux/fs.elf"),
        );
        // Real musl libc static-PIE fixture (apps/hello-linux/musl.c,
        // built by tools/build_musl_elf.sh with zig): /musl.elf runs
        // real stdio/malloc/file-I/O code through musl's startup.
        self.put(
            "/musl.elf",
            include_bytes!("../../../../apps/hello-linux/musl.elf"),
        );
        // Milestone 25: dynamically linked fixture chain
        // (tools/build_hello_dyn.sh): /hello-dyn.elf needs
        // libparsa.so (found in /lib), which needs
        // libparsa-base.so (found in /usr/lib) — transitive
        // DT_NEEDED resolved by the kernel dynamic linker.
        self.put(
            "/hello-dyn.elf",
            include_bytes!("../../../../apps/hello-dyn/hello-dyn.elf"),
        );
        self.put(
            "/lib/libparsa.so",
            include_bytes!("../../../../apps/hello-dyn/libparsa.so"),
        );
        self.put(
            "/usr/lib/libparsa-base.so",
            include_bytes!("../../../../apps/hello-dyn/libparsa-base.so"),
        );
        // Milestone 19: crafted sample packages (tools/
        // build_sample_packages.py). The tarball intentionally
        // contains a ../ traversal entry and a symlink; the
        // installer must refuse both (pkg.rs).
        self.put(
            "/hello-parsa.deb",
            include_bytes!("../../../../apps/packages/hello-parsa.deb"),
        );
        self.put(
            "/hello-tar.tar.gz",
            include_bytes!("../../../../apps/packages/hello-tar.tar.gz"),
        );
        // Milestone 23: XZ variants (control.tar.xz/data.tar.xz
        // .deb like real distro packages, and a .tar.xz), decoded
        // in-kernel by xz.rs.
        self.put(
            "/hello-parsa-xz.deb",
            include_bytes!("../../../../apps/packages/hello-parsa-xz.deb"),
        );
        self.put(
            "/hello-tar.tar.xz",
            include_bytes!("../../../../apps/packages/hello-tar.tar.xz"),
        );
        self.put(
            "/hello-parsa-zst.deb",
            include_bytes!("../../../../apps/packages/hello-parsa-zst.deb"),
        );
        self.put(
            "/hello-tar.tar.zst",
            include_bytes!("../../../../apps/packages/hello-tar.tar.zst"),
        );
        // Deliberately malformed frame for error-path coverage.
        self.put("/bad.tar.zst", &[0x28, 0xb5, 0x2f, 0xfd, 0x00]);
        // Milestone 27: signed software dongle licenses (tools/build_licenses.py)
        // and a SQL demo script for the native database engine.
        self.put(
            "/etc/parsa-dongle.lic",
            include_bytes!("../../../../apps/licenses/parsa-dongle.lic"),
        );
        self.put(
            "/etc/parsa-dongle-bad.lic",
            include_bytes!("../../../../apps/licenses/parsa-dongle-bad.lic"),
        );
        self.put(
            "/sql/demo.sql",
            "CREATE TABLE customers (id INTEGER, name TEXT, city TEXT);\nINSERT INTO customers VALUES (1, 'علی رضایی', 'تهران'), (2, 'Sara Ahmadi', 'Shiraz'), (3, 'مریم کریمی', 'تهران');\nSELECT id, name, city FROM customers ORDER BY id;\nSELECT name FROM customers WHERE city = 'تهران';\n".as_bytes(),
        );
        // Resolver fixture: dependencies install only from this explicit local cache.
        self.put(
            "/var/cache/parsa/debs/parsa-runtime_1.0_all.deb",
            include_bytes!("../../../../apps/packages/parsa-runtime_1.0_all.deb"),
        );
        // Milestone 30: system release version, the App Store catalog
        // (apps/store/catalog.tsv) and signed update bundles
        // (tools/build_updates.py: valid 0.23, tampered payload,
        // bad signature).
        self.put("/etc/parsaos-release", b"name=ParsaOS
version=0.22
");
        self.put(
            "/etc/store/catalog.tsv",
            include_bytes!("../../../../apps/store/catalog.tsv"),
        );
        self.put(
            "/var/cache/parsa/updates/parsaos-0.23.pupd",
            include_bytes!("../../../../apps/updates/parsaos-0.23.pupd"),
        );
        self.put(
            "/var/cache/parsa/updates/parsaos-0.24.pupd",
            include_bytes!("../../../../apps/updates/parsaos-0.24.pupd"),
        );
        self.put(
            "/var/cache/parsa/updates/parsaos-0.24-tampered.pupd",
            include_bytes!("../../../../apps/updates/parsaos-0.24-tampered.pupd"),
        );
        self.put(
            "/var/cache/parsa/updates/parsaos-0.24-badsig.pupd",
            include_bytes!("../../../../apps/updates/parsaos-0.24-badsig.pupd"),
        );
        // Crafted header-only samples for `file` format detection
        // (filetype.rs). These are NOT runnable programs/packages:
        // just enough valid header structure for the magic-byte
        // detector to identify format + compat profile.
        self.put("/samples/app.elf", &sample_elf());
        self.put("/samples/app.exe", &sample_pe());
        self.put("/samples/app.deb", &sample_deb());
        self.put("/samples/app.tar.gz", &sample_gzip());
        self.put("/samples/app.tar", &sample_tar());
        self.put(
            "/samples/blob.bin",
            &[0x00, 0x01, 0x02, 0xde, 0xad, 0xbe, 0xef, 0x00, 0x42, 0x13, 0x37],
        );
    }
}

/// ELF64 little-endian aarch64 header (64 bytes, header only).
fn sample_elf() -> Vec<u8> {
    let mut b = alloc::vec![0u8; 64];
    b[0..4].copy_from_slice(b"\x7fELF");
    b[4] = 2; // ELFCLASS64
    b[5] = 1; // little-endian
    b[6] = 1; // EI_VERSION
    b[16..18].copy_from_slice(&2u16.to_le_bytes()); // ET_EXEC
    b[18..20].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    b[20..24].copy_from_slice(&1u32.to_le_bytes()); // e_version
    b
}

/// PE32+ x86-64 console executable header (256 bytes, header only):
/// MZ stub, e_lfanew = 0x80, "PE\0\0", COFF header, PE32+ optional
/// header magic + console subsystem.
fn sample_pe() -> Vec<u8> {
    let mut b = alloc::vec![0u8; 256];
    b[0..2].copy_from_slice(b"MZ");
    b[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes()); // e_lfanew
    b[0x80..0x84].copy_from_slice(b"PE\0\0");
    b[0x84..0x86].copy_from_slice(&0x8664u16.to_le_bytes()); // x86-64
    b[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // 1 section
    b[0x94..0x96].copy_from_slice(&240u16.to_le_bytes()); // opt header size
    b[0x98..0x9a].copy_from_slice(&0x20bu16.to_le_bytes()); // PE32+
    b[0x98 + 68..0x98 + 70].copy_from_slice(&3u16.to_le_bytes()); // console
    b
}

/// Debian package header: ar archive whose first member is
/// `debian-binary` containing "2.0\n" (header only, no payload).
fn sample_deb() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"!<arch>\n");
    // 60-byte ar member header: name/mtime/uid/gid/mode/size/magic.
    b.extend_from_slice(b"debian-binary/  ");
    b.extend_from_slice(b"0           ");
    b.extend_from_slice(b"0     ");
    b.extend_from_slice(b"0     ");
    b.extend_from_slice(b"100644  ");
    b.extend_from_slice(b"4         ");
    b.extend_from_slice(b"`\n");
    b.extend_from_slice(b"2.0\n");
    b
}

/// Gzip header + zero trailer (18 bytes, header only sample).
fn sample_gzip() -> Vec<u8> {
    let mut b = alloc::vec![0x1f, 0x8b, 0x08, 0x00, 0, 0, 0, 0, 0x00, 0x03];
    b.extend_from_slice(&[0u8; 8]); // CRC32 + ISIZE (sample zeros)
    b
}

/// One 512-byte ustar header block for "hello.txt" (header only).
fn sample_tar() -> Vec<u8> {
    let mut b = alloc::vec![0u8; 512];
    b[0..9].copy_from_slice(b"hello.txt");
    b[257..263].copy_from_slice(b"ustar\0");
    b[263..265].copy_from_slice(b"00");
    b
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
        "  ramfs: {} files seeded (/welcome.txt /readme /notes/* /hello.parsa /hello.pbc /hello.elf /fs.elf /musl.elf /samples/*)",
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

/// Validate a path for Linux syscalls: any depth up to 8, same name
/// chars [A-Za-z0-9._-] and normalized form as `validate`.
pub(crate) fn validate_any(path: &str) -> Result<String, &'static str> {
    let p = normalize(path);
    if p == "/" {
        return Err("path must not be root");
    }
    let parts: Vec<&str> = p[1..].split('/').collect();
    if parts.len() > 8 || p.len() > 200 {
        return Err("path too deep");
    }
    if parts.iter().any(|c| c.is_empty()) {
        return Err("empty path component");
    }
    if !parts
        .iter()
        .all(|c| c.chars().all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')))
    {
        return Err("names use letters, digits, '.', '_', '-'");
    }
    Ok(p)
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
