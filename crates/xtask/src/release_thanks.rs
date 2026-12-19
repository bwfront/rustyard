use rustyard_core::credits::PEOPLE;
use std::collections::BTreeMap;
use std::process::Command;

const REPO: &str = "rustyardorg/rustyard";

/// A merged pull request: its number, its author's login and GitHub's type
/// for the author (`User` or `Bot`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pull {
    pub number: u64,
    pub login: String,
    pub kind: String,
}

/// Print the release notes' thank-you to the people outside the team whose
/// merged pull requests are in `range`, a git range such as `v0.30.4..HEAD`.
/// Prints nothing when there are none.
pub fn run(range: &str) -> Result<(), String> {
    let repo = std::env::var("GITHUB_REPOSITORY").unwrap_or_else(|_| REPO.to_string());
    let mut pulls = Vec::new();
    for sha in commits(range)? {
        pulls.extend(pulls_for(&repo, &sha)?);
    }
    print!("{}", thanks(&pulls));
    Ok(())
}

fn commits(range: &str) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .args(["rev-list", "--no-merges", range])
        .output()
        .map_err(|e| format!("git rev-list: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git rev-list {range}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

fn pulls_for(repo: &str, sha: &str) -> Result<Vec<Pull>, String> {
    let out = Command::new("gh")
        .args([
            "api",
            &format!("repos/{repo}/commits/{sha}/pulls"),
            "--jq",
            r#".[] | select(.merged_at != null) | "\(.number) \(.user.login) \(.user.type)""#,
        ])
        .output()
        .map_err(|e| format!("gh api: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "gh api for {sha}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(parse_pull)
        .collect())
}

fn parse_pull(line: &str) -> Option<Pull> {
    let mut parts = line.split_whitespace();
    Some(Pull {
        number: parts.next()?.parse().ok()?,
        login: parts.next()?.to_string(),
        kind: parts.next()?.to_string(),
    })
}

/// The team is credited on its own, and bots are not people to thank.
fn is_thanked(p: &Pull) -> bool {
    p.kind == "User"
        && !p.login.ends_with("[bot]")
        && !p.login.ends_with("-bot")
        && !PEOPLE.iter().any(|t| t.login.eq_ignore_ascii_case(&p.login))
}

/// Markdown that @-mentions each contributor once, with their pull requests,
/// so GitHub tells them when the release is published.
pub fn thanks(pulls: &[Pull]) -> String {
    let mut by_login: BTreeMap<String, (String, Vec<u64>)> = BTreeMap::new();
    for p in pulls.iter().filter(|p| is_thanked(p)) {
        let entry = by_login
            .entry(p.login.to_ascii_lowercase())
            .or_insert_with(|| (p.login.clone(), Vec::new()));
        if !entry.1.contains(&p.number) {
            entry.1.push(p.number);
        }
    }
    if by_login.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "### Thank you\n\nThis release has pull requests from people outside the team. Thank you for contributing to Rustyard!\n\n",
    );
    for (login, mut numbers) in by_login.into_values() {
        numbers.sort_unstable();
        let numbers: Vec<String> = numbers.iter().map(|n| format!("#{n}")).collect();
        out.push_str(&format!("- @{login} ({})\n", numbers.join(", ")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(number: u64, login: &str, kind: &str) -> Pull {
        Pull {
            number,
            login: login.into(),
            kind: kind.into(),
        }
    }

    #[test]
    fn thanks_each_outside_contributor_once_with_their_pull_requests() {
        let pulls = [
            pull(229, "Squirreljetpack", "User"),
            pull(208, "Squirreljetpack", "User"),
            pull(229, "Squirreljetpack", "User"),
            pull(12, "erkamyaman", "User"),
            pull(30, "mskre", "User"),
            pull(31, "Oscar-West", "User"),
            pull(40, "dependabot[bot]", "Bot"),
            pull(41, "semantic-release-bot", "User"),
        ];
        assert_eq!(
            thanks(&pulls),
            "### Thank you\n\nThis release has pull requests from people outside the team. Thank you for contributing to Rustyard!\n\n- @erkamyaman (#12)\n- @Squirreljetpack (#208, #229)\n"
        );
    }

    #[test]
    fn says_nothing_when_only_the_team_and_bots_contributed() {
        assert_eq!(
            thanks(&[pull(1, "byggmesterPRO", "User"), pull(2, "dependabot[bot]", "Bot")]),
            ""
        );
    }

    #[test]
    fn reads_the_lines_gh_prints() {
        assert_eq!(
            parse_pull("229 Squirreljetpack User"),
            Some(pull(229, "Squirreljetpack", "User"))
        );
        assert_eq!(parse_pull("garbage"), None);
    }
}
