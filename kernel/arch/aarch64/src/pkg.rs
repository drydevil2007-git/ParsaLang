//! Milestone 19: package/archive parsing — `ar` + `.deb`, `tar`
//! (ustar), gzip via `inflate.rs`, zstd via `zstd-codec`; milestone 23 adds XZ via
//! `xz.rs` (most real distro `.deb` payloads are xz). Pure
//! `alloc`-only logic (no kernel state), host-tested by inclusion
//! (`tools/test_pkg_host.sh`); the shell (`shell.rs`) owns the
//! ramfs writes and the `/apps/<name>/` install prefix.
//!
//! Formats:
//! - `.deb`: an `ar` archive with `debian-binary` (must be 2.x),
//!   `control.tar[.gz|.xz|.zst]` (metadata: Package/Version/
//!   Architecture/Depends/...) and `data.tar[.gz|.xz|.zst]` (the
//!   payload). Other members (signatures etc.) are ignored.
//!   gzip, xz, zstd and uncompressed tar are implemented; bzip2
//!   remains unsupported.
//! - `.tar.gz` / `.tgz`: gzip stream containing a tar archive.
//! - `.tar.xz`: XZ stream (detected by magic) containing a tar.
//! - `.tar`: uncompressed ustar (incl. ustar prefix field, GNU
//!   longname `L`, pax `x` path override, base-256 sizes).
//!
//! Safety posture for untrusted archives (the whole point of
//! parsing them in a sandbox OS):
//! - Path traversal: any entry with a `..` component is rejected
//!   (skipped + reported, never written); absolute paths and
//!   `./` prefixes are sanitized to relative paths, and the shell
//!   installs everything under `/apps/<name>/`, so a payload can
//!   never overwrite `/welcome.txt` or another app.
//! - Symlinks/hardlinks/devices/fifos are never created (ramfs
//!   has no link concept): skipped + reported. This kills the
//!   classic symlink-then-write-through extraction attack.
//! - Size limits everywhere (kernel heap is 16 MiB): package input,
//!   decompressed tar, entry count, single file, total payload,
//!   path length. Tar header checksums are verified; ar member
//!   headers and sizes are bounds-checked.
//! - File modes are parsed and reported but not enforced
//!   (ramfs has no permissions yet).

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::inflate;
use crate::xz;

pub(crate) const MAX_PACKAGE: usize = 2 * 1024 * 1024; // input bytes
pub(crate) const MAX_TAR: usize = 1024 * 1024; // decompressed tar bytes
pub(crate) const MAX_TOTAL: usize = 1024 * 1024; // extracted payload bytes
pub(crate) const MAX_ENTRIES: usize = 256;
pub(crate) const MAX_PATH: usize = 200;

type Res<T> = Result<T, String>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Control {
    pub(crate) package: String,
    pub(crate) version: String,
    pub(crate) architecture: String,
    pub(crate) depends: String,
    pub(crate) pre_depends: String,
    pub(crate) maintainer: String,
    pub(crate) description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Relation { Less, LessEqual, Equal, GreaterEqual, Greater }

#[derive(Clone, Debug)]
struct Dependency {
    name: String,
    relation: Option<(Relation, String)>,
    enabled: bool,
}

fn dependency_groups(field: &str) -> Res<Vec<Vec<Dependency>>> {
    let mut groups = Vec::new();
    for clause in field.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let mut alternatives = Vec::new();
        for raw in clause.split('|').map(str::trim) {
            let (base, arch) = if let Some((before, rest)) = raw.split_once('[') {
                let end = rest.find(']').ok_or_else(|| String::from("unterminated dependency architecture restriction"))?;
                let restrictions: Vec<&str> = rest[..end].split_whitespace().collect();
                let excluded = restrictions.iter().any(|a| a.strip_prefix('!') == Some("arm64"));
                let positives: Vec<&str> = restrictions.iter().copied().filter(|a| !a.starts_with('!')).collect();
                let enabled = !excluded && (positives.is_empty() || positives.contains(&"arm64"));
                (before.trim(), enabled)
            } else { (raw, true) };
            let name_end = base.find(|c: char| c.is_ascii_whitespace() || c == '(').unwrap_or(base.len());
            let mut name = &base[..name_end];
            if let Some((n, _qualifier)) = name.split_once(':') { name = n; }
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-')) {
                return Err(format!("invalid dependency package name {:?}", name));
            }
            let rest = base[name_end..].trim();
            let relation = if rest.is_empty() { None } else {
                let spec = rest.strip_prefix('(').and_then(|s| s.strip_suffix(')'))
                    .ok_or_else(|| format!("invalid dependency version constraint {:?}", rest))?;
                let mut words = spec.split_whitespace();
                let op = match words.next().unwrap_or("") {
                    "<<" | "<" => Relation::Less,
                    "<=" => Relation::LessEqual,
                    "=" => Relation::Equal,
                    ">=" => Relation::GreaterEqual,
                    ">>" | ">" => Relation::Greater,
                    other => return Err(format!("unsupported dependency relation {:?}", other)),
                };
                let version = words.next().ok_or_else(|| String::from("missing dependency version"))?;
                if words.next().is_some() { return Err(String::from("extra words in dependency version constraint")); }
                Some((op, version.to_string()))
            };
            alternatives.push(Dependency { name: name.to_string(), relation, enabled: arch });
        }
        if !alternatives.is_empty() { groups.push(alternatives); }
    }
    Ok(groups)
}

fn deb_version_cmp(a: &str, b: &str) -> core::cmp::Ordering {
    use core::cmp::Ordering;
    fn split_epoch(s: &str) -> (u128, &str) {
        if let Some((epoch, rest)) = s.split_once(':') {
            if !epoch.is_empty() && epoch.bytes().all(|b| b.is_ascii_digit()) {
                return (epoch.parse().unwrap_or(u128::MAX), rest);
            }
        }
        (0, s)
    }
    fn order(c: Option<u8>) -> i16 {
        match c { Some(b'~') => -1, None => 0, Some(c) if c.is_ascii_alphabetic() => c as i16, Some(c) => c as i16 + 256 }
    }
    fn part_cmp(mut a: &[u8], mut b: &[u8]) -> Ordering {
        while !a.is_empty() || !b.is_empty() {
            let mut ai = 0;
            let mut bi = 0;
            while ai < a.len() && !a[ai].is_ascii_digit() || bi < b.len() && !b[bi].is_ascii_digit() {
                let ac = if ai < a.len() && !a[ai].is_ascii_digit() { Some(a[ai]) } else { None };
                let bc = if bi < b.len() && !b[bi].is_ascii_digit() { Some(b[bi]) } else { None };
                match order(ac).cmp(&order(bc)) { Ordering::Equal => {}, other => return other }
                if ac.is_some() { ai += 1; }
                if bc.is_some() { bi += 1; }
            }
            a = &a[ai..]; b = &b[bi..];
            let an = a.iter().take_while(|c| c.is_ascii_digit()).count();
            let bn = b.iter().take_while(|c| c.is_ascii_digit()).count();
            let az = a[..an].iter().position(|c| *c != b'0').unwrap_or(an);
            let bz = b[..bn].iter().position(|c| *c != b'0').unwrap_or(bn);
            match (an - az).cmp(&(bn - bz)) {
                Ordering::Equal => match a[az..an].cmp(&b[bz..bn]) { Ordering::Equal => {}, other => return other },
                other => return other,
            }
            a = &a[an..]; b = &b[bn..];
        }
        Ordering::Equal
    }
    let (ae, a) = split_epoch(a); let (be, b) = split_epoch(b);
    match ae.cmp(&be) { Ordering::Equal => {}, other => return other }
    let (au, ar) = a.rsplit_once('-').unwrap_or((a, "0"));
    let (bu, br) = b.rsplit_once('-').unwrap_or((b, "0"));
    match part_cmp(au.as_bytes(), bu.as_bytes()) { Ordering::Equal => part_cmp(ar.as_bytes(), br.as_bytes()), other => other }
}

fn dependency_matches(dep: &Dependency, control: &Control) -> bool {
    if !dep.enabled || dep.name != control.package
        || (!control.architecture.is_empty() && control.architecture != "all" && control.architecture != "arm64")
    { return false; }
    match &dep.relation {
        None => true,
        Some((relation, wanted)) => {
            let order = deb_version_cmp(&control.version, wanted);
            match relation {
                Relation::Less => order.is_lt(),
                Relation::LessEqual => !order.is_gt(),
                Relation::Equal => order.is_eq(),
                Relation::GreaterEqual => !order.is_lt(),
                Relation::Greater => order.is_gt(),
            }
        }
    }
}

pub(crate) fn already_installed(wanted: &Control, installed: &[Control]) -> bool {
    let exact = Dependency {
        name: wanted.package.clone(),
        relation: Some((Relation::GreaterEqual, wanted.version.clone())),
        enabled: true,
    };
    installed.iter().any(|c| dependency_matches(&exact, c))
}

#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// Sanitized relative path (no leading `/`, no `..`).
    pub(crate) path: String,
    pub(crate) size: usize,
    pub(crate) mode: u32,
    pub(crate) is_dir: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PkgInfo {
    /// "deb" | "tar.gz" | "tar.xz" | "tar"
    pub(crate) format: &'static str,
    pub(crate) control: Option<Control>,
    pub(crate) entries: Vec<Entry>,
    /// Entries refused for safety/support reasons, with reasons.
    pub(crate) skipped: Vec<String>,
    pub(crate) total_bytes: usize,
}

/// Inspect a package: parse structure + metadata + entry list
/// without extracting (payloads are still decompressed and
/// validated, just not handed to a sink).
pub(crate) fn inspect(bytes: &[u8]) -> Res<PkgInfo> {
    process(bytes, None)
}

/// Extract a package: like `inspect`, plus each regular file is
/// passed to `sink(sanitized_relative_path, contents)`.
pub(crate) fn extract(
    bytes: &[u8],
    sink: &mut dyn FnMut(&str, &[u8]),
) -> Res<PkgInfo> {
    process(bytes, Some(sink))
}

fn decode_zstd(bytes: &[u8], limit: usize) -> Res<Vec<u8>> {
    zstd_codec::Decoder::new().decode_to_vec(bytes, limit)
        .map_err(|_| String::from("invalid, unsupported or oversized zstd stream"))
}

fn process(bytes: &[u8], sink: Option<&mut dyn FnMut(&str, &[u8])>) -> Res<PkgInfo> {
    if bytes.len() > MAX_PACKAGE {
        return Err(format!("package too large ({} bytes, limit {})", bytes.len(), MAX_PACKAGE));
    }
    if bytes.starts_with(b"!<arch>\n") {
        process_deb(bytes, sink)
    } else if bytes.starts_with(&[0x1f, 0x8b]) {
        let tar = inflate::gunzip(bytes, MAX_TAR)
            .map_err(|e| format!("gzip: {}", strip_prefix(&e, "gzip: ")))?;
        let mut info = PkgInfo {
            format: "tar.gz",
            control: None,
            entries: Vec::new(),
            skipped: Vec::new(),
            total_bytes: 0,
        };
        process_tar(&tar, &mut info, sink)?;
        Ok(info)
    } else if bytes.starts_with(&xz::MAGIC) {
        let tar = xz::unxz(bytes, MAX_TAR)?;
        let mut info = PkgInfo {
            format: "tar.xz",
            control: None,
            entries: Vec::new(),
            skipped: Vec::new(),
            total_bytes: 0,
        };
        process_tar(&tar, &mut info, sink)?;
        Ok(info)
    } else if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        let tar = decode_zstd(bytes, MAX_TAR)?;
        let mut info = PkgInfo { format: "tar.zst", control: None, entries: Vec::new(), skipped: Vec::new(), total_bytes: 0 };
        process_tar(&tar, &mut info, sink)?;
        Ok(info)
    } else if bytes.len() >= 512 && &bytes[257..262] == b"ustar" {
        let mut info = PkgInfo {
            format: "tar",
            control: None,
            entries: Vec::new(),
            skipped: Vec::new(),
            total_bytes: 0,
        };
        process_tar(bytes, &mut info, sink)?;
        Ok(info)
    } else {
        Err(String::from(
            "not a .deb, .tar.gz, .tar.xz, .tar.zst or .tar (bad magic; try `file <name>`)",
        ))
    }
}

fn strip_prefix<'a>(s: &'a str, p: &str) -> &'a str {
    s.strip_prefix(p).unwrap_or(s)
}

// ---------------------------------------------------------------------
// ar archive (the .deb container)

struct ArMember<'a> {
    name: String,
    data: &'a [u8],
}

fn parse_ar(bytes: &[u8]) -> Res<Vec<ArMember<'_>>> {
    let mut members = Vec::new();
    let mut long_names: &[u8] = b"";
    let mut pos = 8usize; // "!<arch>\n"
    while pos < bytes.len() {
        // Tolerate trailing newline padding some tools append.
        if bytes[pos..].iter().all(|&b| b == b'\n') {
            break;
        }
        let hdr = bytes
            .get(pos..pos + 60)
            .ok_or_else(|| String::from("ar: truncated member header"))?;
        if &hdr[58..60] != b"`\n" {
            return Err(String::from("ar: bad member header magic"));
        }
        let size_str = core::str::from_utf8(&hdr[48..58])
            .map_err(|_| String::from("ar: non-UTF8 member size"))?
            .trim();
        let size: usize = size_str
            .parse()
            .map_err(|_| format!("ar: bad member size {:?}", size_str))?;
        let data = bytes
            .get(pos + 60..pos + 60 + size)
            .ok_or_else(|| String::from("ar: member data overruns archive"))?;
        let raw_name = core::str::from_utf8(&hdr[0..16])
            .map_err(|_| String::from("ar: non-UTF8 member name"))?
            .trim_end();
        if raw_name == "//" {
            // GNU long-name string table for later "/<offset>" names.
            long_names = data;
        } else if raw_name == "/" {
            // Symbol table (static libraries); not in .debs, ignore.
        } else {
            let name = if let Some(off) = raw_name.strip_prefix('/') {
                let off: usize = off
                    .parse()
                    .map_err(|_| String::from("ar: bad long-name offset"))?;
                let tail = long_names
                    .get(off..)
                    .ok_or_else(|| String::from("ar: long-name offset out of range"))?;
                let end = tail.iter().position(|&b| b == b'\n').unwrap_or(tail.len());
                String::from_utf8_lossy(&tail[..end])
                    .trim_end_matches('/')
                    .to_string()
            } else {
                // System V names end with '/'; BSD "#1/<len>" is not
                // produced by dpkg and is rejected by name mismatch
                // downstream (debian-binary check) rather than parsed.
                raw_name.trim_end_matches('/').to_string()
            };
            members.push(ArMember { name, data });
        }
        pos += 60 + size + (size & 1); // odd sizes padded with '\n'
        if members.len() > 64 {
            return Err(String::from("ar: too many members"));
        }
    }
    Ok(members)
}

/// A control/data member: `control.tar`, `control.tar.gz`, or an
/// unsupported compression we name honestly instead of failing
/// with a tar parse error.
enum TarMember<'a> {
    Plain(&'a [u8]),
    Gzip(&'a [u8]),
    Xz(&'a [u8]),
    Zstd(&'a [u8]),
    Unsupported(String),
}

fn find_tar_member<'a>(members: &[ArMember<'a>], base: &str) -> Option<TarMember<'a>> {
    for m in members {
        if m.name == format!("{}.tar", base) {
            return Some(TarMember::Plain(m.data));
        }
        if m.name == format!("{}.tar.gz", base) {
            return Some(TarMember::Gzip(m.data));
        }
        if m.name == format!("{}.tar.xz", base) {
            return Some(TarMember::Xz(m.data));
        }
        if m.name == format!("{}.tar.zst", base) || m.name == format!("{}.tar.zstd", base) {
            return Some(TarMember::Zstd(m.data));
        }
        if let Some(rest) = m.name.strip_prefix(&format!("{}.tar.", base)) {
            return Some(TarMember::Unsupported(rest.to_string()));
        }
    }
    None
}

fn member_tar_bytes<'a>(m: TarMember<'a>, what: &str) -> Res<alloc::borrow::Cow<'a, [u8]>> {
    match m {
        TarMember::Plain(d) => {
            if d.len() > MAX_TAR {
                Err(format!("{} tar too large ({} bytes, limit {})", what, d.len(), MAX_TAR))
            } else {
                Ok(alloc::borrow::Cow::Borrowed(d))
            }
        }
        TarMember::Gzip(d) => inflate::gunzip(d, MAX_TAR)
            .map(alloc::borrow::Cow::Owned)
            .map_err(|e| format!("{}: {}", what, e)),
        TarMember::Xz(d) => xz::unxz(d, MAX_TAR)
            .map(alloc::borrow::Cow::Owned)
            .map_err(|e| format!("{}: {}", what, e)),
        TarMember::Zstd(d) => decode_zstd(d, MAX_TAR)
            .map(alloc::borrow::Cow::Owned)
            .map_err(|e| format!("{}: {}", what, e)),
        TarMember::Unsupported(ext) => Err(format!(
            "{}.tar.{}: {} compression not supported (supported: plain, gzip, xz, zstd)",
            what, ext, ext
        )),
    }
}

fn process_deb(bytes: &[u8], sink: Option<&mut dyn FnMut(&str, &[u8])>) -> Res<PkgInfo> {
    let members = parse_ar(bytes)?;
    let version = members
        .iter()
        .find(|m| m.name == "debian-binary")
        .ok_or_else(|| String::from("ar archive but not a .deb (no debian-binary member)"))?;
    let version = String::from_utf8_lossy(version.data);
    let version = version.trim();
    if !version.starts_with("2.") {
        return Err(format!("unsupported debian-binary version {:?}", version));
    }
    // Control metadata (optional in theory, always present in
    // practice; a missing control.tar is reported, not fatal).
    let mut control = None;
    let mut skipped = Vec::new();
    match find_tar_member(&members, "control") {
        Some(m) => {
            let tar = member_tar_bytes(m, "control")?;
            control = Some(parse_control_tar(&tar)?);
        }
        None => skipped.push(String::from("no control.tar member (no metadata)")),
    }
    let data = find_tar_member(&members, "data")
        .ok_or_else(|| String::from(".deb has no data.tar member"))?;
    let tar = member_tar_bytes(data, "data")?;
    let mut info = PkgInfo {
        format: "deb",
        control,
        entries: Vec::new(),
        skipped,
        total_bytes: 0,
    };
    process_tar(&tar, &mut info, sink)?;
    Ok(info)
}

/// Find `./control` (or `control`) inside control.tar and parse
/// the RFC822-ish fields. Continuation lines (leading space) are
/// folded into Description only as its first line; we keep the
/// fields the shell reports.
fn parse_control_tar(tar: &[u8]) -> Res<Control> {
    let mut found: Option<Vec<u8>> = None;
    let mut probe = PkgInfo {
        format: "tar",
        control: None,
        entries: Vec::new(),
        skipped: Vec::new(),
        total_bytes: 0,
    };
    process_tar(tar, &mut probe, Some(&mut |path, data| {
        if path == "control" {
            found = Some(data.to_vec());
        }
    }))?;
    let raw = found.ok_or_else(|| String::from("control.tar has no control file"))?;
    let text = String::from_utf8_lossy(&raw);
    let mut c = Control::default();
    let mut previous = "";
    for line in text.lines() {
        if line.starts_with([' ', '\t']) {
            let continuation = line.trim();
            match previous {
                "Depends" => { c.depends.push(' '); c.depends.push_str(continuation); }
                "Pre-Depends" => { c.pre_depends.push(' '); c.pre_depends.push_str(continuation); }
                _ => {}
            }
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim().to_string();
            previous = key.trim();
            match previous {
                "Package" => c.package = value,
                "Version" => c.version = value,
                "Architecture" => c.architecture = value,
                "Depends" => c.depends = value,
                "Pre-Depends" => c.pre_depends = value,
                "Maintainer" => c.maintainer = value,
                "Description" => c.description = value,
                _ => {}
            }
        }
    }
    Ok(c)
}

/// Read the installed package registry's status stanzas.
pub(crate) fn parse_status(bytes: &[u8]) -> Res<Vec<Control>> {
    let text = core::str::from_utf8(bytes).map_err(|_| String::from("package status is not UTF-8"))?;
    let mut installed = Vec::new();
    for stanza in text.split("\n\n") {
        let mut control = Control::default();
        let mut status = String::new();
        let mut previous = "";
        for line in stanza.lines() {
            if line.starts_with([' ', '\t']) {
                let continuation = line.trim();
                match previous {
                    "Depends" => { control.depends.push(' '); control.depends.push_str(continuation); }
                    "Pre-Depends" => { control.pre_depends.push(' '); control.pre_depends.push_str(continuation); }
                    _ => {}
                }
                continue;
            }
            if let Some((key, value)) = line.split_once(':') {
                previous = key.trim();
                let value = value.trim();
                match previous {
                    "Package" => control.package = value.to_string(),
                    "Version" => control.version = value.to_string(),
                    "Architecture" => control.architecture = value.to_string(),
                    "Depends" => control.depends = value.to_string(),
                    "Pre-Depends" => control.pre_depends = value.to_string(),
                    "Status" => status = value.to_string(),
                    _ => {}
                }
            }
        }
        if status == "install ok installed" && !control.package.is_empty() {
            installed.push(control);
        }
    }
    Ok(installed)
}

pub(crate) fn status_record(control: &Control) -> String {
    let mut out = format!("Package: {}\nStatus: install ok installed\nVersion: {}\nArchitecture: {}\n",
        control.package, control.version, control.architecture);
    if !control.depends.is_empty() { out.push_str(&format!("Depends: {}\n", control.depends)); }
    if !control.pre_depends.is_empty() { out.push_str(&format!("Pre-Depends: {}\n", control.pre_depends)); }
    if !control.description.is_empty() { out.push_str(&format!("Description: {}\n", control.description)); }
    out.push('\n');
    out
}

/// Resolve Depends and Pre-Depends from already-installed packages and a
/// caller-supplied local package cache. Returns package indexes in
/// dependency-first order. Network fetching is intentionally outside this
/// resolver; a missing package names the cache path in its error.
pub(crate) fn resolve_order(
    packages: &[(String, Vec<u8>)],
    root: usize,
    installed: &[Control],
) -> Res<Vec<usize>> {
    if root >= packages.len() { return Err(String::from("root package index is invalid")); }
    let mut infos: Vec<Option<PkgInfo>> = Vec::with_capacity(packages.len());
    for (_, bytes) in packages { infos.push(inspect(bytes).ok()); }
    if infos[root].is_none() { return Err(String::from("root package is not a valid .deb or archive")); }
    let mut active = Vec::new();
    let mut done = Vec::new();
    let mut order = Vec::new();
    resolve_visit(root, packages, &infos, installed, &mut active, &mut done, &mut order)?;
    Ok(order)
}

fn resolve_visit(
    index: usize,
    packages: &[(String, Vec<u8>)],
    infos: &[Option<PkgInfo>],
    installed: &[Control],
    active: &mut Vec<usize>,
    done: &mut Vec<usize>,
    order: &mut Vec<usize>,
) -> Res<()> {
    if done.contains(&index) || active.contains(&index) { return Ok(()); }
    let info = infos[index].as_ref().ok_or_else(|| String::from("invalid package candidate"))?;
    let control = match info.control.as_ref() { Some(c) => c, None => { done.push(index); order.push(index); return Ok(()); } };
    if !control.architecture.is_empty() && control.architecture != "all" && control.architecture != "arm64" {
        return Err(format!("{} has unsupported architecture {}", control.package, control.architecture));
    }
    active.push(index);
    let mut field = String::new();
    if !control.pre_depends.is_empty() { field.push_str(&control.pre_depends); }
    if !control.depends.is_empty() {
        if !field.is_empty() { field.push_str(", "); }
        field.push_str(&control.depends);
    }
    for group in dependency_groups(&field)? {
        let enabled: Vec<&Dependency> = group.iter().filter(|d| d.enabled).collect();
        if enabled.is_empty() { continue; }
        let satisfied = enabled.iter().any(|dep| installed.iter().any(|c| dependency_matches(dep, c))
            || done.iter().chain(active.iter()).any(|i| infos[*i].as_ref().and_then(|p| p.control.as_ref()).is_some_and(|c| dependency_matches(dep, c))));
        if satisfied { continue; }
        let mut choice = None;
        for dep in &enabled {
            let mut best: Option<usize> = None;
            for (candidate, _) in packages.iter().enumerate() {
                if candidate == index || active.contains(&candidate) || done.contains(&candidate) { continue; }
                let Some(c) = infos[candidate].as_ref().and_then(|p| p.control.as_ref()) else { continue; };
                if !dependency_matches(dep, c) { continue; }
                if installed.iter().any(|old| old.package == c.package)
                    || done.iter().chain(active.iter()).any(|i| infos[*i].as_ref().and_then(|p| p.control.as_ref()).is_some_and(|old| old.package == c.package))
                { continue; }
                let replace = best.and_then(|i| infos[i].as_ref()?.control.as_ref())
                    .map(|old| deb_version_cmp(&c.version, &old.version).is_gt()).unwrap_or(true);
                if replace { best = Some(candidate); }
            }
            if best.is_some() { choice = best; break; }
        }
        if let Some(candidate) = choice {
            resolve_visit(candidate, packages, infos, installed, active, done, order)?;
        } else {
            let names = enabled.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(" | ");
            return Err(format!("unresolved dependency: {} (stage a matching .deb in /var/cache/parsa/debs/)", names));
        }
    }
    active.pop();
    done.push(index);
    order.push(index);
    Ok(())
}

// ---------------------------------------------------------------------
// tar (ustar)

/// Sanitize an archive path to a relative path safe to install
/// under a prefix. Absolute and `./` prefixes are stripped;
/// `..` components, backslashes, control characters and empty
/// results are rejected with a reason.
fn sanitize(raw: &str) -> Result<String, String> {
    if raw.len() > MAX_PATH {
        return Err(format!("{:?}: path too long", raw));
    }
    if raw.contains('\\') || raw.chars().any(|c| (c as u32) < 0x20) {
        return Err(format!("{:?}: illegal characters in path", raw));
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in raw.split('/') {
        match part {
            "" | "." => {} // leading '/', '//', './' all collapse away
            ".." => return Err(format!("{:?}: path traversal (..) rejected", raw)),
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return Err(format!("{:?}: empty path after sanitizing", raw));
    }
    Ok(parts.join("/"))
}

fn octal(field: &[u8]) -> Res<u64> {
    // GNU base-256: high bit of first byte set, big-endian binary.
    if field.first().map(|b| b & 0x80 != 0).unwrap_or(false) {
        let mut v: u64 = (field[0] & 0x7f) as u64;
        for &b in &field[1..] {
            v = v
                .checked_mul(256)
                .and_then(|v| v.checked_add(b as u64))
                .ok_or_else(|| String::from("tar: numeric field overflow"))?;
        }
        return Ok(v);
    }
    let s = core::str::from_utf8(field)
        .map_err(|_| String::from("tar: non-UTF8 numeric field"))?
        .trim_matches(|c| c == ' ' || c == '\0');
    if s.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(s, 8).map_err(|_| format!("tar: bad octal field {:?}", s))
}

fn header_str(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn checksum_ok(block: &[u8]) -> bool {
    let stored = match octal(&block[148..156]) {
        Ok(v) => v,
        Err(_) => return false,
    };
    let mut unsigned: u64 = 0;
    let mut signed: i64 = 0;
    for (i, &b) in block.iter().enumerate() {
        let b = if (148..156).contains(&i) { b' ' } else { b };
        unsigned += b as u64;
        signed += b as i8 as i64;
    }
    stored == unsigned || stored as i64 == signed
}

fn process_tar(
    tar: &[u8],
    info: &mut PkgInfo,
    mut sink: Option<&mut dyn FnMut(&str, &[u8])>,
) -> Res<()> {
    let mut pos = 0usize;
    let mut long_name: Option<String> = None; // GNU 'L' / pax 'x' override
    let mut zero_blocks = 0;
    loop {
        let block = match tar.get(pos..pos + 512) {
            Some(b) => b,
            None => {
                if pos >= tar.len() {
                    break; // clean EOF (some tars omit end blocks)
                }
                return Err(String::from("tar: truncated header block"));
            }
        };
        if block.iter().all(|&b| b == 0) {
            zero_blocks += 1;
            pos += 512;
            if zero_blocks >= 2 {
                break;
            }
            continue;
        }
        zero_blocks = 0;
        if &block[257..262] != b"ustar" {
            return Err(String::from("tar: bad ustar magic"));
        }
        if !checksum_ok(block) {
            return Err(String::from("tar: header checksum mismatch"));
        }
        let size = octal(&block[124..136])? as usize;
        let mode = octal(&block[100..108])? as u32;
        let typeflag = block[156];
        let data_start = pos + 512;
        let data = tar
            .get(data_start..data_start + size)
            .ok_or_else(|| String::from("tar: file data overruns archive"))?;
        // Path: pax/GNU override wins, else prefix + '/' + name.
        let raw_path = match long_name.take() {
            Some(p) => p,
            None => {
                let name = header_str(&block[0..100]);
                let prefix = header_str(&block[345..500]);
                if prefix.is_empty() {
                    name
                } else {
                    format!("{}/{}", prefix, name)
                }
            }
        };
        match typeflag {
            b'L' => {
                // GNU longname: data is the next entry's path.
                long_name = Some(header_str(data));
            }
            b'x' => {
                // pax extended header: "<len> path=<value>\n" records.
                let text = String::from_utf8_lossy(data);
                for rec in text.split('\n') {
                    if let Some((_, kv)) = rec.split_once(' ') {
                        if let Some(p) = kv.strip_prefix("path=") {
                            long_name = Some(p.to_string());
                        }
                    }
                }
            }
            b'g' => {} // pax global header: nothing we honor
            b'5' => {
                // Directory: recorded (implicit in ramfs), not written.
                match sanitize(&raw_path) {
                    Ok(path) => info.entries.push(Entry { path, size: 0, mode, is_dir: true }),
                    Err(e) => info.skipped.push(e),
                }
            }
            b'0' | 0 => {
                match sanitize(&raw_path) {
                    Ok(path) => {
                        if info.entries.len() >= MAX_ENTRIES {
                            return Err(format!("too many entries (limit {})", MAX_ENTRIES));
                        }
                        if info.total_bytes + size > MAX_TOTAL {
                            return Err(format!(
                                "extracted payload too large (limit {} bytes)",
                                MAX_TOTAL
                            ));
                        }
                        info.total_bytes += size;
                        if let Some(s) = sink.as_deref_mut() {
                            s(&path, data);
                        }
                        info.entries.push(Entry { path, size, mode, is_dir: false });
                    }
                    Err(e) => info.skipped.push(e),
                }
            }
            b'1' | b'2' => {
                let kind = if typeflag == b'1' { "hardlink" } else { "symlink" };
                info.skipped.push(format!(
                    "{:?}: {} not created (links are refused)",
                    raw_path, kind
                ));
            }
            other => {
                info.skipped.push(format!(
                    "{:?}: unsupported tar type '{}' skipped",
                    raw_path, other as char
                ));
            }
        }
        pos = data_start + size.div_ceil(512) * 512;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    const DEB_ZST: &[u8] = include_bytes!("../../../../apps/packages/hello-parsa-zst.deb");

    /// Build one ustar header+data entry (host-test fixture).
    fn tar_entry(name: &str, data: &[u8], typeflag: u8, mode: u32) -> Vec<u8> {
        let mut b = vec![0u8; 512];
        b[..name.len()].copy_from_slice(name.as_bytes());
        let put = |b: &mut [u8], off: usize, len: usize, val: u64| {
            let s = format!("{:0width$o}\0", val, width = len - 1);
            b[off..off + len].copy_from_slice(s.as_bytes());
        };
        put(&mut b, 100, 8, mode as u64);
        put(&mut b, 108, 8, 0);
        put(&mut b, 116, 8, 0);
        put(&mut b, 124, 12, data.len() as u64);
        put(&mut b, 136, 12, 0);
        b[148..156].copy_from_slice(b"        ");
        b[156] = typeflag;
        b[257..263].copy_from_slice(b"ustar\0");
        b[263..265].copy_from_slice(b"00");
        let sum: u64 = b.iter().map(|&x| x as u64).sum();
        let s = format!("{:06o}\0 ", sum);
        b[148..156].copy_from_slice(s.as_bytes());
        b.extend_from_slice(data);
        while b.len() % 512 != 0 {
            b.push(0);
        }
        b
    }

    fn tar_of(entries: Vec<Vec<u8>>) -> Vec<u8> {
        let mut t: Vec<u8> = entries.concat();
        t.extend_from_slice(&[0u8; 1024]);
        t
    }

    fn ar_member(name: &str, data: &[u8]) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(format!("{:<16}", format!("{}/", name)).as_bytes());
        b.extend_from_slice(b"0           0     0     100644  ");
        b.extend_from_slice(format!("{:<10}", data.len()).as_bytes());
        b.extend_from_slice(b"`\n");
        b.extend_from_slice(data);
        if data.len() % 2 == 1 {
            b.push(b'\n');
        }
        b
    }

    fn test_deb(name: &str, version: &str, depends: &str) -> Vec<u8> {
        let control = format!("Package: {}\nVersion: {}\nArchitecture: arm64\nDepends: {}\n", name, version, depends);
        let control_tar = tar_of(vec![tar_entry("./control", control.as_bytes(), b'0', 0o644)]);
        let data_tar = tar_of(vec![tar_entry("./usr/share/test/payload", name.as_bytes(), b'0', 0o644)]);
        let mut deb = b"!<arch>\n".to_vec();
        deb.extend(ar_member("debian-binary", b"2.0\n"));
        deb.extend(ar_member("control.tar", &control_tar));
        deb.extend(ar_member("data.tar", &data_tar));
        deb
    }

    #[test]
    fn dependency_parser_and_debian_versions() {
        let groups = dependency_groups("liba:any (>= 1.2~rc1) | libb, libc6 [arm64]").unwrap();
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 2);
        assert_eq!(groups[0][0].name, "liba");
        assert_eq!(groups[0][0].relation.as_ref().unwrap().1, "1.2~rc1");
        assert!(groups[1][0].enabled);
        assert!(dependency_groups("libc6 [amd64]").unwrap()[0].iter().all(|d| !d.enabled));
        assert!(deb_version_cmp("1.2~rc1-1", "1.2-1").is_lt());
        assert!(deb_version_cmp("2:1.0", "1:99.0").is_gt());
        assert!(deb_version_cmp("1.0-10", "1.0-2").is_gt());
    }

    #[test]
    fn dependency_resolution_orders_local_debs_and_checks_versions() {
        let root = test_deb("demo", "1.0", "missing-runtime | runtime (>= 2.0)");
        let too_old = test_deb("runtime", "1.9", "");
        let good = test_deb("runtime", "2.1", "");
        let packages = vec![
            ("/demo.deb".to_string(), root.clone()),
            ("/cache/runtime-old.deb".to_string(), too_old),
            ("/cache/runtime.deb".to_string(), good),
        ];
        assert_eq!(resolve_order(&packages, 0, &[]).unwrap(), vec![2, 0]);
        let installed = vec![Control { package: "runtime".into(), version: "2.0".into(), architecture: "arm64".into(), ..Control::default() }];
        assert_eq!(resolve_order(&packages, 0, &installed).unwrap(), vec![0]);
        let missing = vec![("/demo.deb".to_string(), root)];
        assert!(resolve_order(&missing, 0, &[]).unwrap_err().contains("/var/cache/parsa/debs/"));
    }

    #[test]
    fn installed_status_round_trips_dependency_fields() {
        let c = Control { package: "demo".into(), version: "1.0".into(), architecture: "arm64".into(), depends: "runtime (>= 2)".into(), ..Control::default() };
        let status = status_record(&c);
        let parsed = parse_status(status.as_bytes()).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].package, "demo");
        assert_eq!(parsed[0].depends, "runtime (>= 2)");
    }

    #[test]
    fn tar_extract_and_traversal_rejection() {
        let tar = tar_of(vec![
            tar_entry("./usr/bin/hello", b"ELF!", b'0', 0o755),
            tar_entry("/etc/passwd", b"root", b'0', 0o644),
            tar_entry("../evil.txt", b"pwn", b'0', 0o644),
            tar_entry("a/../../evil2", b"pwn", b'0', 0o644),
            tar_entry("link", b"", b'2', 0o777),
            tar_entry("docs/", b"", b'5', 0o755),
        ]);
        let mut got: Vec<(String, Vec<u8>)> = Vec::new();
        let info = extract(&tar, &mut |p, d| got.push((p.to_string(), d.to_vec()))).unwrap();
        assert_eq!(info.format, "tar");
        // Absolute path sanitized to relative; traversal + symlink refused.
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "usr/bin/hello");
        assert_eq!(got[1].0, "etc/passwd");
        assert_eq!(info.skipped.len(), 3);
        assert!(info.skipped.iter().any(|s| s.contains("traversal")));
        assert!(info.skipped.iter().any(|s| s.contains("symlink")));
        assert_eq!(info.total_bytes, 8);
        // inspect lists without extracting.
        let listed = inspect(&tar).unwrap();
        assert_eq!(listed.entries.len(), 3); // 2 files + 1 dir
    }

    #[test]
    fn deb_uncompressed_members_and_control() {
        let control = tar_of(vec![tar_entry(
            "./control",
            b"Package: hello-parsa\nVersion: 1.0\nArchitecture: arm64\nDepends: libc6 (>= 2.36)\nDescription: hi\n more\n",
            b'0',
            0o644,
        )]);
        let data = tar_of(vec![tar_entry("./usr/bin/hello", b"ELF!", b'0', 0o755)]);
        let mut deb = b"!<arch>\n".to_vec();
        deb.extend(ar_member("debian-binary", b"2.0\n"));
        deb.extend(ar_member("control.tar", &control));
        deb.extend(ar_member("data.tar", &data));
        let mut got = Vec::new();
        let info = extract(&deb, &mut |p, d| got.push((p.to_string(), d.to_vec()))).unwrap();
        assert_eq!(info.format, "deb");
        let c = info.control.unwrap();
        assert_eq!(c.package, "hello-parsa");
        assert_eq!(c.version, "1.0");
        assert_eq!(c.architecture, "arm64");
        assert_eq!(c.depends, "libc6 (>= 2.36)");
        assert_eq!(got, vec![("usr/bin/hello".to_string(), b"ELF!".to_vec())]);
    }

    fn unhex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    #[test]
    fn deb_xz_members_and_tar_xz() {
        // control.tar.xz / data.tar.xz generated with python3
        // tarfile (ustar) + lzma FORMAT_XZ preset 6, CRC64 check
        // (the real distro .deb combination, milestone 23).
        let control_xz = unhex(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e027ff00a85d00170bc8e7d9e5d1c3d5957d42dbdc0e5c6cd45912f2156c413517833ccc9093fae368d60b640473554b3bb00a4d9cd5b5d3e4660b8031998930322b692df0435e300dd16430f45e266e4c4cd8e1792c7acabb29990198eff1bb8669597759305b5c3006aad946e048b06defc2e0e6d736054b6f17c2572cf3f8eb3c57011e93f68ee40fdd58db50d4b58730b3ed072bac16529e10d9544d3a318a566522872de16bfc301d130908000085461f4cee63ae870001c401805000004439a9f5b1c467fb020000000004595a",
        );
        let data_xz = unhex(
            "fd377a585a000004e6d6b4460200210116000000742fe5a3e027ff009b5d00170bcb2789f2ed0804f078eb748cec110cb39100ad5c97c180dbf67c5540e08e623c337a9c9a3ca19ee64333a8780d5a4f3c313fed22441505a2c59c4fb5a9362dbd0196708093f3d83aab8e1f626d9af40e5534049deda1332b10206e322c82ec7378aca674847edbd80467c0b9b84cd5ea698f43703c435b91e2a668d45a924d82ad936465a9628cb25441a23cbf13502c163679849839355f000000475d29da23a471c30001b701805000002b461f78b1c467fb020000000004595a",
        );
        let mut deb = b"!<arch>\n".to_vec();
        deb.extend(ar_member("debian-binary", b"2.0\n"));
        deb.extend(ar_member("control.tar.xz", &control_xz));
        deb.extend(ar_member("data.tar.xz", &data_xz));
        let mut got = Vec::new();
        let info = extract(&deb, &mut |p, d| got.push((p.to_string(), d.to_vec()))).unwrap();
        assert_eq!(info.format, "deb");
        let c = info.control.unwrap();
        assert_eq!(c.package, "hello-parsa-xz");
        assert_eq!(c.version, "2.0");
        assert_eq!(
            got,
            vec![
                ("usr/bin/hello".to_string(), b"ELF!".to_vec()),
                ("usr/share/doc/readme.txt".to_string(), b"xz readme\n".to_vec()),
            ]
        );
        // Top-level .tar.xz detected by XZ magic.
        let info = inspect(&data_xz).unwrap();
        assert_eq!(info.format, "tar.xz");
        assert_eq!(info.entries.len(), 2);
    }

    #[test]
    fn zstd_deb_top_level_and_bounds() {
        let members = parse_ar(DEB_ZST).unwrap();
        let data = members.iter().find(|m| m.name == "data.tar.zst").unwrap().data;
        let top_level = inspect(data).unwrap();
        assert_eq!(top_level.format, "tar.zst");
        assert!(!top_level.entries.is_empty());
        assert!(decode_zstd(data, 1).is_err(), "decoded output cap must be enforced");
        assert!(decode_zstd(b"not a zstd frame", MAX_TAR).is_err());
    }

    #[test]
    fn deb_corrupt_xz_and_unsupported_compression() {
        // Corrupt xz payload: honest xz error, not a tar error.
        let mut deb = b"!<arch>\n".to_vec();
        deb.extend(ar_member("debian-binary", b"2.0\n"));
        deb.extend(ar_member("data.tar.xz", b"\xfd7zXZ\0junkjunkjunk"));
        let e = inspect(&deb).unwrap_err();
        assert!(e.contains("xz"), "{}", e);
        // bzip2 remains unsupported.
        for ext in ["bz2"] {
            let mut deb = b"!<arch>\n".to_vec();
            deb.extend(ar_member("debian-binary", b"2.0\n"));
            deb.extend(ar_member(&format!("data.tar.{}", ext), b"junk"));
            let e = inspect(&deb).unwrap_err();
            assert!(e.contains(ext) && e.contains("not supported"), "{}", e);
        }
        // ar but not a deb; garbage; truncated tar.
        let mut ar = b"!<arch>\n".to_vec();
        ar.extend(ar_member("foo.o", b"obj"));
        assert!(inspect(&ar).unwrap_err().contains("not a .deb"));
        assert!(inspect(b"hello world").is_err());
        let mut tar = tar_of(vec![tar_entry("a.txt", b"hi", b'0', 0o644)]);
        tar.truncate(513); // data overruns archive
        assert!(inspect(&tar).is_err());
        // Corrupt checksum.
        let mut tar = tar_of(vec![tar_entry("a.txt", b"hi", b'0', 0o644)]);
        tar[10] = b'X';
        assert!(inspect(&tar).unwrap_err().contains("checksum"));
    }

    #[test]
    fn sanitize_rules() {
        assert_eq!(sanitize("/usr/bin/x").unwrap(), "usr/bin/x");
        assert_eq!(sanitize("./a//b").unwrap(), "a/b");
        assert!(sanitize("../x").is_err());
        assert!(sanitize("a/../b").is_err());
        assert!(sanitize("/").is_err());
        assert!(sanitize("a\\b").is_err());
    }
}
