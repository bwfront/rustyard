//! Whether the programs an app ships were built from its source: every crate
//! a program was compiled with must be one the source's Cargo.lock files name.
//! It cannot see a change to the app's own code, only to what it is built with.

use crate::{BUILD, Check, Outcome};
use std::collections::BTreeSet;
use std::path::Path;

/// One `name@version`.
type Crate = String;

pub fn check(src: &Path, reports: &Path) -> Check {
    let locked = locked(src);
    if locked.is_empty() {
        return Check::new(
            BUILD,
            Outcome::Human,
            "No Cargo.lock at the release tag to compare the programs with.",
        );
    }
    let mut read = Vec::new();
    let mut unread = Vec::new();
    let mut found = BTreeSet::new();
    let mut entries: Vec<_> = std::fs::read_dir(reports)
        .map(|d| d.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    entries.sort();
    for path in entries {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut lines = text.lines();
        let Some(name) = lines.next() else { continue };
        let rest: Vec<&str> = lines.collect();
        if rest.first() == Some(&"unread") {
            unread.push(name.to_string());
            continue;
        }
        let crates: BTreeSet<Crate> = rest.iter().filter_map(|l| parse(l)).collect();
        if crates.is_empty() {
            unread.push(name.to_string());
        } else {
            read.push(name.to_string());
            found.extend(crates);
        }
    }
    judge(&locked, &found, &read, &unread)
}

fn judge(locked: &BTreeSet<Crate>, found: &BTreeSet<Crate>, read: &[String], unread: &[String]) -> Check {
    if read.is_empty() {
        let why = if unread.is_empty() {
            "No downloaded program to compare with the source.".to_string()
        } else {
            format!(
                "Found no crate paths in {}: packed, or not readable without running it.",
                list(unread)
            )
        };
        return Check::new(BUILD, Outcome::Human, why);
    }
    let extra: Vec<&Crate> = found.iter().filter(|c| !locked.contains(*c)).collect();
    if !extra.is_empty() {
        let shown: Vec<&str> = extra.iter().take(8).map(|c| c.as_str()).collect();
        return Check::new(
            BUILD,
            Outcome::Human,
            format!(
                "The programs were built with crates the source's Cargo.lock does not name: {}{}.",
                shown.join(", "),
                if extra.len() > shown.len() { ", …" } else { "" }
            ),
        );
    }
    let mut detail = format!(
        "All {} crates in {} are in the source's Cargo.lock.",
        found.len(),
        list(read)
    );
    if !unread.is_empty() {
        detail.push_str(&format!(" Not readable: {}.", list(unread)));
    }
    Check::new(BUILD, Outcome::Pass, detail)
}

fn list(names: &[String]) -> String {
    let shown: Vec<String> = names.iter().take(4).map(|n| format!("`{}`", crate::plain(n))).collect();
    let more = names.len().saturating_sub(shown.len());
    if more > 0 {
        format!("{} and {more} more", shown.join(", "))
    } else {
        shown.join(", ")
    }
}

/// The crates Rust's standard library is built with. Its build puts them
/// under `/cargo/registry/<hash>/`, so they never appear in an app's lock.
const STD: &[&str] = &[
    "addr2line",
    "adler2",
    "cfg-if",
    "compiler-builtins",
    "dlmalloc",
    "fortanix-sgx-abi",
    "getopts",
    "gimli",
    "hashbrown",
    "hermit-abi",
    "libc",
    "memchr",
    "miniz-oxide",
    "object",
    "r-efi",
    "r-efi-alloc",
    "rustc-demangle",
    "std-detect",
    "unicode-width",
    "unwinding",
    "wasi",
];

/// `/serde_json-1.0.140/src/` as `serde-json@1.0.140`. A crate of the
/// standard library's own build is left out.
fn parse(path: &str) -> Option<Crate> {
    if let Some(rest) = path.strip_prefix("/cargo/registry/") {
        let c = parse(rest.split_once('/').map(|(_, r)| r)?)?;
        let name = c.split('@').next().unwrap_or_default();
        return (!STD.contains(&name)).then_some(c);
    }
    let inner = path.trim_matches(['/', '\\']);
    let dir = inner.strip_suffix("src")?.trim_end_matches(['/', '\\']);
    let dir = dir.rsplit(['/', '\\']).next()?;
    let at = dir
        .char_indices()
        .filter(|&(i, c)| c == '-' && dir[i + 1..].starts_with(|d: char| d.is_ascii_digit()))
        .map(|(i, _)| i)
        .next_back()?;
    let (name, version) = (&dir[..at], &dir[at + 1..]);
    (!name.is_empty()).then(|| key(name, version))
}

fn key(name: &str, version: &str) -> Crate {
    format!("{}@{version}", name.to_ascii_lowercase().replace('_', "-"))
}

/// Every package in every Cargo.lock in the source, outside build output.
fn locked(src: &Path) -> BTreeSet<Crate> {
    let mut out = BTreeSet::new();
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for e in entries.flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let name = e.file_name();
            if kind.is_dir() && !matches!(name.to_str(), Some(".git" | "target" | "node_modules")) {
                stack.push(e.path());
            } else if kind.is_file() && name == "Cargo.lock" {
                out.extend(packages(&std::fs::read_to_string(e.path()).unwrap_or_default()));
            }
        }
    }
    out
}

fn packages(lock: &str) -> Vec<Crate> {
    let mut out = Vec::new();
    let mut name = None;
    for line in lock.lines() {
        let line = line.trim();
        if line == "[[package]]" {
            name = None;
        } else if let Some(v) = value(line, "name") {
            name = Some(v);
        } else if let (Some(v), Some(n)) = (value(line, "version"), name.take()) {
            out.push(key(n, v));
        }
    }
    out
}

fn value<'a>(line: &'a str, field: &str) -> Option<&'a str> {
    line.strip_prefix(field)?
        .trim_start()
        .strip_prefix('=')?
        .trim()
        .strip_prefix('"')?
        .strip_suffix('"')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_paths_parse_on_every_system() {
        assert_eq!(parse("/serde_json-1.0.140/src/").as_deref(), Some("serde-json@1.0.140"));
        assert_eq!(
            parse("\\windows-sys-0.59.0\\src\\").as_deref(),
            Some("windows-sys@0.59.0")
        );
        assert_eq!(parse("/h2-0.4.10-alpha.1/src/").as_deref(), Some("h2@0.4.10-alpha.1"));
        assert_eq!(parse("/src/"), None);
        assert_eq!(parse("/cargo/registry/25cdd57fae9f0462/gimli-0.34.0/src/"), None);
        assert_eq!(
            parse("/cargo/registry/25cdd57fae9f0462/stealer-0.1.0/src/").as_deref(),
            Some("stealer@0.1.0")
        );
    }

    #[test]
    fn lock_files_list_their_packages() {
        let lock = "version = 4\n\n[[package]]\nname = \"serde_json\"\nversion = \"1.0.140\"\nsource = \"x\"\n\n[[package]]\nname = \"tool\"\nversion = \"0.1.0\"\n";
        assert_eq!(packages(lock), ["serde-json@1.0.140", "tool@0.1.0"]);
    }

    #[test]
    fn a_crate_the_lock_does_not_name_needs_a_maintainer() {
        let locked = BTreeSet::from(["serde@1.0.0".to_string()]);
        let read = vec!["tool.tar.gz".to_string()];
        let ok = BTreeSet::from(["serde@1.0.0".to_string()]);
        assert_eq!(judge(&locked, &ok, &read, &[]).outcome, Outcome::Pass);
        let bad = BTreeSet::from(["serde@1.0.0".to_string(), "stealer@0.1.0".to_string()]);
        let c = judge(&locked, &bad, &read, &[]);
        assert_eq!(c.outcome, Outcome::Human);
        assert!(c.detail.contains("stealer@0.1.0"));
        let none = judge(&locked, &BTreeSet::new(), &[], &["tool.dmg".to_string()]);
        assert_eq!(none.outcome, Outcome::Human);
    }
}
