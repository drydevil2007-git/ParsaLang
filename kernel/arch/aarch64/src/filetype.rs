//! Milestone 16 (part 2): file format detection by magic bytes.
//!
//! `detect` is a pure function over a path + byte slice (no kernel
//! state), so the shell `file` command is a thin wrapper and the
//! logic can be unit-tested on the host by copying this file.
//! Detection is header-only: it identifies what a file *claims* to
//! be and which compatibility profile would run/extract it, it does
//! not validate the whole payload (a truncated ELF still detects
//! as ELF). Profiles: native Parsa (PBC1 bytecode / ParsaLang
//! source), Linux (ELF), Windows (PE32+), legacy Win7 (PE32 /
//! 32-bit PE), archive-extract (deb/ar/gzip/tar), none (text/empty/
//! unknown).

use alloc::format;
use alloc::string::String;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Empty,
    Pbc,
    ParsaSource,
    Elf,
    Pe,
    Deb,
    Ar,
    Gzip,
    Xz,
    Zstd,
    Tar,
    Pdf,
    Text,
    Unknown,
}

pub(crate) struct Detection {
    pub(crate) kind: Kind,
    /// Human-readable format, e.g. "ELF 64-bit little-endian (aarch64)".
    pub(crate) format: String,
    /// Compatibility profile that would handle it.
    pub(crate) profile: &'static str,
}

fn det(kind: Kind, format: String, profile: &'static str) -> Detection {
    Detection { kind, format, profile }
}

fn u16le(b: &[u8], off: usize) -> Option<u16> {
    b.get(off..off + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32le(b: &[u8], off: usize) -> Option<u32> {
    b.get(off..off + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn elf_machine(m: u16) -> String {
    match m {
        3 => "i386".into(),
        40 => "ARM".into(),
        62 => "x86-64".into(),
        183 => "aarch64".into(),
        243 => "RISC-V".into(),
        other => format!("machine {}", other),
    }
}

fn detect_elf(b: &[u8]) -> Detection {
    let class = match b.get(4) {
        Some(1) => "32-bit",
        Some(2) => "64-bit",
        _ => "unknown class",
    };
    let (endian, be) = match b.get(5) {
        Some(1) => ("little-endian", false),
        Some(2) => ("big-endian", true),
        _ => ("unknown endian", false),
    };
    let machine = match b.get(18..20) {
        Some(s) if be => elf_machine(u16::from_be_bytes([s[0], s[1]])),
        Some(s) => elf_machine(u16::from_le_bytes([s[0], s[1]])),
        None => "truncated header".into(),
    };
    det(
        Kind::Elf,
        format!("ELF {} {} executable ({})", class, endian, machine),
        "Linux",
    )
}

fn pe_machine(m: u16) -> String {
    match m {
        0x014c => "i386".into(),
        0x8664 => "x86-64".into(),
        0xaa64 => "arm64".into(),
        0x01c0 => "ARM".into(),
        other => format!("machine {:#06x}", other),
    }
}

/// MZ header; a real PE has "PE\0\0" at the e_lfanew offset (0x3c).
/// An MZ without a parseable PE signature is a DOS executable.
fn detect_pe(b: &[u8]) -> Detection {
    let pe_off = u32le(b, 0x3c).map(|v| v as usize);
    let sig_ok = pe_off
        .and_then(|off| b.get(off..off + 4))
        .map(|s| s == b"PE\0\0")
        .unwrap_or(false);
    if !sig_ok {
        return det(
            Kind::Pe,
            "MZ DOS executable (no PE signature)".into(),
            "legacy Win7",
        );
    }
    let off = pe_off.unwrap();
    let machine = u16le(b, off + 4).unwrap_or(0);
    // Optional-header magic: 0x20b = PE32+ (64-bit), 0x10b = PE32.
    let opt = u16le(b, off + 24).unwrap_or(0);
    let (flavor, profile) = match opt {
        0x20b => ("PE32+", "Windows"),
        0x10b => ("PE32", "legacy Win7"),
        _ => ("PE (unknown optional header)", "Windows"),
    };
    // Subsystem lives at optional-header offset 68 in both flavors.
    let subsystem = match u16le(b, off + 24 + 68) {
        Some(2) => ", GUI subsystem",
        Some(3) => ", console subsystem",
        _ => "",
    };
    det(
        Kind::Pe,
        format!(
            "PE/COFF {} executable ({}{})",
            flavor,
            pe_machine(machine),
            subsystem
        ),
        profile,
    )
}

/// ar archive; a Debian package is an ar whose first member is
/// `debian-binary` (member header: 16-byte name, 60 bytes total).
fn detect_ar(b: &[u8]) -> Detection {
    let first = b.get(8..24).unwrap_or(&[]);
    let name = core::str::from_utf8(first).unwrap_or("").trim_end();
    if name == "debian-binary" || name == "debian-binary/" {
        det(
            Kind::Deb,
            "Debian package (.deb, ar archive)".into(),
            "archive-extract",
        )
    } else {
        det(Kind::Ar, "ar archive".into(), "archive-extract")
    }
}

/// UTF-8 text with no NUL / control bytes (tab, LF, CR allowed).
fn is_text(b: &[u8]) -> bool {
    core::str::from_utf8(b).is_ok()
        && b.iter()
            .all(|&c| c == b'\t' || c == b'\n' || c == b'\r' || c >= 0x20)
}

/// Detect the format of `bytes` (path used only for extension hints
/// where magic alone is ambiguous: .tar.gz, .parsa source).
pub(crate) fn detect(path: &str, b: &[u8]) -> Detection {
    if b.starts_with(b"%PDF-") {
        return det(Kind::Pdf, "PDF document (ParsaOS print output)".into(), "native Parsa");
    }
    if b.is_empty() {
        return det(Kind::Empty, "empty file".into(), "none");
    }
    if b.starts_with(b"PBC1") {
        let version = u16le(b, 4).unwrap_or(0);
        return det(
            Kind::Pbc,
            format!("ParsaLang bytecode (PBC1 v{})", version),
            "native Parsa",
        );
    }
    if b.starts_with(b"\x7fELF") {
        return detect_elf(b);
    }
    if b.starts_with(b"MZ") {
        return detect_pe(b);
    }
    if b.starts_with(b"!<arch>\n") {
        return detect_ar(b);
    }
    if b.starts_with(&[0x1f, 0x8b]) {
        let lower = path.to_ascii_lowercase();
        let what = if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
            "gzip-compressed tar archive (.tar.gz)"
        } else {
            "gzip compressed data"
        };
        return det(Kind::Gzip, what.into(), "archive-extract");
    }
    if b.starts_with(&[0xfd, 0x37, 0x7a, 0x58, 0x5a, 0x00]) {
        let lower = path.to_ascii_lowercase();
        let what = if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
            "xz-compressed tar archive (.tar.xz)"
        } else {
            "xz compressed data"
        };
        return det(Kind::Xz, what.into(), "archive-extract");
    }
    if b.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let lower = path.to_ascii_lowercase();
        let what = if lower.ends_with(".tar.zst") || lower.ends_with(".tar.zstd") || lower.ends_with(".tzst") {
            "zstd-compressed tar archive (.tar.zst)"
        } else {
            "zstd compressed data"
        };
        return det(Kind::Zstd, what.into(), "archive-extract");
    }
    // ustar magic at offset 257 in the first 512-byte tar block.
    if b.len() >= 512 && (b[257..262] == *b"ustar") {
        return det(Kind::Tar, "tar archive (ustar)".into(), "archive-extract");
    }
    if is_text(b) {
        if path.to_ascii_lowercase().ends_with(".parsa") {
            return det(
                Kind::ParsaSource,
                "ParsaLang source (.parsa)".into(),
                "native Parsa",
            );
        }
        return det(Kind::Text, "plain text (UTF-8)".into(), "none");
    }
    det(Kind::Unknown, "unknown binary data".into(), "none")
}
