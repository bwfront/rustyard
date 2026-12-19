//! Fixed rules for what malware in a Rust app usually looks like. Unlike the
//! source review, nothing in the source can argue them out of a finding, and
//! they cost nothing to run.

use crate::collect::{self, Priority};
use crate::{Check, FLAGS, Outcome};
use std::path::Path;

/// The largest file the rules read.
const MAX_FILE: u64 = 2_000_000;
/// A run of base64 or hex this long in Rust code is a hidden payload more
/// often than data a program needs.
const BLOB: usize = 2000;

/// Services that only catch requests: an app rarely has a reason to call one.
const EXFIL: &[&str] = &[
    "pastebin.com/raw",
    "webhook.site",
    "requestbin",
    "pipedream.net",
    "transfer.sh",
    "ngrok-free.app",
    "ngrok.io",
    "oast.fun",
    "interact.sh",
];

/// Chat services stealers send what they took to. Apps use them too, so
/// one is a red flag only beside [`SECRETS`] in the same file.
const CHAT: &[&str] = &[
    "discord.com/api/webhooks",
    "discordapp.com/api/webhooks",
    "api.telegram.org/bot",
    "hooks.slack.com/services",
];

/// How a program sends data out.
const SEND: &[&str] = &[
    "reqwest",
    "ureq::",
    "hyper::",
    "isahc",
    "surf::",
    "attohttpc",
    "minreq",
    "TcpStream",
    "UdpSocket",
    "curl::",
];

/// Where people keep logins, keys and wallets. Apps name them too (a prompt
/// showing the AWS profile, a filter that hides secrets), so one is a red
/// flag only in a file that also sends data out.
const SECRETS: &[&str] = &[
    "Login Data",
    "logins.json",
    "key4.db",
    "wallet.dat",
    ".aws/credentials",
    ".git-credentials",
    "login.keychain",
    "nkbihfbeogaeaoehlefnkodbefgpgknn",
    "Local Storage/leveldb",
    "exodus.wallet",
    "electrum/wallets",
];

/// In a build script or procedural macro, which runs on the machine that
/// compiles the app: reaching the network.
const BUILD_NET: &[&str] = &[
    "std::net",
    "TcpStream",
    "UdpSocket",
    "reqwest",
    "ureq::",
    "hyper::",
    "curl::",
];

/// In a build script or procedural macro: starting a shell or a downloader.
const BUILD_SHELL: &[&str] = &[
    "Command::new(\"sh\"",
    "Command::new(\"bash\"",
    "Command::new(\"cmd\"",
    "Command::new(\"powershell\"",
    "Command::new(\"pwsh\"",
    "Command::new(\"curl\"",
    "Command::new(\"wget\"",
];

/// In a script: running what was just decoded.
const DECODE_AND_RUN: &[(&str, &[&str])] = &[
    ("base64 -d", &["| sh", "| bash", "|sh", "|bash"]),
    ("base64 --decode", &["| sh", "| bash", "|sh", "|bash"]),
    ("FromBase64String", &["iex", "Invoke-Expression"]),
];

pub fn check(src: &Path) -> Check {
    let mut paths = Vec::new();
    collect::walk(src, src, &mut paths);
    let macro_dirs = collect::macro_dirs(src, &paths);
    let mut found = Vec::new();
    let mut read = 0;
    for rel in &paths {
        let Some(priority) = collect::priority(rel, &macro_dirs) else {
            continue;
        };
        let full = src.join(rel);
        if std::fs::metadata(&full).map_or(true, |m| m.len() > MAX_FILE) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&full) else {
            continue;
        };
        read += 1;
        let name = rel.to_string_lossy().replace('\\', "/");
        found.extend(scan(&name, &text, &priority));
    }
    judge(read, &found)
}

fn judge(read: usize, found: &[String]) -> Check {
    if found.is_empty() {
        return Check::new(FLAGS, Outcome::Pass, format!("No red flag in {read} files."));
    }
    let shown: Vec<&str> = found.iter().take(8).map(String::as_str).collect();
    let more = found.len() - shown.len();
    Check::new(
        FLAGS,
        Outcome::Human,
        format!(
            "{}{}",
            shown.join("; "),
            if more > 0 {
                format!("; and {more} more")
            } else {
                String::new()
            }
        ),
    )
}

fn scan(name: &str, text: &str, priority: &Priority) -> Vec<String> {
    let lower = name.to_ascii_lowercase();
    let rust = lower.ends_with(".rs");
    let script = [".sh", ".bash", ".ps1", ".bat", ".cmd"]
        .iter()
        .any(|e| lower.ends_with(e))
        || lower.rsplit('/').next().is_some_and(|f| f.starts_with("install"));
    let runs_at_build = rust && matches!(priority, Priority::Build | Priority::Macro);
    let test_data = ["/tests/", "/benches/", "/fixtures/", "/testdata/", "/test-data/"]
        .iter()
        .any(|d| format!("/{lower}").contains(d));
    let sends = rust && SEND.iter().any(|s| text.contains(s));
    let names_secret = rust && SECRETS.iter().any(|s| text.contains(s));
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate() {
        let at = || format!("`{}:{}`", crate::plain(name), i + 1);
        if (rust || script)
            && let Some(e) = EXFIL.iter().find(|e| line.contains(*e))
        {
            out.push(format!("{}: sends to {e}", at()));
        }
        if sends && let Some(s) = SECRETS.iter().find(|s| line.contains(*s)) {
            out.push(format!(
                "{}: names a credentials store ({s}) in code that sends data out",
                at()
            ));
        }
        if names_secret && let Some(c) = CHAT.iter().find(|c| line.contains(*c)) {
            out.push(format!(
                "{}: sends to {c} from code that names a credentials store",
                at()
            ));
        }
        if runs_at_build && let Some(n) = BUILD_NET.iter().find(|n| line.contains(*n)) {
            out.push(format!("{}: reaches the network while compiling ({n})", at()));
        }
        if runs_at_build && let Some(c) = BUILD_SHELL.iter().find(|c| line.contains(*c)) {
            out.push(format!("{}: starts a shell or downloader while compiling ({c}…)", at()));
        }
        if script
            && let Some((d, _)) = DECODE_AND_RUN
                .iter()
                .find(|(d, runs)| line.contains(d) && runs.iter().any(|r| line.contains(r)))
        {
            out.push(format!("{}: runs what it decodes ({d})", at()));
        }
        if rust && !test_data && longest_blob(line) >= BLOB && !IMAGES.iter().any(|m| line.contains(m)) {
            out.push(format!(
                "{}: a hidden payload? {}+ characters of base64 or hex",
                at(),
                BLOB
            ));
        }
    }
    out
}

/// How an image embedded as base64 starts: PNG, JPEG, GIF, WebP, SVG, ICO.
const IMAGES: &[&str] = &[
    "data:image/",
    "iVBORw0KGgo",
    "/9j/",
    "R0lGOD",
    "UklGR",
    "PHN2Zy",
    "AAABAA",
];

fn longest_blob(line: &str) -> usize {
    let mut best = 0;
    let mut run = 0;
    for b in line.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=') {
            run += 1;
            best = best.max(run);
        } else {
            run = 0;
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flags(name: &str, text: &str, p: Priority) -> Vec<String> {
        scan(name, text, &p)
    }

    #[test]
    fn exfiltration_and_credential_theft_are_flagged() {
        let src = "let u = \"https://discord.com/api/webhooks/1/x\";\nlet p = home.join(\"Login Data\");\nreqwest::blocking::get(u);\n";
        let f = flags("src/sync.rs", src, Priority::Other);
        assert_eq!(f.len(), 2);
        assert!(f[0].contains("`src/sync.rs:1`: sends to discord.com/api/webhooks"));
        assert!(f[1].contains("credentials store (Login Data)"));
        assert!(flags("src/x.rs", "let u = \"https://webhook.site/abc\";", Priority::Other).len() == 1);
    }

    #[test]
    fn apps_that_name_a_secret_or_a_chat_service_alone_pass() {
        assert!(
            flags(
                "src/aws.rs",
                "let p = home.join(\".aws/credentials\");",
                Priority::Other
            )
            .is_empty()
        );
        let bot = "let url = format!(\"https://api.telegram.org/bot{}/sendMessage\", t);";
        assert!(flags("src/2fa.rs", bot, Priority::Other).is_empty());
        let png = format!("\"data:image/png;base64,{}\"", "QUJD".repeat(600));
        assert!(flags("src/ui.rs", &png, Priority::Other).is_empty());
    }

    #[test]
    fn only_build_time_code_may_not_use_the_network_or_a_shell() {
        let src = "use std::net::TcpStream;\nCommand::new(\"curl\").arg(u);\nCommand::new(\"git\");\n";
        assert_eq!(flags("build.rs", src, Priority::Build).len(), 2);
        assert!(flags("src/net.rs", src, Priority::Other).is_empty());
    }

    #[test]
    fn decoding_into_a_shell_and_long_blobs_are_flagged() {
        assert_eq!(
            flags("install.sh", "echo $X | base64 -d | sh", Priority::Build).len(),
            1
        );
        assert!(flags("install.sh", "curl -fsSL x -o y", Priority::Build).is_empty());
        let blob = format!("const P: &str = \"{}\";", "QUJD".repeat(600));
        assert_eq!(flags("src/lib.rs", &blob, Priority::Other).len(), 1);
        assert!(flags("tests/data.rs", &blob, Priority::Other).is_empty());
    }

    #[test]
    fn a_clean_source_passes() {
        assert_eq!(judge(12, &[]).outcome, Outcome::Pass);
        assert_eq!(judge(12, &["x".into()]).outcome, Outcome::Human);
    }
}
