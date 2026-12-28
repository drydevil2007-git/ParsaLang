//! Safe, bounded package inspection and installation into ramfs.
//!
//! Supported inputs are gzip-compressed ustar archives and Debian ar
//! packages containing gzip-compressed control/data tar archives. Links,
//! absolute paths, traversal, special files, duplicate paths, and oversized
//! payloads are refused before any installed file is written.

use crate::ramfs::Ramfs;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

const MAX_PACKAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_UNPACKED_BYTES: usize = 1024 * 1024;
const MAX_FILES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Format { Deb, TarGz }

struct Entry {
    path: String,
    bytes: Vec<u8>,
}

struct Plan {
    format: Format,
    name: String,
    architecture: Option<String>,
    depends: Option<String>,
    entries: Vec<Entry>,
    rejected: Vec<String>,
    total: usize,
}

fn field_text(field: &[u8]) -> Result<&str, &'static str> {
    let end = field.iter().position(|b| *b == 0).unwrap_or(field.len());
    core::str::from_utf8(&field[..end]).map(|s| s.trim_end_matches(' ')).map_err(|_| "invalid UTF-8 in archive header")
}

fn octal(field: &[u8]) -> Result<usize, &'static str> {
    let s = field_text(field)?.trim_matches(' ');
    if s.is_empty() { return Ok(0); }
    let mut value = 0usize;
    for b in s.bytes() {
        if !(b'0'..=b'7').contains(&b) { return Err("invalid tar octal field"); }
        value = value.checked_mul(8).and_then(|n| n.checked_add((b - b'0') as usize)).ok_or("tar size overflow")?;
    }
    Ok(value)
}

fn decimal(field: &[u8]) -> Result<usize, &'static str> {
    let s = field_text(field)?.trim_matches(' ');
    if s.is_empty() { return Ok(0); }
    let mut value = 0usize;
    for b in s.bytes() {
        if !b.is_ascii_digit() { return Err("invalid ar member size"); }
        value = value.checked_mul(10).and_then(|n| n.checked_add((b - b'0') as usize)).ok_or("ar member size overflow")?;
    }
    Ok(value)
}

fn safe_member_path(path: &str) -> Result<String, &'static str> {
    if path.starts_with('/') || path.starts_with('\\') || path.contains('\\') || path.contains(':') {
        return Err("absolute or platform-specific path refused");
    }
    let mut parts = Vec::new();
    for part in path.split('/') {
        if part.is_empty() || part == "." { continue; }
        if part == ".." { return Err("path traversal refused"); }
        if !part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+')) {
            return Err("unsafe character in package path");
        }
        parts.push(part);
    }
    if parts.is_empty() { return Err("empty package path"); }
    Ok(parts.join("/"))
}

fn safe_name(name: &str) -> Result<String, &'static str> {
    let name = name.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 64
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'+'))
    {
        return Err("invalid package name");
    }
    Ok(name)
}

fn parse_tar(bytes: &[u8]) -> Result<(Vec<Entry>, Vec<String>, usize), &'static str> {
    let mut entries = Vec::new();
    let mut rejected = Vec::new();
    let mut total = 0usize;
    let mut at = 0usize;
    while at < bytes.len() {
        if bytes.len() - at < 512 { return Err("truncated tar header"); }
        let header = &bytes[at..at + 512];
        if header.iter().all(|b| *b == 0) {
            if bytes[at..].iter().any(|b| *b != 0) { return Err("nonzero bytes after tar end marker"); }
            break;
        }
        let expected = octal(&header[148..156])?;
        let actual: usize = header.iter().enumerate().map(|(i, b)| if (148..156).contains(&i) { b' ' as usize } else { *b as usize }).sum();
        if expected != actual { return Err("tar header checksum mismatch"); }
        let size = octal(&header[124..136])?;
        let data_at = at.checked_add(512).ok_or("tar offset overflow")?;
        let data_end = data_at.checked_add(size).filter(|end| *end <= bytes.len()).ok_or("truncated tar member")?;
        let name = field_text(&header[..100])?;
        let prefix = field_text(&header[345..500])?;
        let joined = if prefix.is_empty() { name.to_string() } else { format!("{}/{}", prefix, name) };
        let kind = header[156];
        let path = safe_member_path(joined.trim_end_matches('/'));
        match (kind, path) {
            (0 | b'0', Ok(path)) => {
                if entries.len() >= MAX_FILES { return Err("package has too many files"); }
                if entries.iter().any(|e: &Entry| e.path == path) { return Err("duplicate package path"); }
                total = total.checked_add(size).filter(|n| *n <= MAX_UNPACKED_BYTES).ok_or("package exceeds unpacked size limit")?;
                entries.push(Entry { path, bytes: bytes[data_at..data_end].to_vec() });
            }
            (b'5', Ok(_)) if size == 0 => {}
            (b'1' | b'2', _) => rejected.push(format!("{} (link refused)", joined)),
            (_, Err(reason)) => rejected.push(format!("{} ({})", joined, reason)),
            (_, Ok(_)) => rejected.push(format!("{} (special tar entry refused)", joined)),
        }
        let padded = size.checked_add(511).ok_or("tar size overflow")? & !511;
        at = data_at.checked_add(padded).filter(|end| *end <= bytes.len()).ok_or("truncated tar padding")?;
    }
    if entries.is_empty() { return Err("archive contains no safe regular files"); }
    Ok((entries, rejected, total))
}

fn read_ar(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, &'static str> {
    if !bytes.starts_with(b"!<arch>\n") { return Err("not a Debian ar archive"); }
    let mut at = 8usize;
    let mut members = Vec::new();
    while at < bytes.len() {
        if bytes[at..].iter().all(|b| *b == 0 || *b == b'\n') { break; }
        if bytes.len() - at < 60 { return Err("truncated ar member header"); }
        let h = &bytes[at..at + 60];
        if &h[58..60] != b"`\n" { return Err("invalid ar member trailer"); }
        let raw = field_text(&h[..16])?;
        let name = raw.trim_end_matches('/').to_string();
        let size = decimal(&h[48..58])?;
        let data_at = at + 60;
        let end = data_at.checked_add(size).filter(|n| *n <= bytes.len()).ok_or("truncated ar member")?;
        if name != "" { members.push((name, bytes[data_at..end].to_vec())); }
        at = end + (size & 1);
        if at > bytes.len() { return Err("truncated ar padding"); }
    }
    Ok(members)
}

fn control_field(control: &[u8], key: &str) -> Result<Option<String>, &'static str> {
    let text = core::str::from_utf8(control).map_err(|_| "Debian control file is not UTF-8")?;
    for line in text.lines() {
        if let Some((k, value)) = line.split_once(':') {
            if k.eq_ignore_ascii_case(key) { return Ok(Some(value.trim().to_string())); }
        }
    }
    Ok(None)
}

fn parse_deb(bytes: &[u8]) -> Result<Plan, &'static str> {
    let members = read_ar(bytes)?;
    if !members.iter().any(|(n, d)| n == "debian-binary" && d == b"2.0\n") {
        return Err("missing Debian package version 2.0");
    }
    let control_gz = members.iter().find(|(n, _)| n == "control.tar.gz")
        .ok_or("missing gzip control archive (xz/zstd is not supported yet)")?;
    let data_gz = members.iter().find(|(n, _)| n == "data.tar.gz")
        .ok_or("missing gzip data archive (xz/zstd is not supported yet)")?;
    let control_tar = crate::inflate::gunzip(&control_gz.1, MAX_UNPACKED_BYTES)?;
    let (control_entries, _, _) = parse_tar(&control_tar)?;
    let control = control_entries.iter().find(|e| e.path == "control").ok_or("missing control file")?;
    let name = safe_name(&control_field(&control.bytes, "Package")?.ok_or("missing Package field")?)?;
    let architecture = control_field(&control.bytes, "Architecture")?;
    let depends = control_field(&control.bytes, "Depends")?;
    let data_tar = crate::inflate::gunzip(&data_gz.1, MAX_UNPACKED_BYTES)?;
    let (entries, rejected, total) = parse_tar(&data_tar)?;
    Ok(Plan { format: Format::Deb, name, architecture, depends, entries, rejected, total })
}

fn parse_tar_gz(bytes: &[u8]) -> Result<Plan, &'static str> {
    let tar = crate::inflate::gunzip(bytes, MAX_UNPACKED_BYTES)?;
    let (entries, rejected, total) = parse_tar(&tar)?;
    let first = entries.first().ok_or("archive contains no safe regular files")?;
    let name = safe_name(first.path.split('/').next().unwrap_or(""))?;
    Ok(Plan { format: Format::TarGz, name, architecture: None, depends: None, entries, rejected, total })
}

fn prepare(bytes: &[u8]) -> Result<Plan, &'static str> {
    if bytes.len() > MAX_PACKAGE_BYTES { return Err("package file exceeds size limit"); }
    if bytes.starts_with(b"!<arch>\n") { parse_deb(bytes) }
    else if bytes.starts_with(&[0x1f, 0x8b]) { parse_tar_gz(bytes) }
    else { Err("expected .deb or .tar.gz package") }
}

/// Print a safe package summary; hostile entries are reported and skipped.
pub(crate) fn list(bytes: &[u8]) -> Result<Vec<String>, &'static str> {
    let p = prepare(bytes)?;
    let kind = match p.format { Format::Deb => ".deb", Format::TarGz => ".tar.gz" };
    let mut out = alloc::vec![format!("{} package: {}", kind, p.name)];
    if let Some(architecture) = p.architecture { out.push(format!("Architecture: {}", architecture)); }
    if let Some(depends) = p.depends { out.push(format!("Depends: {} (not resolved yet)", depends)); }
    for e in &p.entries { out.push(format!("  {} ({} bytes)", e.path, e.bytes.len())); }
    for r in &p.rejected { out.push(format!("  REFUSED: {}", r)); }
    Ok(out)
}

/// Install only validated regular files beneath `/apps/<package>/`.
/// Existing paths are left intact; all checks happen before the first write.
pub(crate) fn install(fs: &mut Ramfs, bytes: &[u8]) -> Result<(String, usize, usize, Vec<String>), &'static str> {
    let p = prepare(bytes)?;
    if p.architecture.as_deref().is_some_and(|arch| arch != "arm64" && arch != "all") {
        return Err("package architecture is not supported on aarch64");
    }
    let mut paths = Vec::with_capacity(p.entries.len());
    for e in &p.entries {
        let path = format!("/apps/{}/{}", p.name, e.path);
        if fs.read(&path).is_some() { return Err("install would overwrite an existing file"); }
        paths.push(path);
    }
    for (entry, path) in p.entries.iter().zip(paths.iter()) { fs.put(path, &entry.bytes); }
    Ok((p.name, p.entries.len(), p.total, p.rejected))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEB: &[u8] = include_bytes!("../../../../apps/packages/hello-parsa.deb");
    const TAR_GZ: &[u8] = include_bytes!("../../../../apps/packages/hello-tar.tar.gz");

    #[test]
    fn deb_metadata_and_payload_are_read() {
        let p = prepare(DEB).unwrap();
        assert_eq!(p.format, Format::Deb);
        assert_eq!(p.name, "hello-parsa");
        assert_eq!(p.architecture.as_deref(), Some("arm64"));
        assert!(p.depends.as_deref().unwrap().contains("libc6"));
        assert!(p.entries.iter().any(|e| e.path == "usr/share/parsa/hello.parsa"));
    }

    #[test]
    fn tar_skips_traversal_and_links() {
        let p = prepare(TAR_GZ).unwrap();
        assert_eq!(p.name, "hello-tar");
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.rejected.len(), 2);
        assert!(p.rejected.iter().any(|s| s.contains("path traversal refused")));
        assert!(p.rejected.iter().any(|s| s.contains("link refused")));
    }

    #[test]
    fn install_keeps_every_path_under_apps_and_refuses_overwrite() {
        let mut fs = Ramfs::new();
        let (name, count, _, refused) = install(&mut fs, TAR_GZ).unwrap();
        assert_eq!(name, "hello-tar");
        assert_eq!(count, 2);
        assert_eq!(refused.len(), 2);
        assert!(fs.paths().iter().all(|p| p.starts_with("/apps/")));
        assert!(install(&mut fs, TAR_GZ).is_err());
        assert!(fs.read("/apps/hello-tar/hello-tar/link").is_none());
    }

    #[test]
    fn gzip_output_limit_is_enforced() {
        assert_eq!(crate::inflate::gunzip(TAR_GZ, 1).unwrap_err(), "gzip output exceeds limit");
    }

    #[test]
    fn gzip_crc_corruption_is_rejected() {
        let mut broken = TAR_GZ.to_vec();
        let last = broken.len() - 8;
        broken[last] ^= 1;
        assert_eq!(crate::inflate::gunzip(&broken, MAX_UNPACKED_BYTES).unwrap_err(), "gzip data checksum mismatch");
    }
}
