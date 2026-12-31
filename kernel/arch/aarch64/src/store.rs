//! Milestone 30: App Store catalog (pure logic, host-tested).
//!
//! The catalog is a small tab-separated text file (`/etc/store/catalog.tsv`,
//! checked in as `apps/store/catalog.tsv`): name, title, version,
//! category, package path and description. The shell/GUI store
//! commands parse it, look up entries, search and format listing
//! lines; installing/removing is handled in `shell.rs` on top of the
//! existing package installer and ramfs.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub const CATALOG: &str = include_str!("../../../../apps/store/catalog.tsv");

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub title: String,
    pub version: String,
    pub category: String,
    pub package: String,
    pub description: String,
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-'))
}

/// Parse the tab-separated catalog: blank lines and `#` comments are
/// skipped; every other line needs six columns and a unique, valid
/// app name plus an absolute package path.
pub fn parse_catalog(text: &str) -> Result<Vec<Entry>, String> {
    let mut out: Vec<Entry> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() != 6 {
            return Err(format!(
                "catalog line {}: expected 6 tab-separated columns, got {}",
                idx + 1,
                cols.len()
            ));
        }
        let name = cols[0].trim();
        if !valid_name(name) {
            return Err(format!("catalog line {}: invalid app name {:?}", idx + 1, name));
        }
        let package = cols[4].trim();
        let remote = package.starts_with("http://");
        if (!package.starts_with('/') || package.len() < 2) && !remote {
            return Err(format!(
                "catalog line {}: package path must be absolute or an http:// URL",
                idx + 1
            ));
        }
        if out.iter().any(|e| e.name == name) {
            return Err(format!("catalog line {}: duplicate app {}", idx + 1, name));
        }
        out.push(Entry {
            name: name.to_string(),
            title: cols[1].trim().to_string(),
            version: cols[2].trim().to_string(),
            category: cols[3].trim().to_string(),
            package: package.to_string(),
            description: cols[5].trim().to_string(),
        });
    }
    Ok(out)
}

/// The built-in catalog (empty on a malformed file; the file is
/// checked by the host tests).
pub fn catalog() -> Vec<Entry> {
    parse_catalog(CATALOG).unwrap_or_default()
}

pub fn find<'a>(entries: &'a [Entry], name: &str) -> Option<&'a Entry> {
    entries.iter().find(|e| e.name == name)
}

/// Case-insensitive substring search over name, title, category and
/// description.
pub fn search<'a>(entries: &'a [Entry], term: &str) -> Vec<&'a Entry> {
    let t = term.trim().to_lowercase();
    entries
        .iter()
        .filter(|e| {
            e.name.contains(&t)
                || e.title.to_lowercase().contains(&t)
                || e.category.to_lowercase().contains(&t)
                || e.description.to_lowercase().contains(&t)
        })
        .collect()
}

/// One listing line: `name version [installed|available] (category) - title`.
pub fn line(entry: &Entry, installed: bool) -> String {
    format!(
        "{} {} {} ({}) - {}",
        entry.name,
        entry.version,
        if installed { "[installed]" } else { "[available]" },
        entry.category,
        entry.title
    )
}

/// Detail lines for `store info <name>`.
pub fn info_lines(entry: &Entry, installed: bool) -> Vec<String> {
    alloc::vec![
        format!("{} - {}", entry.name, entry.title),
        format!("  version: {}", entry.version),
        format!("  category: {}", entry.category),
        format!("  package: {}", entry.package),
        format!("  status: {}", if installed { "installed" } else { "not installed" }),
        format!("  {}", entry.description),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_catalog_parses() {
        let entries = parse_catalog(CATALOG).unwrap();
        assert!(entries.len() >= 4);
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"hello-parsa"));
        assert!(names.contains(&"hello-parsa-xz"));
        assert!(names.contains(&"hello-tar"));
        assert!(names.contains(&"parsa-runtime"));
        let hp = find(&entries, "hello-parsa").unwrap();
        assert_eq!(hp.version, "1.0");
        assert_eq!(hp.package, "/hello-parsa.deb");
        assert_eq!(hp.category, "Demos");
    }

    #[test]
    fn parse_errors_and_comments() {
        assert!(parse_catalog("# only a comment\n\n").unwrap().is_empty());
        assert!(parse_catalog("a\tb\tc\n").is_err());
        assert!(parse_catalog("Bad_Name\tt\t1\tC\t/x.deb\td\n").is_err());
        assert!(parse_catalog("ok\tt\t1\tC\trelative.deb\td\n").is_err());
        let dup = "ok\tt\t1\tC\t/x.deb\td\nok\tt\t1\tC\t/y.deb\td\n";
        assert!(parse_catalog(dup).is_err());
        let one = parse_catalog("ok\tTitle\t2.0\tTools\t/var/x.deb\tDoes things\n").unwrap();
        let remote = parse_catalog("rem\tRemote\t1.0\tDemos\thttp://10.0.2.2:18080/hello-remote.deb\tRemote app\n").unwrap();
        assert_eq!(remote[0].package, "http://10.0.2.2:18080/hello-remote.deb");
        assert!(parse_catalog("rem\tRemote\t1.0\tDemos\thttps://x/y.deb\tRemote\n").is_err());
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].title, "Title");
        assert_eq!(one[0].description, "Does things");
    }

    #[test]
    fn search_and_format() {
        let entries = catalog();
        assert_eq!(search(&entries, "xz").len(), 1);
        assert_eq!(search(&entries, "xz")[0].name, "hello-parsa-xz");
        assert_eq!(search(&entries, "DEMOS").len(), 3);
        assert_eq!(search(&entries, "runtime").len(), 2);
        assert_eq!(search(&entries, "libraries").len(), 1);
        assert!(search(&entries, "zzz-no-match").is_empty());
        let e = find(&entries, "hello-tar").unwrap();
        assert_eq!(
            line(e, false),
            "hello-tar 1.0 [available] (Demos) - Hello Tarball"
        );
        assert!(line(e, true).contains("[installed]"));
        let info = info_lines(e, true);
        assert!(info.iter().any(|l| l.contains("status: installed")));
        assert!(info.iter().any(|l| l.contains("package: /hello-tar.tar.gz")));
    }
}
