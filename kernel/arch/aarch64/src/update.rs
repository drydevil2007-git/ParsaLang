//! Milestone 30: signed system-update bundles (pure logic, host-tested).
//!
//! A bundle is a text header followed by a blank line and a binary
//! payload (`PARSAUPDATE1`):
//!
//! ```text
//! PARSAUPDATE1
//! version=0.23
//! release=ParsaOS 0.23 update
//! sha256=<hex SHA-256 of the payload>
//! signature=<hex RSA-1024 PKCS#1 v1.5 SHA-256 signature>
//! payload_len=<decimal>
//!
//! <payload: u32le path_len, path, u32le data_len, data; 0xFFFFFFFF = delete>
//! ```
//!
//! The signature covers `PARSAUPDATE1\nversion=..\nrelease=..\nsha256=..\n`
//! and the payload is checksummed before any file is touched, so a
//! tampered payload fails the checksum and a forged header fails the
//! signature (demo update key shared with the M27 dongle fixtures).
//! The shell applies/rolls back the verified records; this module also
//! holds the pure state-file format used for single-step rollback.

use crate::rsa;
use crate::sha256;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;

pub const MAGIC: &str = "PARSAUPDATE1";
pub const STATE_MAGIC: &str = "PARSASTATE1";
pub const DELETE_LEN: u32 = 0xFFFF_FFFF;
pub const MAX_BUNDLE: usize = 1024 * 1024 + 8192;
pub const MAX_RECORDS: usize = 64;
pub const MAX_PATH: usize = 200;
pub const MAX_FILE: usize = 256 * 1024;

/// Demo update RSA-1024 public modulus (same demo key as the M27
/// dongle fixtures; see tools/build_updates.py).
pub const UPDATE_MODULUS_HEX: &str = "95f5aabaf241165074e74fc1dbbbf470f5c6ebdb104480d010736bf0886b7701e521b3b75a5e299c224db7b4e49fa167794733b977c0d941d8c875aa142466356ca1e52f3ddd9e5bd0019dc891dc2d8e83701ab094481bb09e669d7af4ef0aad3786ff9e4396481f4ef12467ba5187bae23773ab033559b17f273c04dbb98b1f";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    pub version: String,
    pub release: String,
    pub sha256: String,
    pub signature: String,
    pub payload_offset: usize,
    pub payload_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Write(Vec<u8>),
    Delete,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub path: String,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub version: String,
    pub release: String,
    pub sha256: String,
    pub records: Vec<Record>,
}

/// Text signed by the vendor key.
pub fn canonical_message(version: &str, release: &str, sha256_hex: &str) -> String {
    format!(
        "{}\nversion={}\nrelease={}\nsha256={}\n",
        MAGIC, version, release, sha256_hex
    )
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Paths in bundles must be absolute, normalized, printable ASCII
/// without `..` components or backslashes.
pub fn valid_path(path: &str) -> bool {
    if path.len() < 2 || path.len() > MAX_PATH || !path.starts_with('/') {
        return false;
    }
    if path.ends_with('/') || path.contains("//") || path.contains('\\') {
        return false;
    }
    path.bytes().all(|b| b.is_ascii_graphic())
        && path[1..].split('/').all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Parse the text header up to the blank line; `payload_offset`
/// points at the first payload byte.
pub fn parse_header(bytes: &[u8]) -> Result<Header, &'static str> {
    if bytes.len() < MAGIC.len() + 2 {
        return Err("not a ParsaOS update bundle (too short)");
    }
    let mut pos = 0usize;
    let mut lines: Vec<&str> = Vec::new();
    let mut header_end = None;
    while pos < bytes.len() {
        let Some(nl) = bytes[pos..].iter().position(|&b| b == b'\n') else {
            break;
        };
        let line_bytes = &bytes[pos..pos + nl];
        let line = core::str::from_utf8(line_bytes)
            .map_err(|_| "update header is not UTF-8")?
            .trim_end_matches('\r');
        pos += nl + 1;
        if line.is_empty() {
            header_end = Some(pos);
            break;
        }
        lines.push(line);
    }
    let Some(offset) = header_end else {
        return Err("malformed update header (missing blank line)");
    };
    let Some((&first, rest)) = lines.split_first() else {
        return Err("malformed update header (empty)");
    };
    if first != MAGIC {
        return Err("not a ParsaOS update bundle (bad magic)");
    }
    let mut version: Option<&str> = None;
    let mut release: Option<&str> = None;
    let mut sha_hex: Option<&str> = None;
    let mut signature: Option<&str> = None;
    let mut payload_len: Option<usize> = None;
    for line in rest {
        let Some((k, v)) = line.split_once('=') else {
            return Err("malformed update header line");
        };
        let v = v.trim();
        match k.trim() {
            "version" => version = Some(v),
            "release" => release = Some(v),
            "sha256" => sha_hex = Some(v),
            "signature" => signature = Some(v),
            "payload_len" => {
                payload_len = Some(v.parse().map_err(|_| "invalid payload_len")?)
            }
            _ => {}
        }
    }
    let version = version.ok_or("update header missing version")?;
    let release = release.ok_or("update header missing release")?;
    let sha_hex = sha_hex.ok_or("update header missing sha256")?;
    let signature = signature.ok_or("update header missing signature")?;
    let payload_len = payload_len.ok_or("update header missing payload_len")?;
    if version.is_empty() || version.len() > 32 {
        return Err("invalid update version");
    }
    if release.is_empty() || release.len() > 120 {
        return Err("invalid update release name");
    }
    if !is_hex(sha_hex, 64) {
        return Err("invalid sha256 field");
    }
    if !is_hex(signature, 256) {
        return Err("invalid signature field");
    }
    if payload_len > MAX_BUNDLE || offset + payload_len > bytes.len() {
        return Err("update payload length mismatch");
    }
    Ok(Header {
        version: version.to_string(),
        release: release.to_string(),
        sha256: sha_hex.to_ascii_lowercase(),
        signature: signature.to_ascii_lowercase(),
        payload_offset: offset,
        payload_len,
    })
}

/// Decode payload records (writes and deletes) with path/size checks.
pub fn parse_payload(payload: &[u8]) -> Result<Vec<Record>, &'static str> {
    let mut out: Vec<Record> = Vec::new();
    let mut pos = 0usize;
    while pos < payload.len() {
        if out.len() >= MAX_RECORDS {
            return Err("too many update records");
        }
        if pos + 4 > payload.len() {
            return Err("truncated update record");
        }
        let plen = u32::from_le_bytes([payload[pos], payload[pos + 1], payload[pos + 2], payload[pos + 3]]) as usize;
        pos += 4;
        if plen == 0 || plen > MAX_PATH || pos + plen > payload.len() {
            return Err("invalid path length in update record");
        }
        let path = core::str::from_utf8(&payload[pos..pos + plen])
            .map_err(|_| "update path is not UTF-8")?;
        if !valid_path(path) {
            return Err("unsafe path in update");
        }
        pos += plen;
        if pos + 4 > payload.len() {
            return Err("truncated update record");
        }
        let dlen = u32::from_le_bytes([payload[pos], payload[pos + 1], payload[pos + 2], payload[pos + 3]]);
        pos += 4;
        let action = if dlen == DELETE_LEN {
            Action::Delete
        } else {
            let dlen = dlen as usize;
            if dlen > MAX_FILE || pos + dlen > payload.len() {
                return Err("invalid data length in update record");
            }
            let data = payload[pos..pos + dlen].to_vec();
            pos += dlen;
            Action::Write(data)
        };
        if out.iter().any(|r| r.path == path) {
            return Err("duplicate path in update");
        }
        out.push(Record {
            path: path.to_string(),
            action,
        });
    }
    if out.is_empty() {
        return Err("update contains no records");
    }
    Ok(out)
}

/// Verify checksum + signature and decode the records.
pub fn verify(bytes: &[u8]) -> Result<Update, &'static str> {
    if bytes.len() > MAX_BUNDLE {
        return Err("update bundle too large");
    }
    let header = parse_header(bytes)?;
    let payload = &bytes[header.payload_offset..header.payload_offset + header.payload_len];
    let actual = sha256::hex(&sha256::sha256(payload));
    if actual != header.sha256 {
        return Err("payload checksum mismatch");
    }
    let sig = rsa::hex_to_bytes(&header.signature).ok_or("invalid signature field")?;
    let modulus = rsa::hex_to_bytes(UPDATE_MODULUS_HEX).ok_or("update key invalid")?;
    let msg = canonical_message(&header.version, &header.release, &header.sha256);
    if !rsa::verify_pkcs1_sha256(&modulus, &sig, msg.as_bytes()) {
        return Err("signature verification failed");
    }
    let records = parse_payload(payload)?;
    Ok(Update {
        version: header.version,
        release: header.release,
        sha256: header.sha256,
        records,
    })
}

fn numeric_part(s: &str) -> u64 {
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().unwrap_or(0)
}

/// Dotted numeric version comparison (`0.23` > `0.22`, `1.0` > `0.9`).
pub fn version_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.split('.');
    let mut bi = b.split('.');
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return Ordering::Equal,
            (Some(x), Some(y)) => {
                let c = numeric_part(x).cmp(&numeric_part(y));
                if c != Ordering::Equal {
                    return c;
                }
            }
            (Some(x), None) => {
                if numeric_part(x) != 0 {
                    return Ordering::Greater;
                }
            }
            (None, Some(y)) => {
                if numeric_part(y) != 0 {
                    return Ordering::Less;
                }
            }
        }
    }
}

pub fn version_gt(a: &str, b: &str) -> bool {
    version_cmp(a, b) == Ordering::Greater
}

/// Parse the `version=` line of `/etc/parsaos-release`.
pub fn parse_release(text: &str) -> Option<String> {
    for line in text.lines() {
        if let Some(v) = line.trim().strip_prefix("version=") {
            let v = v.trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// Contents of `/etc/parsaos-release` for a version.
pub fn release_file(version: &str) -> String {
    format!("name=ParsaOS\nversion={}\n", version)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StateEntry {
    pub path: String,
    pub existed: bool,
}

/// Backup path for record `index` while an update is active (legacy
/// single-step path, kept for v0.25 disks).
pub fn backup_path(index: usize) -> String {
    format!("/var/lib/parsa/update/backup/{}", index)
}

/// Backup path for a stacked update step (1-based).
pub fn backup_path_for(step: usize, index: usize) -> String {
    format!("/var/lib/parsa/update/backup/{}/{}", step, index)
}

/// Rollback state written when an update is applied (step 1, no step line).
pub fn format_state(prev_version: &str, entries: &[StateEntry]) -> String {
    let mut out = format!("{}\nprevious_version={}\n", STATE_MAGIC, prev_version);
    for e in entries {
        out.push_str(&format!(
            "path={} existed={}\n",
            e.path,
            if e.existed { 1 } else { 0 }
        ));
    }
    out
}

/// Rollback state for a stacked update step (1-based depth).
pub fn format_state_step(step: usize, prev_version: &str, entries: &[StateEntry]) -> String {
    let mut out = format!(
        "{}\nstep={}\nprevious_version={}\n",
        STATE_MAGIC, step, prev_version
    );
    for e in entries {
        out.push_str(&format!(
            "path={} existed={}\n",
            e.path,
            if e.existed { 1 } else { 0 }
        ));
    }
    out
}

pub fn parse_state_step(text: &str) -> Result<(usize, String, Vec<StateEntry>), &'static str> {
    let mut lines = text.lines().map(|l| l.trim_end_matches('\r'));
    if lines.next() != Some(STATE_MAGIC) {
        return Err("bad update state magic");
    }
    let mut prev: Option<String> = None;
    let mut step: usize = 1;
    let mut entries: Vec<StateEntry> = Vec::new();
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        if let Some(v) = line.strip_prefix("step=") {
            let n = v.trim().parse::<usize>().map_err(|_| "bad step in update state")?;
            if n == 0 || n > 64 {
                return Err("step out of range in update state");
            }
            step = n;
        } else if let Some(v) = line.strip_prefix("previous_version=") {
            if v.is_empty() {
                return Err("empty previous version in state");
            }
            prev = Some(v.to_string());
        } else if let Some(rest) = line.strip_prefix("path=") {
            let Some((path, existed)) = rest.rsplit_once(" existed=") else {
                return Err("malformed state path line");
            };
            if !valid_path(path) {
                return Err("unsafe path in update state");
            }
            let existed = match existed.trim() {
                "0" => false,
                "1" => true,
                _ => return Err("malformed existed flag in state"),
            };
            if entries.len() >= MAX_RECORDS {
                return Err("too many state entries");
            }
            entries.push(StateEntry {
                path: path.to_string(),
                existed,
            });
        } else {
            return Err("unknown line in update state");
        }
    }
    let prev = prev.ok_or("state missing previous_version")?;
    Ok((step, prev, entries))
}

pub fn parse_state(text: &str) -> Result<(String, Vec<StateEntry>), &'static str> {
    let (_, prev, entries) = parse_state_step(text)?;
    Ok((prev, entries))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn tiny_bundle_with(version: &str, release: &str, payload: &[u8], sig: &str, sha: &str) -> Vec<u8> {
        let header = format!(
            "{}\nversion={}\nrelease={}\nsha256={}\nsignature={}\npayload_len={}\n\n",
            MAGIC, version, release, sha, sig, payload.len()
        );
        let mut out = header.into_bytes();
        out.extend_from_slice(payload);
        out
    }

    fn rec(path: &str, data: Option<&[u8]>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
        match data {
            Some(d) => {
                out.extend_from_slice(&(d.len() as u32).to_le_bytes());
                out.extend_from_slice(d);
            }
            None => out.extend_from_slice(&DELETE_LEN.to_le_bytes()),
        }
        out
    }

    #[test]
    fn header_and_payload_roundtrip() {
        let mut payload = rec("/etc/a.txt", Some(b"hello"));
        payload.extend_from_slice(&rec("/notes/old.txt", None));
        let sha = sha256::hex(&sha256::sha256(&payload));
        let sig = "ab".repeat(128);
        let bundle = tiny_bundle_with("0.23", "ParsaOS 0.23", &payload, &sig, &sha);
        let h = parse_header(&bundle).unwrap();
        assert_eq!(h.version, "0.23");
        assert_eq!(h.release, "ParsaOS 0.23");
        assert_eq!(h.payload_len, payload.len());
        assert_eq!(&bundle[h.payload_offset..], payload.as_slice());
        let records = parse_payload(&payload).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].path, "/etc/a.txt");
        assert_eq!(records[0].action, Action::Write(b"hello".to_vec()));
        assert_eq!(records[1].action, Action::Delete);
    }

    #[test]
    fn rejects_bad_headers_and_payloads() {
        let sig = "ab".repeat(128);
        let sha = "00".repeat(32);
        assert_eq!(
            parse_header(b"PARSAUPDATE2\nversion=1\n\n").unwrap_err(),
            "not a ParsaOS update bundle (bad magic)"
        );
        assert!(parse_header(b"PARSAUPDATE1\nversion=1\n").is_err());
        assert!(parse_header(tiny_bundle_with("", "r", b"", &sig, &sha).as_slice()).is_err());
        assert!(parse_header(tiny_bundle_with("1", "r", b"", "zz", &sha).as_slice()).is_err());
        assert!(parse_header(tiny_bundle_with("1", "r", b"", &sig, "abc").as_slice()).is_err());
        // Traversal, duplicates, truncated and oversized records.
        assert_eq!(
            parse_payload(&rec("/../etc/passwd", Some(b"x"))).unwrap_err(),
            "unsafe path in update"
        );
        assert_eq!(parse_payload(&rec("relative", Some(b"x"))).unwrap_err(), "unsafe path in update");
        let mut dup = rec("/a", Some(b"1"));
        dup.extend_from_slice(&rec("/a", None));
        assert_eq!(parse_payload(&dup).unwrap_err(), "duplicate path in update");
        assert_eq!(parse_payload(&[1, 2, 3]).unwrap_err(), "truncated update record");
        assert_eq!(parse_payload(&[]).unwrap_err(), "update contains no records");
    }

    #[test]
    fn checksum_and_signature_errors() {
        let payload = rec("/welcome.txt", Some(b"new"));
        let sha = sha256::hex(&sha256::sha256(&payload));
        let sig = "ab".repeat(128);
        // Valid checksum, bogus signature -> signature error.
        let forged = tiny_bundle_with("0.23", "r", &payload, &sig, &sha);
        assert_eq!(verify(&forged).unwrap_err(), "signature verification failed");
        // Wrong checksum -> checksum error first.
        let wrong_sha = "11".repeat(32);
        let tampered = tiny_bundle_with("0.23", "r", &payload, &sig, &wrong_sha);
        assert_eq!(verify(&tampered).unwrap_err(), "payload checksum mismatch");
    }

    #[test]
    fn real_signed_bundle_verifies() {
        let Ok(path) = std::env::var("PARSA_UPDATE_BUNDLE") else {
            return; // host test script always sets it; skip otherwise
        };
        let bytes = std::fs::read(&path).unwrap();
        let update = verify(&bytes).unwrap();
        assert_eq!(update.version, "0.23");
        assert_eq!(update.release, "ParsaOS 0.23 update");
        assert_eq!(update.records.len(), 4);
        assert!(update.records.iter().any(|r| r.path == "/welcome.txt" && matches!(r.action, Action::Write(_))));
        assert!(update.records.iter().any(|r| r.path == "/notes/todo.txt" && r.action == Action::Delete));
        // Flipping the last payload byte breaks the checksum.
        let mut bad = bytes.clone();
        let last = bad.len() - 1;
        bad[last] ^= 1;
        assert_eq!(verify(&bad).unwrap_err(), "payload checksum mismatch");
        // The bad-signature fixture has a valid checksum but bad signature.
        let badsig_path = path.replace("parsaos-0.23.pupd", "parsaos-0.24-badsig.pupd");
        let badsig = std::fs::read(&badsig_path).unwrap();
        assert_eq!(verify(&badsig).unwrap_err(), "signature verification failed");
    }

    #[test]
    fn versions_and_release_file() {
        assert!(version_gt("0.23", "0.22"));
        assert!(!version_gt("0.22", "0.22"));
        assert!(version_gt("0.23", "0.22.9"));
        assert!(version_gt("1.0", "0.9"));
        assert_eq!(version_cmp("0.23", "0.23"), Ordering::Equal);
        assert!(version_gt("0.23.1", "0.23"));
        let rel = release_file("0.22");
        assert_eq!(parse_release(&rel).unwrap(), "0.22");
        assert_eq!(parse_release("name=ParsaOS\n"), None);
    }

    #[test]
    fn state_roundtrip() {
        let entries = vec![
            StateEntry { path: String::from("/welcome.txt"), existed: true },
            StateEntry { path: String::from("/usr/share/parsa/relnotes-0.23.txt"), existed: false },
        ];
        let text = format_state("0.22", &entries);
        let (prev, parsed) = parse_state(&text).unwrap();
        assert_eq!(prev, "0.22");
        assert_eq!(parsed, entries);
        assert_eq!(backup_path(3), "/var/lib/parsa/update/backup/3");
        assert_eq!(backup_path_for(2, 3), "/var/lib/parsa/update/backup/2/3");
        let stacked = format_state_step(2, "0.23", &entries);
        let (step, prev2, parsed2) = parse_state_step(&stacked).unwrap();
        assert_eq!(step, 2);
        assert_eq!(prev2, "0.23");
        assert_eq!(parsed2, entries);
        assert_eq!(parse_state_step(&text).unwrap().0, 1);
        assert!(parse_state_step("PARSASTATE1\nstep=0\nprevious_version=1\n").is_err());
        assert!(parse_state("BAD\nprevious_version=1\n").is_err());
        assert!(parse_state("PARSASTATE1\nprevious_version=1\npath=/../x existed=1\n").is_err());
        assert!(parse_state("PARSASTATE1\npath=/a existed=1\n").is_err());
    }
}
