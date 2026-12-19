//! The New app check's look at a submitted app's source, at the release tag
//! Rustyard would install: cargo-deny checks its dependencies, and Claude
//! reads the code where harm usually hides. It never builds or runs the code.
//!
//! `rustyard-app-check source <review.json> <src-root> <deny.toml> <out.json>`
//! reads the apps from the `review` job's `review.json`, finds each one's
//! clone in `<src-root>/<id>`, and writes one part per app and check for the
//! `verdict` job.

mod collect;
mod deny;
mod review;

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::ExitCode;

/// The fields of the `review` job's `AppReview` this needs.
#[derive(Deserialize)]
struct App {
    id: String,
    target: Option<Target>,
}

#[derive(Deserialize)]
struct Target {
    owner: String,
    repo: String,
    tag: Option<String>,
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
    Human,
    Fail,
}

pub const SOURCE: &str = "Source review";
pub const DEPENDENCIES: &str = "Dependencies";

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [cmd, review, root, deny_toml, out] = args.as_slice() else {
        eprintln!("usage: rustyard-app-check source <review.json> <src-root> <deny.toml> <out.json>");
        return ExitCode::from(2);
    };
    if cmd != "source" {
        eprintln!("unknown command: {cmd}");
        return ExitCode::from(2);
    }
    match run(Path::new(review), Path::new(root), Path::new(deny_toml), Path::new(out)).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(review: &Path, root: &Path, deny_toml: &Path, out: &Path) -> Result<(), String> {
    let text = std::fs::read_to_string(review).map_err(|e| format!("{}: {e}", review.display()))?;
    let apps: Vec<App> = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", review.display()))?;
    let client = std::env::var("ANTHROPIC_API_KEY")
        .is_ok_and(|k| !k.is_empty())
        .then(anthropic::Client::from_env)
        .and_then(Result::ok);
    let mut parts = Vec::new();
    for app in apps {
        let Some(target) = app.target else { continue };
        let src = root.join(&app.id);
        let (deps, source) = if !src.join(".git").exists() {
            let why = match target.tag {
                None => "No release tag to read the source at.",
                Some(_) => "The source at the release tag could not be fetched.",
            };
            (
                Check::new(DEPENDENCIES, Outcome::Human, why),
                Check::new(SOURCE, Outcome::Human, why),
            )
        } else {
            let deps = deny::check(&src, deny_toml);
            let source = match &client {
                Some(c) => review::review(c, &format!("{}/{}", target.owner, target.repo), &src).await,
                None => Check::new(SOURCE, Outcome::Human, "Not reviewed: `ANTHROPIC_API_KEY` is not set."),
            };
            (deps, source)
        };
        for check in [deps, source] {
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
