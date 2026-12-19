//! cargo-deny on the app's dependencies: known vulnerabilities, yanked
//! crates, and crates from outside crates.io.

use crate::{Check, DEPENDENCIES, Outcome, plain};
use std::path::Path;
use std::process::Command;

pub fn check(src: &Path, config: &Path) -> Check {
    let manifest = src.join("Cargo.toml");
    if !manifest.exists() {
        return Check::new(
            DEPENDENCIES,
            Outcome::Human,
            "No Cargo.toml at the repository's root to check.",
        );
    }
    let deny = std::env::var("CARGO_DENY").unwrap_or_else(|_| "cargo-deny".into());
    // Cargo reads configuration from the folder it runs in, and the source's
    // own `.cargo/config.toml` must not apply.
    let run = Command::new(deny)
        .current_dir(std::env::temp_dir())
        .arg("--manifest-path")
        .arg(&manifest)
        .args(["--format", "json", "--log-level", "error", "--config"])
        .arg(config)
        .args(["check", "advisories", "sources"])
        .output();
    match run {
        Ok(out) => judge(&String::from_utf8_lossy(&out.stderr), out.status.success()),
        Err(e) => Check::new(
            DEPENDENCIES,
            Outcome::Human,
            format!("cargo-deny did not run: {}", plain(&e.to_string())),
        ),
    }
}

/// The check for cargo-deny's JSON lines on stderr and whether it succeeded.
fn judge(stderr: &str, success: bool) -> Check {
    let mut errors = Vec::new();
    let mut summary = false;
    for line in stderr.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        match v["type"].as_str() {
            Some("summary") => summary = true,
            Some("diagnostic") if v["fields"]["severity"] == "error" => {
                let f = &v["fields"];
                let message = f["message"].as_str().unwrap_or("an error");
                let text = match f["advisory"]["id"].as_str() {
                    Some(id) => format!("{id}: {message}"),
                    None => message.to_string(),
                };
                if !errors.contains(&text) {
                    errors.push(text);
                }
            }
            _ => {}
        }
    }
    if !errors.is_empty() {
        let shown: Vec<String> = errors.iter().take(6).map(|e| plain(e)).collect();
        let more = errors.len().saturating_sub(shown.len());
        let more = if more > 0 {
            format!("; and {more} more")
        } else {
            String::new()
        };
        return Check::new(
            DEPENDENCIES,
            Outcome::Human,
            format!("cargo-deny found {}: {}{more}.", count(errors.len()), shown.join("; ")),
        );
    }
    if !success || !summary {
        let last = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("no output");
        return Check::new(
            DEPENDENCIES,
            Outcome::Human,
            format!("cargo-deny could not check them: {}", plain(last)),
        );
    }
    Check::new(
        DEPENDENCIES,
        Outcome::Pass,
        "cargo-deny: no known vulnerabilities or yanked crates, and every crate is from crates.io.",
    )
}

fn count(n: usize) -> String {
    if n == 1 {
        "1 problem".into()
    } else {
        format!("{n} problems")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SUMMARY: &str = r#"{"fields":{"advisories":{"errors":0}},"type":"summary"}"#;

    #[test]
    fn a_clean_graph_passes() {
        assert_eq!(judge(SUMMARY, true).outcome, Outcome::Pass);
    }

    #[test]
    fn errors_are_listed_for_a_maintainer() {
        let vuln = r#"{"fields":{"severity":"error","code":"vulnerability","message":"Buffer overflow in SmallVec::insert_many","advisory":{"id":"RUSTSEC-2021-0003"}},"type":"diagnostic"}"#;
        let warn = r#"{"fields":{"severity":"warning","message":"unmaintained"},"type":"diagnostic"}"#;
        let c = judge(&format!("{vuln}\n{warn}\n{SUMMARY}"), false);
        assert_eq!(c.outcome, Outcome::Human);
        assert_eq!(
            c.detail,
            "cargo-deny found 1 problem: RUSTSEC-2021-0003: Buffer overflow in SmallVec::insert_many."
        );
    }

    #[test]
    fn a_failed_run_is_not_a_pass() {
        let c = judge("error: failed to load manifest", false);
        assert_eq!(c.outcome, Outcome::Human);
        assert!(c.detail.ends_with("error: failed to load manifest"), "{}", c.detail);
    }
}
