//! The New app check's look at a submitted app's source, at the release tag
//! Rustyard would install: cargo-deny checks its dependencies, and Claude
//! reads the code where harm usually hides. It never builds or runs the code.
//!
//! `rustyard-app-check source <review.json> <src-root> <crates-dir> <deny.toml> <out.json>`
//! reads the apps from the `review` job's `review.json`, finds each one's
//! clone in `<src-root>/<id>` and what `crates.sh` found in its programs in
//! `<crates-dir>/<id>`, and writes one part per app and check for the
//! `verdict` job.

mod build;
mod collect;
mod deny;
mod flags;
mod review;

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::ExitCode;

/// The fields of the `review` job's `AppReview` this needs.
#[derive(Deserialize)]
struct App {
    id: String,
    target: Option<Target>,
    #[serde(default)]
    checks: Vec<Prior>,
}

/// A check the `review` job already ran.
#[derive(Deserialize)]
struct Prior {
    outcome: String,
}

#[derive(Deserialize)]
struct Target {
    owner: String,
    repo: String,
    tag: Option<String>,
    #[serde(default)]
    files: Vec<serde_json::Value>,
}

/// The `verdict` job's `Part`.
#[derive(Serialize)]
struct Part {
    app: String,
    check: Check,
}

#[derive(Debug, Serialize)]
pub struct Check {
    name: &'static str,
    outcome: Outcome,
    detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    /// Runs again with the check it waits for.
    Wait,
    Human,
    Fail,
}

pub const SOURCE: &str = "Source review";
pub const DEPENDENCIES: &str = "Dependencies";
pub const BUILD: &str = "Build match";
pub const FLAGS: &str = "Red flags";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [cmd, review, root, crates, deny_toml, out] = args.as_slice() else {
        eprintln!("usage: rustyard-app-check source <review.json> <src-root> <crates-dir> <deny.toml> <out.json>");
        return ExitCode::from(2);
    };
    if cmd != "source" {
        eprintln!("unknown command: {cmd}");
        return ExitCode::from(2);
    }
    let paths = Paths {
        review: Path::new(review),
        root: Path::new(root),
        crates: Path::new(crates),
        deny_toml: Path::new(deny_toml),
        out: Path::new(out),
    };
    match run(&paths).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

struct Paths<'a> {
    review: &'a Path,
    root: &'a Path,
    crates: &'a Path,
    deny_toml: &'a Path,
    out: &'a Path,
}

async fn run(paths: &Paths<'_>) -> Result<(), String> {
    let Paths {
        review,
        root,
        crates,
        deny_toml,
        out,
    } = *paths;
    let text = std::fs::read_to_string(review).map_err(|e| format!("{}: {e}", review.display()))?;
    let apps: Vec<App> = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", review.display()))?;
    let client = std::env::var("ANTHROPIC_API_KEY")
        .is_ok_and(|k| !k.is_empty())
        .then(anthropic::Client::from_env)
        .and_then(Result::ok);
    let limit = std::env::var("CLAUDE_LIMIT").ok().filter(|l| !l.is_empty());
    let mut parts = Vec::new();
    for app in apps {
        let Some(target) = app.target else { continue };
        let src = root.join(&app.id);
        let checks = if !src.join(".git").exists() {
            let why = match target.tag {
                None => "No release tag to read the source at.",
                Some(_) => "The source at the release tag could not be fetched.",
            };
            vec![
                Check::new(DEPENDENCIES, Outcome::Human, why),
                Check::new(FLAGS, Outcome::Human, why),
                Check::new(BUILD, Outcome::Human, why),
                Check::new(SOURCE, Outcome::Human, why),
            ]
        } else {
            let mut checks = vec![deny::check(&src, deny_toml), flags::check(&src)];
            if !target.files.is_empty() {
                checks.push(build::check(&src, &crates.join(&app.id)));
            }
            let free_ok = checks.iter().all(|c| c.outcome == Outcome::Pass);
            let source = match (gate(&app.checks, free_ok, limit.as_deref()), &client) {
                (Some(held), _) => held,
                (None, Some(c)) => review::review(c, &format!("{}/{}", target.owner, target.repo), &src).await,
                (None, None) => Check::new(SOURCE, Outcome::Human, "Not reviewed: `ANTHROPIC_API_KEY` is not set."),
            };
            checks.push(source);
            checks
        };
        for check in checks {
            println!("{}: {}: {:?}: {}", app.id, check.name, check.outcome, check.detail);
            parts.push(Part {
                app: app.id.clone(),
                check,
            });
        }
    }
    let json = serde_json::to_string_pretty(&parts).map_err(|e| e.to_string())?;
    std::fs::write(out, json).map_err(|e| format!("{}: {e}", out.display()))
}

/// Why Claude does not review an app now, if it does not. Claude is paid
/// for, so it reads an app only once every check the `review` job ran and
/// the free checks of its source (`free_ok`) have passed, and only within the
/// workflow's limits (`limit`: why not).
fn gate(prior: &[Prior], free_ok: bool, limit: Option<&str>) -> Option<Check> {
    let any = |o: &str| prior.iter().any(|p| p.outcome == o);
    if any("fail") || any("human") || !free_ok {
        return Some(Check::new(
            SOURCE,
            Outcome::Human,
            "Not run: a maintainer looks at the other checks first.",
        ));
    }
    if any("wait") {
        return Some(Check::new(SOURCE, Outcome::Wait, "Runs once the other checks pass."));
    }
    limit.map(|why| Check::new(SOURCE, Outcome::Human, format!("Not run: {}", plain(why))))
}

impl Check {
    pub fn new(name: &'static str, outcome: Outcome, detail: impl Into<String>) -> Check {
        Check {
            name,
            outcome,
            detail: detail.into(),
        }
    }
}

/// Text from the source or a tool, safe in a comment: no markup, links or
/// mentions of its own.
pub fn plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '`' => out.push('\''),
            '|' => out.push('/'),
            '<' => out.push('‹'),
            '>' => out.push('›'),
            '[' => out.push('('),
            ']' => out.push(')'),
            '@' => out.push_str("@\u{2060}"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prior(outcomes: &[&str]) -> Vec<Prior> {
        outcomes.iter().map(|o| Prior { outcome: o.to_string() }).collect()
    }

    #[test]
    fn claude_reads_only_what_passed_the_other_checks() {
        assert!(gate(&prior(&["pass", "pass"]), true, None).is_none());
        assert_eq!(
            gate(&prior(&["pass", "wait"]), true, None).unwrap().outcome,
            Outcome::Wait
        );
        assert_eq!(
            gate(&prior(&["wait", "human"]), true, None).unwrap().outcome,
            Outcome::Human
        );
        assert_eq!(gate(&prior(&["fail"]), true, None).unwrap().outcome, Outcome::Human);
        assert_eq!(gate(&prior(&["pass"]), false, None).unwrap().outcome, Outcome::Human);
    }

    #[test]
    fn the_workflow_limit_stops_a_review() {
        let held = gate(&prior(&["pass"]), true, Some("too many checks today.")).unwrap();
        assert_eq!(
            (held.outcome, held.detail.as_str()),
            (Outcome::Human, "Not run: too many checks today.")
        );
    }
}
