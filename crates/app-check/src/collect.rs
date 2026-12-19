//! Which files of a repository Claude reads, within a budget.

use std::path::{Path, PathBuf};

/// About 95,000 tokens of source: under the 100,000-token prompt above which
/// Claude Haiku 5.5 costs five times as much.
pub const BUDGET: usize = 380_000;
/// A single file larger than this is listed but not read.
const MAX_FILE: usize = 300_000;

/// Text in Rust code that touches the network, other programs, the file
/// system outside the app's own data, or hides what it does.
const RISKY: [&str; 34] = [
    "Command::new",
    "process::Command",
    "std::net",
    "TcpStream",
    "UdpSocket",
    "reqwest",
    "ureq",
    "hyper",
    "curl",
    "include_bytes!",
    "include_str!",
    "base64",
    "from_utf8",
    "unsafe",
    "libc::",
    "dlopen",
    "libloading",
    "env::var",
    "home_dir",
    ".ssh",
    "autostart",
    "crontab",
    "LaunchAgents",
    "CurrentVersion\\\\Run",
    "set_permissions",
    "ptrace",
    "self_update",
    "download",
    "upload",
    "webhook",
    "keyring",
    "cookies",
    "wallet",
    "xor",
];

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum Priority {
    /// Runs at build or install time, or says how releases are built.
    Build,
    /// A procedural macro: runs inside the compiler.
    Macro,
    /// Rust code with some of [`RISKY`].
    Risky(std::cmp::Reverse<usize>),
    Other,
}

#[derive(Debug)]
pub struct File {
    pub path: String,
    pub text: String,
    pub priority: Priority,
}

pub struct Collected {
    pub files: Vec<File>,
    /// Files that matter which did not fit or could not be read.
    pub missed: Vec<String>,
    /// Ordinary Rust files left out to stay in budget.
    pub left_out: usize,
}

pub fn collect(root: &Path) -> Collected {
    let mut paths = Vec::new();
    walk(root, root, &mut paths);
    let macro_dirs = macro_dirs(root, &paths);
    let mut found = Vec::new();
    let mut missed = Vec::new();
    for rel in paths {
        let name = rel.to_string_lossy().replace('\\', "/");
        let Some(priority) = priority(&rel, &macro_dirs) else {
            continue;
        };
        match std::fs::read(root.join(&rel)) {
            Ok(bytes) if bytes.len() > MAX_FILE => {
                if priority != Priority::Other {
                    missed.push(format!("{name} (too large)"));
                }
            }
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => {
                    let priority = match priority {
                        Priority::Other if name.ends_with(".rs") => {
                            let hits = RISKY.iter().filter(|r| text.contains(*r)).count();
                            if hits > 0 {
                                Priority::Risky(std::cmp::Reverse(hits))
                            } else {
                                Priority::Other
                            }
                        }
                        p => p,
                    };
                    found.push(File {
                        path: name,
                        text,
                        priority,
                    });
                }
                Err(_) if priority != Priority::Other => missed.push(format!("{name} (not text)")),
                Err(_) => {}
            },
            Err(e) => missed.push(format!("{name} ({e})")),
        }
    }
    found.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.path.cmp(&b.path)));
    let mut used = 0;
    let mut files = Vec::new();
    let mut left_out = 0;
    for f in found {
        if used + f.text.len() > BUDGET {
            if f.priority == Priority::Other {
                left_out += 1;
            } else {
                missed.push(format!("{} (over the budget)", f.path));
            }
            continue;
        }
        used += f.text.len();
        files.push(f);
    }
    Collected {
        files,
        missed,
        left_out,
    }
}

/// The folders of proc-macro crates among `paths`.
pub fn macro_dirs(root: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
    paths
        .iter()
        .filter(|p| p.file_name().is_some_and(|n| n == "Cargo.toml"))
        .filter(|p| {
            std::fs::read_to_string(root.join(p)).is_ok_and(|t| {
                t.lines().any(|l| {
                    l.replace(' ', "").starts_with("proc-macro=true") || l.replace(' ', "") == "proc_macro=true"
                })
            })
        })
        .filter_map(|p| p.parent().map(Path::to_path_buf))
        .collect()
}

/// Every file under `dir`, relative to `root`, leaving out version control,
/// build output and dependencies kept in the repository.
pub fn walk(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let Ok(kind) = e.file_type() else { continue };
        if kind.is_symlink() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if kind.is_dir() {
            if matches!(name.as_str(), ".git" | "target" | "node_modules") {
                continue;
            }
            walk(root, &path, out);
        } else if let Ok(rel) = path.strip_prefix(root) {
            out.push(rel.to_path_buf());
        }
    }
}

/// How much a file matters, or `None` when it is not worth reading.
pub fn priority(rel: &Path, macro_dirs: &[PathBuf]) -> Option<Priority> {
    let name = rel.file_name()?.to_string_lossy().to_lowercase();
    let path = rel.to_string_lossy().replace('\\', "/").to_lowercase();
    let ext = rel
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let build = name == "build.rs"
        || name == "cargo.toml"
        || name == "makefile"
        || name == "justfile"
        || name.starts_with("rust-toolchain")
        || path.starts_with(".cargo/")
        || path.contains("/.cargo/")
        || (path.starts_with(".github/workflows/") && matches!(ext.as_str(), "yml" | "yaml"))
        || matches!(ext.as_str(), "sh" | "ps1" | "bash" | "bat" | "cmd")
        || name.starts_with("install");
    if build {
        return Some(Priority::Build);
    }
    if ext != "rs" {
        return None;
    }
    if macro_dirs.iter().any(|d| rel.starts_with(d)) {
        return Some(Priority::Macro);
    }
    Some(Priority::Other)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(files: &[(&str, &str)]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "app-check-{}-{}",
            std::process::id(),
            files.len() * 31 + files.first().map_or(0, |f| f.0.len())
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for (path, text) in files {
            let p = dir.join(path);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        }
        dir
    }

    #[test]
    fn build_scripts_and_macros_come_first_then_risky_code() {
        let dir = repo(&[
            ("Cargo.toml", "[package]\nname = \"tool\""),
            ("build.rs", "fn main() {}"),
            ("macros/Cargo.toml", "[lib]\nproc-macro = true"),
            ("macros/src/lib.rs", "// macro"),
            ("src/main.rs", "fn main() {}"),
            (
                "src/net.rs",
                "use std::net::TcpStream; fn f() { Command::new(\"sh\"); }",
            ),
            ("README.md", "# tool"),
            (".git/config", "[core]"),
            ("target/debug/x.rs", "fn x() {}"),
        ]);
        let c = collect(&dir);
        let order: Vec<&str> = c.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            order,
            [
                "Cargo.toml",
                "build.rs",
                "macros/Cargo.toml",
                "macros/src/lib.rs",
                "src/net.rs",
                "src/main.rs"
            ]
        );
        assert!(c.missed.is_empty() && c.left_out == 0);
        let _ = std::fs::remove_dir_all(dir);
    }
}
