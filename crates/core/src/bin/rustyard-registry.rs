//! Registry maintenance tool, run by GitHub Actions (and by maintainers).
//!
//!   rustyard-registry validate <registry-dir>
//!       Offline checks: every manifest parses and validates, ids match file
//!       names, no duplicate applications, incumbents are well-formed.
//!
//!   rustyard-registry build <registry-dir> <out.json> [previous.json] [--full] [--sample N] [--compat compat.json]
//!       Everything `validate` does, plus for each application: confirm the
//!       repository exists and is mainly Rust, fetch its metadata and newest
//!       release that is not blocked, check that
//!       release-asset matching is unambiguous on every target platform, and
//!       write the compact index clients download.
//!       Applications whose manifest is the same in `previous.json` are taken
//!       from there, which saves GitHub's hourly request limit; `--full` looks
//!       them all up, and `--sample N` also looks up N applications spread
//!       evenly over the registry, so a change to the lookup code meets real
//!       releases without the cost of a full build. Every application looked up is compared with
//!       `previous.json`: one whose repository was re-created or changed owner,
//!       or whose release files were replaced, stays at its previous entry.
//!       Those holds and other warnings go to `alerts.md` next to `out.json`.
//!       Applications that are not established (see `policy::established`)
//!       are marked as new projects, and the file each platform installs is
//!       checked for a GitHub build attestation; files seen before keep the
//!       answer they had.
//!
//!       With `--compat compat.json`, the compatibility tests there that
//!       describe each offered release go into the index (see `compat`);
//!       without it, tests already in the index are kept while they still
//!       describe the offered release.
//!
//!   rustyard-registry check <registry-dir> [<id>...]
//!       Everything `validate` does, plus the online checks of `build` for the
//!       named applications only. Writes nothing. Pull requests use it so a
//!       new manifest costs a few API requests instead of a full rebuild.
//!
//!   rustyard-registry partials <base-dir> <registry-dir> [<id>...]
//!       For the named applications, every partial alternative that differs
//!       from `<base-dir>` must have `notes`, `compared_on` and `checked`.
//!       Pull requests run it with the base branch's registry. Offline.
//!
//! Set GITHUB_TOKEN to avoid the anonymous API rate limit.

use rustyard_core::assets::{self, Filter, Resolution};
use rustyard_core::manifest::{Kind, Manifest, Source};
use rustyard_core::pkgmgr::Manager;
use rustyard_core::platform::{Os, Platform};
use rustyard_core::policy::{Policy, established, now_secs, rfc3339};
use rustyard_core::registry::{self, App, Incumbent, Index, Meta, RustShare, SCHEMA, normalize};
use rustyard_core::virustotal;
use rustyard_core::{compat, funding, github, net, self_update, version};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::ExitCode;

#[path = "rustyard-registry/audit.rs"]
mod audit;
#[path = "rustyard-registry/review.rs"]
mod review;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["validate", dir] => validate(Path::new(dir)).map(|(apps, inc, policy)| {
            println!(
                "{} manifests, {} incumbents and {} blocks are valid.",
                apps.len(),
                inc.len(),
                policy.block.len()
            );
        }),
        ["build", dir, out, rest @ ..] => match build_options(rest) {
            Some(o) => build(Path::new(dir), Path::new(out), &o),
            None => Err(vec![
                "usage: build <dir> <out.json> [previous.json] [--full] [--sample N] [--compat compat.json]".into(),
            ]),
        },
        ["check", dir, ids @ ..] => check(Path::new(dir), ids),
        ["review", dir, out, files @ ..] => review_files(Path::new(dir), Path::new(out), files),
        ["sandbox", review, runs, out] => sandbox_report(Path::new(review), Path::new(runs), Path::new(out)),
        ["bait"] => {
            for b in audit::BAIT {
                println!("{b}");
            }
            Ok(())
        }
        ["verdict", review, parts, out, rest @ ..] if rest.len() <= 1 && rest.iter().all(|a| *a == "--auto") => {
            verdict(Path::new(review), Path::new(parts), Path::new(out), !rest.is_empty())
        }
        ["partials", base, dir, ids @ ..] => partials(Path::new(base), Path::new(dir), ids, &rfc3339(now_secs())[..10]),
        _ => Err(vec![
            "usage: rustyard-registry validate <dir> | build <dir> <out.json> [previous.json] [--full] [--sample N] [--compat compat.json] | check <dir> [<id>...] | review <dir> <out.json> <manifest.toml>... | sandbox <review.json> <runs-dir> <out.json> | verdict <review.json> <parts-dir> <out.md> [--auto] | partials <base-dir> <dir> [<id>...]"
                .into(),
        ]),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(errors) => {
            for e in &errors {
                eprintln!("error: {e}");
            }
            ExitCode::FAILURE
        }
    }
}

struct BuildOptions<'a> {
    previous: Option<&'a Path>,
    full: bool,
    sample: usize,
    compat: Option<&'a Path>,
}

fn build_options<'a>(args: &[&'a str]) -> Option<BuildOptions<'a>> {
    let mut o = BuildOptions {
        previous: None,
        full: false,
        sample: 0,
        compat: None,
    };
    let mut args = args.iter().copied();
    while let Some(arg) = args.next() {
        match arg {
            "--full" => o.full = true,
            "--sample" => o.sample = args.next()?.parse().ok()?,
            "--compat" => o.compat = Some(Path::new(args.next()?)),
            flag if flag.starts_with("--") => return None,
            previous if o.previous.is_none() => o.previous = Some(Path::new(previous)),
            _ => return None,
        }
    }
    Some(o)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IncumbentsFile {
    incumbent: Vec<Incumbent>,
}

fn validate(dir: &Path) -> Result<(Vec<Manifest>, Vec<Incumbent>, Policy), Vec<String>> {
    let mut errors = Vec::new();
    let mut manifests = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(dir.join("apps"))
        .map_err(|e| vec![format!("{}: {e}", dir.join("apps").display())])?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    files.sort();
    for path in files {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let text = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                errors.push(format!("{}: {e}", path.display()));
                continue;
            }
        };
        match Manifest::parse(&text, &stem) {
            Ok(m) if m.id != stem => errors.push(format!("apps/{stem}.toml: id `{}` must match the file name", m.id)),
            Ok(m) if m.id == self_update::ID => {
                errors.push(format!("apps/{stem}.toml: `{stem}` means Rustyard itself"))
            }
            Ok(m) => manifests.push(m),
            Err(e) => errors.push(format!("apps/{stem}.toml: {e}")),
        }
    }

    let mut repos: BTreeMap<String, &str> = BTreeMap::new();
    let mut names: BTreeMap<String, &str> = BTreeMap::new();
    for m in &manifests {
        let repo = m
            .repository
            .trim_end_matches('/')
            .trim_end_matches(".git")
            .to_lowercase();
        if let Some(other) = repos.insert(repo, &m.id) {
            errors.push(format!("`{}` and `{other}` list the same repository", m.id));
        }
        if let Some(other) = names.insert(normalize(&m.name), &m.id) {
            errors.push(format!("`{}` and `{other}` have the same name", m.id));
        }
    }

    let incumbents = match std::fs::read_to_string(dir.join("incumbents.toml")) {
        Ok(t) => match toml::from_str::<IncumbentsFile>(&t) {
            Ok(f) => f.incumbent,
            Err(e) => {
                errors.push(format!("incumbents.toml: {e}"));
                Vec::new()
            }
        },
        Err(e) => {
            errors.push(format!("incumbents.toml: {e}"));
            Vec::new()
        }
    };
    let mut seen = BTreeMap::new();
    for inc in &incumbents {
        if !rustyard_core::manifest::is_valid_id(&inc.id) {
            errors.push(format!("incumbents.toml: invalid id `{}`", inc.id));
        }
        if seen.insert(inc.id.clone(), ()).is_some() {
            errors.push(format!("incumbents.toml: duplicate id `{}`", inc.id));
        }
        for c in &inc.commands {
            if !rustyard_core::manifest::is_valid_binary(c) {
                errors.push(format!("incumbents.toml: invalid command `{c}`"));
            }
        }
        for a in &inc.apps {
            if rustyard_core::registry::normalize(a).is_empty() {
                errors.push(format!("incumbents.toml: empty app name in `{}`", inc.id));
            }
        }
    }
    for m in &manifests {
        for alt in &m.alternatives_to {
            if !incumbents.iter().any(|i| i.matches(alt.name())) {
                errors.push(format!(
                    "apps/{}.toml: `{}` is not in incumbents.toml. Add it there, or use a name or alias it already has.",
                    m.id,
                    alt.name()
                ));
            }
        }
    }
    // Missing means nothing is blocked; the file is optional so test registries need none.
    let policy = match std::fs::read_to_string(dir.join("security.toml")) {
        Ok(t) => Policy::parse(&t).unwrap_or_else(|e| {
            errors.push(format!("security.toml: {e}"));
            Policy::default()
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Policy::default(),
        Err(e) => {
            errors.push(format!("security.toml: {e}"));
            Policy::default()
        }
    };
    let ids: Vec<&str> = manifests.iter().map(|m| m.id.as_str()).collect();
    errors.extend(policy.validate(&ids).into_iter().map(|p| format!("security.toml: {p}")));
    if errors.is_empty() {
        Ok((manifests, incumbents, policy))
    } else {
        Err(errors)
    }
}

fn enrich(m: Manifest, policy: &Policy) -> Result<Option<Resolved>, String> {
    let (owner, repo) = m.github().ok_or("not a GitHub repository")?;
    let at = |e: rustyard_core::Error| format!("{}: {e}", m.id);
    let info = github::repo(owner, repo)
        .map_err(at)?
        .ok_or_else(|| format!("{}: repository not found", m.id))?;
    let mut report = Vec::new();
    let mut warn = Vec::new();
    let root = || github::root_names(owner, repo).map_err(|e| e.to_string());
    report.extend(license_check(info.license.as_ref(), root).map_err(|e| format!("{}: {e}", m.id))?);
    if info.archived {
        report.push("repository is archived".to_string());
    }
    let canon = |u: &str| u.trim_end_matches('/').trim_end_matches(".git").to_lowercase();
    if canon(&info.html_url) != canon(&m.repository) {
        warn.push(format!(
            "the repository is now {}; update `repository` in the manifest",
            info.html_url
        ));
    }

    let langs = github::languages(owner, repo).map_err(at)?;
    let (rust_percent, share) = registry::rust_share(&langs).map_err(|e| format!("{}: {e}", m.id))?;
    if share == RustShare::Partial {
        report.push("partly Rust: Rust is the second largest language, so Oxidize will not suggest it".into());
    }

    let crate_name = match m.packages.get("cargo") {
        Some(c) => Some(c.clone()),
        // Versions before this rule install an application from this crate, and
        // it can be someone else's.
        None if m.kind == Kind::Application => None,
        None => github::raw_file(owner, repo, &info.default_branch, "Cargo.toml")
            .ok()
            .flatten()
            .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
            .and_then(|v| {
                let pkg = v.get("package")?;
                let publish = pkg.get("publish").and_then(|p| p.as_bool()).unwrap_or(true);
                publish.then(|| pkg.get("name")?.as_str().map(str::to_string)).flatten()
            })
            .filter(|c| on_crates_io(c, owner, repo)),
    };

    let (funding, funding_unknown) = match funding_links(owner, repo, &info.default_branch) {
        Ok(links) => (links, false),
        Err(e) => {
            report.push(format!(
                "donations: funding file not read, keeping the previous links: {e}"
            ));
            (Vec::new(), true)
        }
    };
    if !funding.is_empty() {
        let labels: Vec<&str> = funding.iter().map(|l| l.label.as_str()).collect();
        report.push(format!("donations: {}", labels.join(", ")));
    }

    let settled = established(info.stargazers_count, info.created_at.as_deref(), now_secs());
    report.push(if settled { "established" } else { "new project" }.into());
    let latest = github::latest_release(owner, repo).map_err(at)?;
    let recent = || github::recent_releases(owner, repo).map_err(at);
    let picked = pick_release(&m.id, latest, recent, policy, &mut report)?;
    if picked.all_blocked {
        println!("{}: left out: every recent release is blocked", m.id);
        return Ok(None);
    }
    let release = picked.release;
    let uploaded_by_actions = release.as_ref().map(by_actions).unwrap_or_default();
    let found = files(&m, release.as_ref());
    let Files {
        assets: assets_kept,
        platforms,
        lines,
    } = found?;
    report.extend(lines);

    let app = App {
        meta: Meta {
            description: info.description.unwrap_or_default(),
            stars: info.stargazers_count,
            license: info.license.and_then(|l| l.spdx_id).filter(|s| s != "NOASSERTION"),
            homepage: info.homepage.filter(|h| h.starts_with("https://")),
            archived: info.archived,
            pushed_at: info.pushed_at,
            rust_percent,
            crate_name,
            latest_version: release.as_ref().map(|r| r.tag_name.clone()),
            released_at: release.and_then(|r| r.published_at),
            assets: assets_kept,
            tested: Vec::new(),
            platforms,
            icon: m.icon.clone().or_else(|| {
                (info.owner.kind == "Organization")
                    .then(|| format!("https://avatars.githubusercontent.com/u/{}?s=128&v=4", info.owner.id))
            }),
            unofficial: m.unofficial.clone(),
            keywords: m.keywords.clone(),
            partial_rust: share == RustShare::Partial,
            repo_id: (info.id != 0).then_some(info.id),
            owner_id: Some(info.owner.id),
            created_at: info.created_at,
            new_project: !settled,
            attested: Vec::new(),
            uploaded_by_actions: if settled { Vec::new() } else { uploaded_by_actions },
            funding,
        },
        manifest: m,
    };
    Ok(Some(Resolved {
        app,
        report,
        warn,
        funding_unknown,
    }))
}

/// The sha256 of each file of `release` that a GitHub Actions bot uploaded.
fn by_actions(release: &github::Release) -> Vec<String> {
    release
        .assets
        .iter()
        .filter(|a| a.uploader.as_ref().is_some_and(|u| u.kind == "Bot"))
        .filter_map(|a| a.digest.as_deref().and_then(virustotal::sha256_of))
        .map(|sha| sha.to_ascii_lowercase())
        .collect()
}

/// How a new project's offered files were made, weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Provenance {
    /// A person uploaded at least one of them.
    Person,
    /// GitHub Actions uploaded every one.
    Actions,
    /// GitHub attests the build of every one.
    Attested,
}

fn provenance(app: &App) -> Option<Provenance> {
    let shas: Vec<String> = offered_files(&app.manifest, &app.meta.assets)
        .iter()
        .filter_map(|f| f.digest.as_deref().and_then(virustotal::sha256_of))
        .map(|sha| sha.to_ascii_lowercase())
        .collect();
    if shas.is_empty() {
        return None;
    }
    let all = |list: &[String]| shas.iter().all(|s| list.contains(s));
    Some(if all(&app.meta.attested) {
        Provenance::Attested
    } else if all(&app.meta.uploaded_by_actions) {
        Provenance::Actions
    } else {
        Provenance::Person
    })
}

/// A new project's new release is held, and the previous one offered, when
/// its files were made less verifiably than the release Rustyard offered
/// before: a hijacked account most easily ships malware by uploading it by
/// hand, outside the project's own release workflow.
fn hold_weaker_releases(apps: &mut [App], before: &BTreeMap<String, App>, policy: &Policy, alerts: &mut Alerts) {
    for app in apps.iter_mut() {
        let Some(prev) = before.get(app.id()) else { continue };
        if !app.new_project() || app.meta.latest_version == prev.meta.latest_version {
            continue;
        }
        let (Some(was), Some(now)) = (provenance(prev), provenance(app)) else {
            continue;
        };
        let fresh = app.meta.latest_version.clone().unwrap_or_default();
        if now >= was || policy.accepts_version(app.id(), &fresh) {
            continue;
        }
        let old = prev.meta.latest_version.clone().unwrap_or_default();
        alerts.add(
            app.id(),
            format!(
                "Held: {fresh}'s files were {}, but {old}'s were {}. If that is expected, add \
                 `[[accept]] app = \"{}\" version = \"{fresh}\"` to security.toml",
                describe(now),
                describe(was),
                app.id()
            ),
        );
        alerts.add(
            app.id(),
            format!("Rustyard keeps offering {old} until this is resolved."),
        );
        *app = with_repo_facts(prev, app);
    }
}

fn describe(p: Provenance) -> &'static str {
    match p {
        Provenance::Person => "uploaded by a person",
        Provenance::Actions => "uploaded by GitHub Actions",
        Provenance::Attested => "attested by GitHub",
    }
}

/// The files of `release` that the index keeps, the systems they install on,
/// and one line per target for the log.
struct Files {
    assets: Vec<assets::Asset>,
    platforms: Vec<Os>,
    lines: Vec<String>,
}

fn files(m: &Manifest, release: Option<&github::Release>) -> Result<Files, String> {
    let mut lines = Vec::new();
    let all_assets = release.map(|r| r.assets()).unwrap_or_default();

    let mut assets_kept: Vec<_> = all_assets
        .iter()
        .filter(|a| {
            let t = assets::classify(&a.name);
            !t.excluded && t.os.is_some()
        })
        .cloned()
        .collect();
    let mut extra = Vec::new();
    for a in &assets_kept {
        for c in assets::checksum_candidates(&all_assets, &a.name) {
            extra.push(c.clone());
        }
        if let Some(s) = assets::signature_for(&all_assets, &a.name) {
            extra.push(s.clone());
        }
    }
    for e in extra {
        if !assets_kept.contains(&e) {
            assets_kept.push(e);
        }
    }
    // Explicit patterns may select assets that automatic matching excluded.
    for o in m.install.values() {
        if let Some(p) = &o.asset_pattern {
            for a in &all_assets {
                if rustyard_core::wildcard::matches(p, &a.name) && !assets_kept.contains(a) {
                    assets_kept.push(a.clone());
                }
            }
        }
    }

    let mut platforms = Vec::new();
    for os in Os::ALL {
        let mut ok = false;
        for target in Platform::TARGETS.iter().filter(|p| p.os == os) {
            let line = match m.install.get(&os).map(|o| (o, o.source())) {
                Some((_, Ok(Source::Package(mgr)))) => {
                    ok = true;
                    format!("{target}: {}", mgr.label())
                }
                Some((_, Ok(Source::Url(_)))) => {
                    ok = true;
                    format!("{target}: fixed URL")
                }
                other => {
                    let filter = match other {
                        Some((o, Ok(Source::Release(format)))) => Filter {
                            pattern: o.asset_pattern.as_deref(),
                            arches: &o.arches,
                            format,
                            allow_deb: true,
                            allow_rpm: false,
                        },
                        _ => Filter::default(),
                    };
                    match assets::resolve(&assets_kept, *target, filter) {
                        Resolution::Selected { asset, emulated, .. } => {
                            ok = true;
                            format!("{target}: {}{}", asset.name, if emulated { " (emulated)" } else { "" })
                        }
                        Resolution::Ambiguous(c) => {
                            return Err(format!(
                                "{}: ambiguous on {target}: {} — add an asset_pattern under [install.{}]",
                                m.id,
                                c.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "),
                                os.key()
                            ));
                        }
                        Resolution::NoMatch(_) => format!("{target}: no release asset"),
                    }
                }
            };
            lines.push(line);
        }
        let via_package = m
            .packages
            .keys()
            .filter_map(|k| Manager::from_key(k))
            .any(|mgr| mgr.available_on(os) && !matches!(mgr, Manager::Cargo | Manager::CargoBinstall));
        if ok || via_package {
            platforms.push(os);
        }
    }

    Ok(Files {
        assets: assets_kept,
        platforms,
        lines,
    })
}

struct Resolved {
    app: App,
    /// What installs on each platform, for the log.
    report: Vec<String>,
    /// For a maintainer to look at.
    warn: Vec<String>,
    /// The funding file could not be read, so `app.meta.funding` says nothing.
    funding_unknown: bool,
}

#[derive(Debug, Default)]
struct Picked {
    release: Option<github::Release>,
    all_blocked: bool,
}

/// The release to offer: `latest`, unless `security.toml` blocks it. Then
/// the newest recent release that is not blocked. `recent` is called only
/// when `latest` is blocked.
fn pick_release(
    id: &str,
    latest: Option<github::Release>,
    recent: impl FnOnce() -> Result<Vec<github::Release>, String>,
    policy: &Policy,
    report: &mut Vec<String>,
) -> Result<Picked, String> {
    let Some(latest) = latest else {
        return Ok(Picked::default());
    };
    let blocked = |r: &github::Release| policy.blocks_version(id, &r.tag_name).is_some();
    if !blocked(&latest) {
        return Ok(Picked {
            release: Some(latest),
            ..Picked::default()
        });
    }
    report.push(format!("{} is blocked in security.toml", latest.tag_name));
    match recent()?.into_iter().find(|r| !blocked(r)) {
        Some(r) => {
            report.push(format!("offering {} instead", r.tag_name));
            Ok(Picked {
                release: Some(r),
                ..Picked::default()
            })
        }
        None => Ok(Picked {
            all_blocked: true,
            ..Picked::default()
        }),
    }
}

/// Changes since the previous index that a maintainer must check.
#[derive(Debug, Default, PartialEq)]
struct Verdict {
    /// Keep the previous entry until a maintainer accepts or blocks.
    hold: Vec<String>,
    /// Publish, but tell a maintainer.
    warn: Vec<String>,
}

fn compare(prev: &App, fresh: &App, policy: &Policy) -> Verdict {
    let id = fresh.manifest.id.as_str();
    let (p, f) = (&prev.meta, &fresh.meta);
    let mut v = Verdict::default();
    if let (Some(a), Some(b)) = (p.repo_id, f.repo_id)
        && a != b
        && !policy.accepts_repo(id, b)
    {
        v.hold.push(format!(
            "the repository's GitHub id changed from {a} to {b}: it was deleted and re-created, \
             or the manifest now points to another repository. If that is expected, add \
             `[[accept]] app = \"{id}\" repo_id = {b}` to security.toml"
        ));
    }
    if let (Some(a), Some(b)) = (p.owner_id, f.owner_id)
        && a != b
        && !policy.accepts_owner(id, b)
    {
        v.hold.push(format!(
            "the repository moved to another owner (GitHub owner id {a} to {b}). If that is expected, \
             add `[[accept]] app = \"{id}\" owner_id = {b}` to security.toml"
        ));
    }
    let version = f.latest_version.as_deref().unwrap_or("the release");
    if p.latest_version.is_some() && p.latest_version == f.latest_version {
        for fa in &f.assets {
            if let Some(pa) = p.assets.iter().find(|pa| pa.name == fa.name)
                && let (Some(x), Some(y)) = (&pa.digest, &fa.digest)
                && x != y
            {
                v.hold.push(format!(
                    "{version}: the file {} was replaced after it was released ({x} became {y})",
                    fa.name
                ));
            }
        }
    }
    if has_checksums(&p.assets) && !has_checksums(&f.assets) {
        v.warn.push(format!(
            "{version} has no checksum files; {} had them",
            p.latest_version.as_deref().unwrap_or("the previous release")
        ));
    }
    if has_portable(&p.assets) && !has_portable(&f.assets) && f.assets.iter().any(|a| installable(&a.name)) {
        v.warn.push(format!(
            "{version} has only installers; the previous release had downloads Rustyard places itself"
        ));
    }
    v
}

fn installable(name: &str) -> bool {
    let t = assets::classify(name);
    !t.excluded && t.format.is_some()
}

fn has_checksums(list: &[assets::Asset]) -> bool {
    list.iter()
        .any(|a| installable(&a.name) && !assets::checksum_candidates(list, &a.name).is_empty())
}

fn has_portable(list: &[assets::Asset]) -> bool {
    list.iter().any(|a| {
        let t = assets::classify(&a.name);
        !t.excluded && t.format.is_some_and(|f| f.is_managed())
    })
}

/// The manifests named by `ids`, each once. An id without a manifest is an error.
fn select(manifests: Vec<Manifest>, ids: &[&str]) -> Result<Vec<Manifest>, Vec<String>> {
    let missing: Vec<String> = ids
        .iter()
        .filter(|id| !manifests.iter().any(|m| m.id == **id))
        .map(|id| format!("no manifest with id `{id}` (expected apps/{id}.toml)"))
        .collect();
    if !missing.is_empty() {
        return Err(missing);
    }
    Ok(manifests.into_iter().filter(|m| ids.contains(&m.id.as_str())).collect())
}

fn check(dir: &Path, ids: &[&str]) -> Result<(), Vec<String>> {
    let (manifests, incumbents, policy) = validate(dir)?;
    let total = manifests.len();
    let chosen = without_blocked(select(manifests, ids)?, &policy);
    if chosen.is_empty() {
        println!(
            "{total} manifests and {} incumbents are valid; none to resolve.",
            incumbents.len()
        );
        return Ok(());
    }
    let resolved = resolve(chosen, &policy)?;
    for r in &resolved {
        for w in &r.warn {
            println!("warning: {}: {w}", r.app.manifest.id);
        }
    }
    println!("{} of {total} applications resolve.", resolved.len());
    Ok(())
}

/// Partial alternatives that the named manifests in `dir` add or change
/// compared with `base` must say what differs, the system they were compared
/// on and when (`today` or earlier). The ones already there are left alone.
fn partials(base: &Path, dir: &Path, ids: &[&str], today: &str) -> Result<(), Vec<String>> {
    let read = |root: &Path, id: &str| -> Option<Manifest> {
        let text = std::fs::read_to_string(root.join("apps").join(format!("{id}.toml"))).ok()?;
        Manifest::parse(&text, id).ok()
    };
    let mut errors = Vec::new();
    for id in ids {
        let Some(m) = read(dir, id) else {
            errors.push(format!("apps/{id}.toml: missing or invalid"));
            continue;
        };
        let before = read(base, id).map(|b| b.alternatives_to).unwrap_or_default();
        for alt in m.alternatives_to.iter().filter(|a| !before.contains(a)) {
            let missing = alt.missing_partial_fields();
            if !missing.is_empty() {
                errors.push(format!(
                    "apps/{id}.toml: the partial alternative `{}` needs {}",
                    alt.name(),
                    missing.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join(", ")
                ));
            }
            if let Some(d) = alt.checked().filter(|d| *d > today) {
                errors.push(format!(
                    "apps/{id}.toml: `{}` is checked on {d}, after today",
                    alt.name()
                ));
            }
        }
    }
    if errors.is_empty() {
        println!("Partial alternatives in {} manifests follow the template.", ids.len());
        Ok(())
    } else {
        Err(errors)
    }
}

/// Review manifests submitted in a pull request (see `review`), writing the
/// comment to `out`, or an empty file when none needs it. Fails when one is
/// not ready to merge.
fn review_files(dir: &Path, out: &Path, files: &[&str]) -> Result<(), Vec<String>> {
    let policy = match std::fs::read_to_string(dir.join("security.toml")) {
        Ok(t) => Policy::parse(&t).map_err(|e| vec![format!("security.toml: {e}")])?,
        Err(_) => Policy::default(),
    };
    let mut vt = review::VirusTotal::from_env();
    let now = now_secs();
    let apps: Vec<audit::AppReview> = files
        .iter()
        .filter_map(|f| {
            review::review_one(
                dir,
                Path::new(f),
                &policy,
                vt.as_mut().map(|v| v as &mut dyn review::Scanner),
                &mut review::GitHub,
                now,
            )
        })
        .collect();
    for a in &apps {
        for c in &a.checks {
            println!("{}: {}: {:?}: {}", a.id, c.name, c.outcome, c.detail);
        }
    }
    write_json(out, &apps)
}

/// The sandbox's check for each reviewed app, from the runs the workflow
/// made: `<runs>/<app>/<n>/program` names what ran, and `trace/trace.<pid>`
/// is what `strace -ff` saw.
fn sandbox_report(review: &Path, runs: &Path, out: &Path) -> Result<(), Vec<String>> {
    let apps: Vec<audit::AppReview> = read_json(review)?;
    let mut parts = Vec::new();
    for app in &apps {
        let Some(target) = &app.target else { continue };
        let check = |o, d: String| audit::Check::new(audit::SANDBOX, o, d);
        let c = if target.linux.is_none() {
            if target.downloads {
                check(audit::Outcome::Human, "No Linux x86-64 build to run.".into())
            } else {
                check(
                    audit::Outcome::Pass,
                    "Nothing to run: it installs through package managers.".into(),
                )
            }
        } else {
            sandbox_check(&runs.join(&app.id))
        };
        println!("{}: {:?}: {}", app.id, c.outcome, c.detail);
        parts.push(audit::Part {
            app: app.id.clone(),
            check: c,
        });
    }
    write_json(out, &parts)
}

fn sandbox_check(dir: &Path) -> audit::Check {
    use audit::Outcome;
    const HOME: &str = "/home/sandbox";
    let check = |o, d: String| audit::Check::new(audit::SANDBOX, o, d);
    let mut started = Vec::new();
    let mut findings: Vec<String> = Vec::new();
    let runs = std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>());
    for run in runs.unwrap_or_default() {
        let Ok(program) = std::fs::read_to_string(run.join("program")) else {
            continue;
        };
        let program = program.trim().to_string();
        let mut traces = BTreeMap::new();
        for f in std::fs::read_dir(run.join("trace")).into_iter().flatten().flatten() {
            let name = f.file_name().to_string_lossy().to_string();
            if let Some(pid) = name.strip_prefix("trace.").and_then(|p| p.parse::<u32>().ok()) {
                traces.insert(pid, std::fs::read_to_string(f.path()).unwrap_or_default());
            }
        }
        let trace = audit::program_trace(&traces, &program);
        if audit::sandbox_started(&trace, &program) {
            started.push(program.clone());
        }
        for f in audit::sandbox_findings(&trace, &program, HOME) {
            if !findings.contains(&f) {
                findings.push(f);
            }
        }
    }
    let name = |p: &str| audit::plain(p.rsplit('/').next().unwrap_or(p));
    if !findings.is_empty() {
        let shown: Vec<String> = findings.iter().take(8).map(|f| audit::plain(f)).collect();
        return check(
            Outcome::Human,
            format!(
                "With no network, run with `--help`, `--version` or no arguments, it did more than print: {}.",
                shown.join("; ")
            ),
        );
    }
    if started.is_empty() {
        return check(Outcome::Human, "None of its programs started in the sandbox.".into());
    }
    started.sort();
    started.dedup();
    let names: Vec<String> = started.iter().map(|p| format!("'{}'", name(p))).collect();
    check(
        Outcome::Pass,
        format!(
            "Ran {} with `--help`, `--version` and no arguments, with no network and fake credentials in its home: it did nothing a maintainer needs to see.",
            names.join(", ")
        ),
    )
}

/// Combine the review with the other jobs' parts (every `*.json` in
/// `parts`) into the comment. Prints `outcome=` and `until=` lines for
/// `$GITHUB_OUTPUT`.
fn verdict(review: &Path, parts: &Path, out: &Path, auto: bool) -> Result<(), Vec<String>> {
    let apps: Vec<audit::AppReview> = read_json(review)?;
    let mut all = Vec::new();
    for f in std::fs::read_dir(parts).into_iter().flatten().flatten() {
        if f.path().extension().is_some_and(|e| e == "json") {
            all.extend(read_json::<Vec<audit::Part>>(&f.path())?);
        }
    }
    let Some(v) = audit::verdict(apps, all, auto) else {
        println!("outcome=none");
        return Ok(());
    };
    std::fs::write(out, &v.comment).map_err(|e| vec![format!("{}: {e}", out.display())])?;
    let outcome = match v.outcome {
        audit::Outcome::Pass => "pass",
        audit::Outcome::Wait => "wait",
        audit::Outcome::Human => "human",
        audit::Outcome::Fail => "fail",
    };
    println!("outcome={outcome}");
    println!("until={}", v.until.unwrap_or_default());
    Ok(())
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, Vec<String>> {
    let text = std::fs::read_to_string(path).map_err(|e| vec![format!("{}: {e}", path.display())])?;
    serde_json::from_str(&text).map_err(|e| vec![format!("{}: {e}", path.display())])
}

fn write_json<T: serde::Serialize>(path: &Path, value: &T) -> Result<(), Vec<String>> {
    let text = serde_json::to_string_pretty(value).map_err(|e| vec![e.to_string()])?;
    std::fs::write(path, text).map_err(|e| vec![format!("{}: {e}", path.display())])
}

/// Leave out applications that are blocked as a whole.
fn without_blocked(manifests: Vec<Manifest>, policy: &Policy) -> Vec<Manifest> {
    manifests
        .into_iter()
        .filter(|m| match policy.blocks_app(&m.id) {
            Some(b) => {
                println!("{}: left out: blocked in security.toml ({})", m.id, b.reason);
                false
            }
            None => true,
        })
        .collect()
}

/// Split off the applications that `previous` already has with the same
/// manifest and a release that is not blocked. The rest must be looked up.
fn reuse(manifests: Vec<Manifest>, previous: Vec<App>, policy: &Policy) -> (Vec<App>, Vec<Manifest>) {
    let mut known: BTreeMap<String, App> = previous.into_iter().map(|a| (a.manifest.id.clone(), a)).collect();
    let (mut same, mut changed) = (Vec::new(), Vec::new());
    for m in manifests {
        match known.remove(&m.id) {
            Some(mut a) if same_manifest(&a, &m) && !release_blocked(&a, policy) => {
                relabel(&mut a, now_secs());
                same.push(a)
            }
            _ => changed.push(m),
        }
    }
    (same, changed)
}

/// The index's copy of a manifest leaves out what it carries in `meta`.
fn same_manifest(previous: &App, m: &Manifest) -> bool {
    let mut known = previous.manifest.clone();
    known.unofficial.clone_from(&previous.meta.unofficial);
    known.keywords.clone_from(&previous.meta.keywords);
    known == *m
}

/// The previous entry, with its release, but with what was just learnt
/// about the repository itself, so a kept entry is labelled like a fresh one.
fn with_repo_facts(prev: &App, fresh: &App) -> App {
    let mut kept = prev.clone();
    kept.meta.stars = fresh.meta.stars;
    kept.meta.created_at.clone_from(&fresh.meta.created_at);
    kept.meta.new_project = fresh.meta.new_project;
    kept.meta.funding.clone_from(&fresh.meta.funding);
    kept
}

/// The donation links in the repository's funding file, else in the
/// owner's `.github` repository, where GitHub also looks. An error when the
/// answer is unknown, not when there is no file.
fn funding_links(owner: &str, repo: &str, branch: &str) -> rustyard_core::Result<Vec<funding::Link>> {
    let text = funding_text(
        |repo, branch, path| github::raw_file(owner, repo, branch, path),
        repo,
        branch,
    )?;
    Ok(text.map(|t| funding::parse(&t)).unwrap_or_default())
}

/// The funding file `read` finds first. A file that could not be read may be
/// the one that counts, so it stops the search rather than being skipped.
fn funding_text(
    read: impl Fn(&str, &str, &str) -> rustyard_core::Result<Option<String>>,
    repo: &str,
    branch: &str,
) -> rustyard_core::Result<Option<String>> {
    let first = |repo: &str, branch: &str| -> rustyard_core::Result<Option<String>> {
        for path in funding::PATHS {
            if let Some(text) = read(repo, branch, path)? {
                return Ok(Some(text));
            }
        }
        Ok(None)
    };
    match first(repo, branch)? {
        None if repo != ".github" => first(".github", "HEAD"),
        found => Ok(found),
    }
}

/// A reused entry gets its New project label from what it already knows,
/// so the label changes without a full build when a project comes of age.
fn relabel(app: &mut App, now: u64) {
    if let Some(created) = app.meta.created_at.as_deref() {
        app.meta.new_project = !established(app.meta.stars, Some(created), now);
    }
}

/// Rustyard lists open-source applications only. `Ok(Some(_))` is a line
/// for the reviewer when GitHub cannot tell which license the repository
/// has. `root` lists the repository's top level, read only when GitHub
/// found no license, since it misses some layouts (a `LICENSES` folder).
fn license_check(
    license: Option<&github::License>,
    root: impl FnOnce() -> Result<Vec<String>, String>,
) -> Result<Option<String>, String> {
    const UNRECOGNISED: &str = "GitHub does not recognise the license: check that it is open source";
    match license.and_then(|l| l.spdx_id.as_deref()) {
        Some("NOASSERTION") => Ok(Some(UNRECOGNISED.into())),
        Some(_) => Ok(None),
        None if root()?.iter().any(|n| is_license_name(n)) => Ok(Some(UNRECOGNISED.into())),
        None => Err("the repository has no license, so it is not open source: \
             add a LICENSE file with an open-source license"
            .into()),
    }
}

fn is_license_name(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    ["LICENSE", "LICENCE", "COPYING"].iter().any(|p| n.starts_with(p))
}

fn release_blocked(app: &App, policy: &Policy) -> bool {
    app.meta
        .latest_version
        .as_deref()
        .is_some_and(|v| policy.blocks_version(app.id(), v).is_some())
}

/// Holds and warnings per application, for `alerts.md`.
#[derive(Debug, Default)]
struct Alerts(BTreeMap<String, Vec<String>>);

impl Alerts {
    fn add(&mut self, id: &str, line: String) {
        println!("{id}: {line}");
        self.0.entry(id.to_string()).or_default().push(line);
    }

    /// One `### id` section per application. The workflow opens or updates an issue for each.
    fn markdown(&self) -> String {
        self.0
            .iter()
            .map(|(id, lines)| {
                let items: String = lines.iter().map(|l| format!("- {l}\n")).collect();
                format!("### {id}\n\n{items}\n")
            })
            .collect()
    }
}

/// Choose each looked-up application's entry: the fresh one, or the previous
/// one while a change waits for a maintainer, or when the fresh one is older.
fn reconcile(
    resolved: Vec<Resolved>,
    before: &BTreeMap<String, App>,
    policy: &Policy,
    alerts: &mut Alerts,
) -> Vec<App> {
    let mut apps = Vec::new();
    for mut r in resolved {
        let id = r.app.manifest.id.clone();
        if r.funding_unknown
            && let Some(prev) = before.get(&id)
        {
            r.app.meta.funding.clone_from(&prev.meta.funding);
        }
        for w in &r.warn {
            alerts.add(&id, format!("Warning: {w}"));
        }
        let Some(prev) = before.get(&id) else {
            apps.push(r.app);
            continue;
        };
        let prev_ok = !release_blocked(prev, policy);
        let verdict = compare(prev, &r.app, policy);
        for w in verdict.warn {
            alerts.add(&id, format!("Warning: {w}"));
        }
        let prev_version = prev.meta.latest_version.as_deref().unwrap_or("its previous entry");
        if !verdict.hold.is_empty() {
            for h in verdict.hold {
                alerts.add(&id, format!("Held: {h}"));
            }
            if prev_ok {
                alerts.add(
                    &id,
                    format!("Rustyard keeps offering {prev_version} until this is resolved."),
                );
                apps.push(with_repo_facts(prev, &r.app));
            } else {
                alerts.add(
                    &id,
                    format!("Left out: {prev_version} is blocked, so there is nothing safe to offer."),
                );
            }
            continue;
        }
        let fresh_version = r.app.meta.latest_version.as_deref();
        // Never go back to an older release than the index already offered.
        let older = matches!(
            (prev.meta.latest_version.as_deref(), fresh_version),
            (Some(p), Some(f)) if version::compare(f, p) == std::cmp::Ordering::Less
        );
        if older
            && prev_ok
            && prev.meta.latest_version.is_some()
            && prev.meta.latest_version.as_deref() != fresh_version
        {
            println!(
                "{id}: keeping {prev_version} rather than {}",
                fresh_version.unwrap_or("the new release")
            );
            // The ids passed the comparison, so record them for the next one.
            let mut kept = with_repo_facts(prev, &r.app);
            kept.meta.repo_id = r.app.meta.repo_id;
            kept.meta.owner_id = r.app.meta.owner_id;
            apps.push(kept);
            continue;
        }
        apps.push(r.app);
    }
    apps
}

/// `n` application ids spread evenly over the registry, the same ones for
/// the same registry.
fn sample(manifests: &[Manifest], n: usize) -> BTreeSet<String> {
    let mut ids: Vec<&str> = manifests.iter().map(|m| m.id.as_str()).collect();
    ids.sort_unstable();
    if n == 0 || ids.is_empty() {
        return BTreeSet::new();
    }
    let step = (ids.len() / n).max(1);
    ids.into_iter().step_by(step).take(n).map(str::to_string).collect()
}

fn build(dir: &Path, out: &Path, options: &BuildOptions) -> Result<(), Vec<String>> {
    let BuildOptions {
        previous,
        full,
        sample: sample_size,
        compat,
    } = *options;
    let (manifests, incumbents, policy) = validate(dir)?;
    let compat = match compat {
        Some(p) => {
            let at = |e: String| vec![format!("{}: {e}", p.display())];
            let bytes = std::fs::read(p).map_err(|e| at(e.to_string()))?;
            Some(compat::Results::parse(&bytes).map_err(|e| at(e.to_string()))?)
        }
        None => None,
    };
    let previous = match previous {
        Some(p) => {
            let at = |e: String| vec![format!("{}: {e}", p.display())];
            let bytes = std::fs::read(p).map_err(|e| at(e.to_string()))?;
            Index::parse(&bytes).map_err(|e| at(e.to_string()))?.apps
        }
        None => Vec::new(),
    };
    let before: BTreeMap<String, App> = previous.iter().map(|a| (a.manifest.id.clone(), a.clone())).collect();
    let manifests = without_blocked(manifests, &policy);
    let (mut apps, changed) = if full {
        (Vec::new(), manifests)
    } else {
        let sampled = sample(&manifests, sample_size);
        let (fresh, rest): (Vec<_>, Vec<_>) = manifests.into_iter().partition(|m| sampled.contains(&m.id));
        let (apps, mut changed) = reuse(rest, previous, &policy);
        changed.extend(fresh);
        (apps, changed)
    };
    println!("{} applications unchanged, {} to look up", apps.len(), changed.len());
    let mut alerts = Alerts::default();
    let resolved = resolve(changed, &policy)?;
    apps.extend(reconcile(resolved, &before, &policy, &mut alerts));
    if let Some(a) = apps.iter().find(|a| release_blocked(a, &policy)) {
        return Err(vec![format!("{}: the index would offer a blocked release", a.id())]);
    }
    check_attestations(&mut apps, &before, &mut |owner, repo, sha| {
        github::attested(owner, repo, sha).map_err(|e| e.to_string())
    });
    hold_weaker_releases(&mut apps, &before, &policy, &mut alerts);
    let rustyard = github::latest_release(self_update::OWNER, self_update::REPO)
        .map_err(|e| vec![format!("Rustyard's own release: {e}")])?
        .map(|r| self_update::Release {
            version: r.tag_name.clone(),
            assets: r.assets(),
        });
    // After `reconcile`, so changes are compared with every file of the fresh release.
    for a in &mut apps {
        assets::prune(&a.manifest, &mut a.meta.assets);
        a.meta.tested = tests_of(a, compat.as_ref());
    }
    apps.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
    let index = Index {
        schema: SCHEMA,
        generated_at: rfc3339(now_secs()),
        apps,
        incumbents,
        rustyard,
        blocked: policy.block.clone(),
    };
    index.validate().map_err(|e| vec![e.to_string()])?;
    let json = serde_json::to_string(&index).map_err(|e| vec![e.to_string()])?;
    std::fs::write(out, json + "\n").map_err(|e| vec![format!("{}: {e}", out.display())])?;
    println!("wrote {} applications to {}", index.apps.len(), out.display());
    let alerts_file = out.with_file_name("alerts.md");
    if alerts.0.is_empty() {
        let _ = std::fs::remove_file(&alerts_file);
    } else {
        std::fs::write(&alerts_file, alerts.markdown()).map_err(|e| vec![format!("{}: {e}", alerts_file.display())])?;
        println!(
            "{} applications need a maintainer: see {}",
            alerts.0.len(),
            alerts_file.display()
        );
    }
    Ok(())
}

/// The compatibility tests that describe what `app` offers: from `compat`
/// when the build has the results file, else those it already carries.
fn tests_of(app: &App, compat: Option<&compat::Results>) -> Vec<compat::Report> {
    match compat {
        Some(results) => results.current(app),
        None => app.meta.tested.iter().filter(|r| r.describes(app)).cloned().collect(),
    }
}

/// The filter `files` and clients use for `os`; `None` when the platform
/// installs from a package manager or a fixed URL.
fn release_filter(m: &Manifest, os: Os, allow_deb: bool, allow_rpm: bool) -> Option<Filter<'_>> {
    let o = m.install.get(&os);
    let format = match o.map(|o| o.source()) {
        Some(Ok(Source::Package(_) | Source::Url(_))) => return None,
        Some(Ok(Source::Release(format))) => format,
        _ => None,
    };
    Some(Filter {
        pattern: o.and_then(|o| o.asset_pattern.as_deref()),
        arches: o.map_or(&[], |o| o.arches.as_slice()),
        format,
        allow_deb,
        allow_rpm,
    })
}

/// The release files a client may install: the one each platform picks,
/// with and without dpkg and rpm on the system.
fn offered_files(m: &Manifest, assets: &[assets::Asset]) -> Vec<assets::Asset> {
    let mut offered: Vec<assets::Asset> = Vec::new();
    for target in Platform::TARGETS {
        for (deb, rpm) in [(false, false), (true, false), (false, true), (true, true)] {
            let Some(filter) = release_filter(m, target.os, deb, rpm) else {
                continue;
            };
            if let Resolution::Selected { asset, .. } = assets::resolve(assets, target, filter)
                && !offered.contains(asset)
            {
                offered.push(asset.clone());
            }
        }
    }
    offered
}

/// The release file Linux x86-64 installs: a plain build before a .deb or .rpm.
fn linux_file(m: &Manifest, assets: &[assets::Asset]) -> Option<assets::Asset> {
    let target = Platform::TARGETS
        .into_iter()
        .find(|p| p.os == Os::Linux && p.arch == rustyard_core::platform::Arch::X86_64)?;
    [(false, false), (true, false), (false, true)]
        .into_iter()
        .find_map(
            |(deb, rpm)| match assets::resolve(assets, target, release_filter(m, Os::Linux, deb, rpm)?) {
                Resolution::Selected { asset, .. } => Some(asset.clone()),
                _ => None,
            },
        )
}

/// Record which offered files of each new project GitHub has a build
/// attestation for. A file the previous index (`before`) has an answer for
/// keeps it, so only new files cost a request.
fn check_attestations(
    apps: &mut [App],
    before: &BTreeMap<String, App>,
    lookup: &mut dyn FnMut(&str, &str, &str) -> Result<bool, String>,
) {
    let seen = |a: &App| -> Vec<(String, bool)> {
        offered_files(&a.manifest, &a.meta.assets)
            .iter()
            .filter_map(|f| f.digest.as_deref().and_then(virustotal::sha256_of))
            .map(|sha| {
                let sha = sha.to_ascii_lowercase();
                let yes = a.meta.attested.contains(&sha);
                (sha, yes)
            })
            .collect()
    };
    let known: BTreeMap<String, bool> = before.values().filter(|a| a.new_project()).flat_map(seen).collect();
    for app in apps.iter_mut() {
        if !app.new_project() {
            app.meta.attested.clear();
            continue;
        }
        let Some((owner, repo)) = app.manifest.github().map(|(o, r)| (o.to_string(), r.to_string())) else {
            continue;
        };
        let mut attested = Vec::new();
        for (sha, _) in seen(app) {
            let yes = match known.get(&sha) {
                Some(&yes) => yes,
                None => lookup(&owner, &repo, &sha).unwrap_or_else(|e| {
                    println!("{}: build attestation: {e}", app.id());
                    false
                }),
            };
            if yes && !attested.contains(&sha) {
                attested.push(sha);
            }
        }
        app.meta.attested = attested;
    }
}

/// Fetch and check every application, printing what each installs per platform.
fn resolve(manifests: Vec<Manifest>, policy: &Policy) -> Result<Vec<Resolved>, Vec<String>> {
    let mut results: Vec<Result<Option<Resolved>, String>> = Vec::new();
    for chunk in manifests.chunks(8) {
        let batch: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = chunk
                .iter()
                .cloned()
                .map(|m| s.spawn(move || enrich(m, policy)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err("worker panicked".into())))
                .collect()
        });
        results.extend(batch);
    }
    let mut resolved = Vec::new();
    let mut errors = Vec::new();
    for r in results {
        match r {
            Ok(Some(r)) => {
                let app = &r.app;
                println!(
                    "{} {} ({}★, {}% Rust)",
                    app.manifest.id,
                    app.meta
                        .latest_version
                        .as_deref()
                        .map(version::display)
                        .unwrap_or("no release"),
                    app.meta.stars,
                    app.meta.rust_percent
                );
                for line in &r.report {
                    println!("    {line}");
                }
                if app.meta.platforms.is_empty() && app.manifest.kind == Kind::Application {
                    errors.push(format!("{}: no installation method on any platform", app.manifest.id));
                }
                resolved.push(r);
            }
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() { Ok(resolved) } else { Err(errors) }
}

/// Whether the crate `name` on crates.io is the program from this repository.
/// Anyone can publish a name that another project only uses in its Cargo.toml,
/// and Rustyard would install it. No answer counts as no.
fn on_crates_io(name: &str, owner: &str, repo: &str) -> bool {
    // crates.io allows one request a second.
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let turn = TURN.lock();
    let reply = net::get_text(&format!("https://crates.io/api/v1/crates/{name}"));
    std::thread::sleep(std::time::Duration::from_secs(1));
    drop(turn);
    reply.is_ok_and(|json| is_program_from(&json, owner, repo))
}

/// Read a crates.io reply: the crate names this repository as its own, and
/// its default version has a program to install.
fn is_program_from(json: &str, owner: &str, repo: &str) -> bool {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return false;
    };
    let krate = &v["crate"];
    let url = krate["repository"].as_str().unwrap_or_default().to_lowercase();
    let mut parts = url.trim_start_matches("https://").split('/');
    let same = parts.next() == Some("github.com")
        && parts.next() == Some(owner.to_lowercase().as_str())
        && parts.next().map(|r| r.trim_end_matches(".git")) == Some(repo.to_lowercase().as_str());
    let program = v["versions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|r| r["num"] == krate["default_version"] && r["bin_names"].as_array().is_some_and(|b| !b.is_empty()));
    same && program
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustyard_core::registry::bundled;

    #[test]
    fn only_changed_manifests_are_looked_up() {
        let previous = Index::parse(bundled().as_bytes()).unwrap().apps;
        let mut manifests: Vec<_> = previous.iter().map(|a| a.manifest.clone()).collect();
        manifests[0].name.push('!');
        manifests[1].id = "new-app".into();
        let (same, changed) = reuse(manifests, previous.clone(), &Policy::default());
        assert_eq!(same, previous[2..]);
        assert_eq!(changed.len(), 2);
    }

    fn registry(name: &str, apps: &[(&str, &str)]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rustyard-registry-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("apps")).unwrap();
        for (id, repo) in apps {
            let text = format!(
                "name = \"{id}\"\nrepository = \"https://github.com/{repo}\"\nalternatives_to = [\"grep\"]\ncategory = \"terminal\"\n"
            );
            std::fs::write(dir.join("apps").join(format!("{id}.toml")), text).unwrap();
        }
        std::fs::write(
            dir.join("incumbents.toml"),
            "[[incumbent]]\nid = \"grep\"\nname = \"grep\"\ncommands = [\"grep\"]\n",
        )
        .unwrap();
        dir
    }

    fn manifests(name: &str) -> Vec<Manifest> {
        let dir = registry(name, &[("one", "a/one"), ("two", "a/two"), ("three", "a/three")]);
        let (m, _, _) = validate(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        m
    }

    fn ids(m: &[Manifest]) -> Vec<&str> {
        m.iter().map(|m| m.id.as_str()).collect()
    }

    #[test]
    fn select_keeps_only_the_named_manifests() {
        let chosen = select(manifests("subset"), &["two", "one"]).unwrap();
        assert_eq!(ids(&chosen), ["one", "two"]);
    }

    #[test]
    fn select_lists_each_manifest_once() {
        let chosen = select(manifests("dupes"), &["two", "two"]).unwrap();
        assert_eq!(ids(&chosen), ["two"]);
    }

    #[test]
    fn select_with_no_ids_selects_nothing() {
        assert!(select(manifests("none"), &[]).unwrap().is_empty());
    }

    #[test]
    fn select_rejects_an_id_without_a_manifest() {
        let errors = select(manifests("unknown"), &["one", "four"]).unwrap_err();
        assert_eq!(errors, ["no manifest with id `four` (expected apps/four.toml)"]);
    }

    #[test]
    fn check_still_validates_the_whole_registry() {
        // `two` duplicates `one`'s repository, so checking no application at all must still fail.
        let dir = registry("whole", &[("one", "a/one"), ("two", "a/one"), ("three", "a/three")]);
        let errors = check(&dir, &[]).unwrap_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(errors, ["`two` and `one` list the same repository"]);
    }

    fn write_app(dir: &Path, id: &str, alternatives: &str) {
        std::fs::write(
            dir.join("apps").join(format!("{id}.toml")),
            format!(
                "name = \"{id}\"\nrepository = \"https://github.com/a/{id}\"\nalternatives_to = [{alternatives}]\n"
            ),
        )
        .unwrap();
    }

    const UNTEMPLATED: &str = r#"{ name = "grep", relation = "partial", notes = "Older note." }"#;
    const DONE: &str =
        r#"{ name = "ag", relation = "partial", notes = "No PCRE.", compared_on = "linux", checked = "2026-12-18" }"#;

    #[test]
    fn partials_checks_only_what_a_change_adds() {
        let base = registry("partials-base", &[]);
        let head = registry("partials-head", &[]);
        write_app(&base, "kept", UNTEMPLATED);
        write_app(&head, "kept", UNTEMPLATED);
        write_app(&head, "added", &format!("{UNTEMPLATED}, {DONE}"));
        write_app(&base, "edited", UNTEMPLATED);
        write_app(&head, "edited", &UNTEMPLATED.replace("Older", "Newer"));
        let errors = partials(&base, &head, &["kept", "added", "edited"], "2026-12-19").unwrap_err();
        for d in [base, head] {
            std::fs::remove_dir_all(d).unwrap();
        }
        assert_eq!(
            errors,
            [
                "apps/added.toml: the partial alternative `grep` needs `compared_on`, `checked`",
                "apps/edited.toml: the partial alternative `grep` needs `compared_on`, `checked`",
            ]
        );
    }

    #[test]
    fn partials_rejects_a_check_in_the_future() {
        let base = registry("partials-future-base", &[]);
        let head = registry("partials-future-head", &[]);
        write_app(&head, "new", DONE);
        let errors = partials(&base, &head, &["new"], "2026-12-17").unwrap_err();
        let ok = partials(&base, &head, &["new"], "2026-12-18");
        for d in [base, head] {
            std::fs::remove_dir_all(d).unwrap();
        }
        assert_eq!(errors, ["apps/new.toml: `ag` is checked on 2026-12-18, after today"]);
        assert_eq!(ok, Ok(()));
    }

    #[test]
    fn check_without_ids_needs_no_network() {
        let dir = registry("offline", &[("one", "a/one")]);
        let result = check(&dir, &[]);
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn every_replaced_program_must_be_in_incumbents_toml() {
        let dir = registry("unknown-incumbent", &[("one", "a/one")]);
        assert!(validate(&dir).is_ok());
        std::fs::write(
            dir.join("apps").join("one.toml"),
            "name = \"one\"\nrepository = \"https://github.com/a/one\"\nalternatives_to = [\"GREP\", \"ack\"]\ncategory = \"terminal\"\n",
        )
        .unwrap();
        let errors = validate(&dir).unwrap_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            errors,
            ["apps/one.toml: `ack` is not in incumbents.toml. Add it there, or use a name or alias it already has."]
        );
    }

    #[test]
    fn validate_reads_security_toml() {
        let dir = registry("security", &[("one", "a/one")]);
        std::fs::write(
            dir.join("security.toml"),
            "[[block]]\napp = \"one\"\nreason = \"\"\ndate = \"2026-12-17\"\n\n[[accept]]\napp = \"two\"\nrepo_id = 1\n",
        )
        .unwrap();
        let errors = validate(&dir).unwrap_err();
        std::fs::write(
            dir.join("security.toml"),
            "[[block]]\napp = \"one\"\nreason = \"x\"\ndate = \"2026-12-17\"\n",
        )
        .unwrap();
        let (_, _, policy) = validate(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(
            errors,
            [
                "security.toml: block `one`: `reason` is empty",
                "security.toml: accept: no application `two`"
            ]
        );
        assert!(policy.blocks_app("one").is_some());
    }

    #[test]
    fn check_rejects_an_unknown_id_before_any_request() {
        let dir = registry("missing", &[("one", "a/one")]);
        let errors = check(&dir, &["gone"]).unwrap_err();
        std::fs::remove_dir_all(dir).unwrap();
        assert_eq!(errors, ["no manifest with id `gone` (expected apps/gone.toml)"]);
    }

    fn release(tag: &str, published: &str) -> github::Release {
        github::Release {
            tag_name: tag.into(),
            published_at: Some(published.into()),
            draft: false,
            prerelease: false,
            assets: vec![github::ReleaseAsset {
                name: "tool-x86_64-unknown-linux-gnu.tar.gz".into(),
                browser_download_url: format!("https://example.com/{tag}.tar.gz"),
                size: 1,
                digest: None,
                uploader: None,
            }],
        }
    }

    const OLD: &str = "2026-12-01T00:00:00Z";
    const NEW: &str = "2026-12-16T00:00:00Z";

    fn pick(policy: &Policy, latest: github::Release, recent: Vec<github::Release>) -> (Picked, bool) {
        let mut asked = false;
        let picked = pick_release(
            "tool",
            Some(latest),
            || {
                asked = true;
                Ok(recent)
            },
            policy,
            &mut Vec::new(),
        )
        .unwrap();
        (picked, asked)
    }

    fn tag(p: &Picked) -> Option<&str> {
        p.release.as_ref().map(|r| r.tag_name.as_str())
    }

    #[test]
    fn the_newest_release_is_offered_the_day_it_is_published() {
        let (p, asked) = pick(&Policy::default(), release("v3", NEW), vec![]);
        assert_eq!((tag(&p), asked), (Some("v3"), false));
    }

    #[test]
    fn a_blocked_release_gives_way_even_when_old() {
        let policy =
            Policy::parse("[[block]]\napp = \"tool\"\nversions = [\"v2\"]\nreason = \"x\"\ndate = \"2026-12-17\"\n")
                .unwrap();
        let (p, _) = pick(
            &policy,
            release("v2", OLD),
            vec![release("v2", OLD), release("v1", OLD)],
        );
        assert_eq!(tag(&p), Some("v1"));
    }

    #[test]
    fn nothing_is_offered_when_every_release_is_blocked() {
        let policy = Policy::parse(
            "[[block]]\napp = \"tool\"\nversions = [\"v1\", \"v2\"]\nreason = \"x\"\ndate = \"2026-12-17\"\n",
        )
        .unwrap();
        let (p, _) = pick(
            &policy,
            release("v2", NEW),
            vec![release("v2", NEW), release("v1", OLD)],
        );
        assert_eq!((tag(&p), p.all_blocked), (None, true));
    }

    fn app(version: &str, repo_id: Option<u64>, owner_id: Option<u64>, files: &[(&str, &str)]) -> App {
        let manifest = Manifest::parse(
            "name = \"tool\"\nrepository = \"https://github.com/a/tool\"\nalternatives_to = [\"grep\"]\ncategory = \"terminal\"\n",
            "tool",
        )
        .unwrap();
        App {
            manifest,
            meta: Meta {
                latest_version: Some(version.into()),
                repo_id,
                owner_id,
                assets: files
                    .iter()
                    .map(|(name, digest)| assets::Asset {
                        name: name.to_string(),
                        url: format!("https://example.com/{name}"),
                        size: 1,
                        digest: Some(digest.to_string()),
                    })
                    .collect(),
                ..Meta::default()
            },
        }
    }

    const TAR: &str = "tool-x86_64-unknown-linux-gnu.tar.gz";

    #[test]
    fn an_entry_with_unofficial_and_keywords_is_reused_until_they_change() {
        let mut m = app("v1", Some(1), Some(9), &[]).manifest;
        m.unofficial = Some("Discord".into());
        m.keywords = vec!["chat".into()];
        let mut prev = app("v1", Some(1), Some(9), &[]);
        prev.meta.unofficial.clone_from(&m.unofficial);
        prev.meta.keywords.clone_from(&m.keywords);
        assert!(same_manifest(&prev, &m));
        m.keywords.push("voice".into());
        assert!(!same_manifest(&prev, &m));
    }

    #[test]
    fn a_recreated_repository_is_held_unless_accepted() {
        let prev = app("v1", Some(1), Some(9), &[]);
        let fresh = app("v2", Some(2), Some(9), &[]);
        let v = compare(&prev, &fresh, &Policy::default());
        assert_eq!(v.hold.len(), 1, "{v:?}");
        assert!(v.hold[0].contains("repo_id = 2"), "{v:?}");
        let accepted = Policy::parse("[[accept]]\napp = \"tool\"\nrepo_id = 2\n").unwrap();
        assert_eq!(compare(&prev, &fresh, &accepted), Verdict::default());
    }

    #[test]
    fn a_new_owner_is_held_unless_accepted() {
        let prev = app("v1", Some(1), Some(9), &[]);
        let fresh = app("v1", Some(1), Some(10), &[]);
        assert_eq!(compare(&prev, &fresh, &Policy::default()).hold.len(), 1);
        let accepted = Policy::parse("[[accept]]\napp = \"tool\"\nowner_id = 10\n").unwrap();
        assert!(compare(&prev, &fresh, &accepted).hold.is_empty());
    }

    #[test]
    fn a_file_replaced_under_the_same_version_is_held() {
        let prev = app("v1", Some(1), Some(9), &[(TAR, "sha256:aa")]);
        let same = app("v1", Some(1), Some(9), &[(TAR, "sha256:aa")]);
        let swapped = app("v1", Some(1), Some(9), &[(TAR, "sha256:bb")]);
        let next = app("v2", Some(1), Some(9), &[(TAR, "sha256:bb")]);
        assert_eq!(compare(&prev, &same, &Policy::default()), Verdict::default());
        assert_eq!(compare(&prev, &swapped, &Policy::default()).hold.len(), 1);
        assert_eq!(compare(&prev, &next, &Policy::default()), Verdict::default());
    }

    #[test]
    fn the_first_run_with_ids_has_nothing_to_compare() {
        let prev = app("v1", None, None, &[]);
        let fresh = app("v1", Some(1), Some(9), &[]);
        assert_eq!(compare(&prev, &fresh, &Policy::default()), Verdict::default());
    }

    #[test]
    fn lost_checksums_and_a_switch_to_installers_are_warnings() {
        let prev = app(
            "v1",
            None,
            None,
            &[(TAR, "x"), ("tool-x86_64-unknown-linux-gnu.tar.gz.sha256", "y")],
        );
        let fresh = app("v2", None, None, &[("tool-x86_64-pc-windows-msvc.msi", "z")]);
        let v = compare(&prev, &fresh, &Policy::default());
        assert!(v.hold.is_empty());
        assert_eq!(v.warn.len(), 2, "{v:?}");
    }

    fn resolved(app: App) -> Resolved {
        Resolved {
            app,
            report: vec![],
            warn: vec![],
            funding_unknown: false,
        }
    }

    #[test]
    fn a_hold_keeps_the_previous_entry_and_raises_an_alert() {
        let prev = app("v1", Some(1), Some(9), &[]);
        let before = BTreeMap::from([("tool".to_string(), prev.clone())]);
        let mut alerts = Alerts::default();
        let apps = reconcile(
            vec![resolved(app("v2", Some(2), Some(9), &[]))],
            &before,
            &Policy::default(),
            &mut alerts,
        );
        assert_eq!(apps, [prev]);
        assert!(
            alerts.markdown().starts_with("### tool\n\n- Held: "),
            "{}",
            alerts.markdown()
        );
    }

    #[test]
    fn a_hold_on_a_blocked_release_leaves_the_app_out() {
        let policy =
            Policy::parse("[[block]]\napp = \"tool\"\nversions = [\"v1\"]\nreason = \"x\"\ndate = \"2026-12-17\"\n")
                .unwrap();
        let before = BTreeMap::from([("tool".to_string(), app("v1", Some(1), Some(9), &[]))]);
        let mut alerts = Alerts::default();
        let apps = reconcile(
            vec![resolved(app("v2", Some(2), Some(9), &[]))],
            &before,
            &policy,
            &mut alerts,
        );
        assert!(apps.is_empty());
        assert!(alerts.markdown().contains("Left out"));
    }

    const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    #[test]
    fn reused_entries_are_relabelled() {
        let mut a = new_project(&[TAR]);
        a.meta.new_project = false;
        a.meta.stars = 5;
        a.meta.created_at = Some("2026-12-01T00:00:00Z".into());
        relabel(&mut a, 1_797_500_000);
        assert!(a.meta.new_project);
        a.meta.stars = 500;
        a.meta.created_at = Some("2024-01-01T00:00:00Z".into());
        relabel(&mut a, 1_797_500_000);
        assert!(!a.meta.new_project);
        a.meta.created_at = None;
        a.meta.new_project = true;
        relabel(&mut a, 1_797_500_000);
        assert!(a.meta.new_project);
    }

    #[test]
    fn a_repository_needs_a_license() {
        let l = |id: &str| github::License {
            spdx_id: Some(id.into()),
        };
        let root = |names: &[&str]| {
            let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
            move || Ok(names)
        };
        let unread = || -> Result<Vec<String>, String> { panic!("read the repository for a known license") };
        assert_eq!(license_check(Some(&l("MIT")), unread), Ok(None));
        assert!(license_check(Some(&l("NOASSERTION")), unread).unwrap().is_some());
        assert!(license_check(None, root(&["README.md", "src"])).is_err());
        assert!(license_check(Some(&github::License { spdx_id: None }), root(&[])).is_err());
        assert!(license_check(None, root(&["LICENSES", "src"])).unwrap().is_some());
    }

    fn new_project(files: &[&str]) -> App {
        let digest = format!("sha256:{SHA}");
        let files: Vec<(&str, &str)> = files.iter().map(|n| (*n, digest.as_str())).collect();
        let mut a = app("v1", None, None, &files);
        a.meta.new_project = true;
        a
    }

    fn offered(names: &[&str]) -> Vec<String> {
        let a = new_project(names);
        let mut offered: Vec<String> = offered_files(&a.manifest, &a.meta.assets)
            .into_iter()
            .map(|f| f.name)
            .collect();
        offered.sort();
        offered
    }

    #[test]
    fn only_files_a_platform_installs_are_offered() {
        let names = [
            TAR,
            "tool_0.1.0_amd64.deb",
            "tool-0.1.0-1.x86_64.rpm",
            "tool-x86_64-pc-windows-msvc.zip",
            "tool-x86_64-pc-windows-msvc.zip.sha256",
            "tool-x86_64-unknown-freebsd.tar.gz",
        ];
        assert_eq!(offered(&names), ["tool-x86_64-pc-windows-msvc.zip", TAR]);
        assert_eq!(
            offered(&names[1..3]),
            ["tool-0.1.0-1.x86_64.rpm", "tool_0.1.0_amd64.deb"]
        );
    }

    fn attest(apps: &mut [App], before: &BTreeMap<String, App>, answer: bool) -> u32 {
        let mut asked = 0;
        check_attestations(apps, before, &mut |owner, repo, sha| {
            assert_eq!((owner, repo, sha), ("a", "tool", SHA));
            asked += 1;
            Ok(answer)
        });
        asked
    }

    #[test]
    fn new_projects_record_attested_files_and_reuse_the_answer() {
        let mut apps = [new_project(&[TAR])];
        assert_eq!(attest(&mut apps, &BTreeMap::new(), true), 1);
        assert_eq!(apps[0].meta.attested, [SHA]);

        let before = BTreeMap::from([("tool".to_string(), apps[0].clone())]);
        let mut again = [new_project(&[TAR])];
        assert_eq!(attest(&mut again, &before, false), 0);
        assert_eq!(again[0].meta.attested, [SHA]);
    }

    #[test]
    fn a_release_uploaded_by_hand_after_one_from_actions_is_held() {
        let mut prev = new_project(&[TAR]);
        prev.meta.uploaded_by_actions = vec![SHA.into()];
        let before = BTreeMap::from([("tool".to_string(), prev)]);
        let mut fresh = new_project(&[TAR]);
        fresh.meta.latest_version = Some("v2".into());
        let mut alerts = Alerts::default();

        let mut apps = [fresh.clone()];
        hold_weaker_releases(&mut apps, &before, &Policy::default(), &mut alerts);
        assert_eq!(apps[0].meta.latest_version.as_deref(), Some("v1"));
        assert!(alerts.0["tool"][0].starts_with("Held: v2's files were uploaded by a person"));

        let accepted = Policy::parse("[[accept]]\napp = \"tool\"\nversion = \"v2\"\n").unwrap();
        let mut apps = [fresh.clone()];
        hold_weaker_releases(&mut apps, &before, &accepted, &mut Alerts::default());
        assert_eq!(apps[0].meta.latest_version.as_deref(), Some("v2"));

        fresh.meta.uploaded_by_actions = vec![SHA.into()];
        let mut apps = [fresh];
        hold_weaker_releases(&mut apps, &before, &Policy::default(), &mut Alerts::default());
        assert_eq!(apps[0].meta.latest_version.as_deref(), Some("v2"));
    }

    #[test]
    fn established_projects_are_not_looked_up() {
        let mut apps = [new_project(&[TAR])];
        apps[0].meta.new_project = false;
        apps[0].meta.attested = vec![SHA.into()];
        assert_eq!(attest(&mut apps, &BTreeMap::new(), true), 0);
        assert!(apps[0].meta.attested.is_empty());
    }

    #[test]
    fn a_kept_release_is_labelled_like_a_fresh_one() {
        let before = BTreeMap::from([("tool".to_string(), app("v2", Some(1), Some(9), &[]))]);
        let mut fresh = app("v1", Some(1), Some(9), &[]);
        fresh.meta.new_project = true;
        fresh.meta.stars = 3;
        fresh.meta.created_at = Some("2026-12-01T00:00:00Z".into());
        fresh.meta.funding = funding::parse("liberapay: tool\n");
        let kept = reconcile(
            vec![resolved(fresh)],
            &before,
            &Policy::default(),
            &mut Alerts::default(),
        );
        assert_eq!(kept[0].meta.latest_version.as_deref(), Some("v2"));
        assert!(kept[0].meta.new_project);
        assert_eq!(kept[0].meta.stars, 3);
        assert_eq!(kept[0].meta.created_at.as_deref(), Some("2026-12-01T00:00:00Z"));
        assert_eq!(kept[0].meta.funding[0].url, "https://liberapay.com/tool");
    }

    #[test]
    fn unread_funding_keeps_the_previous_links() {
        let mut prev = app("v1", Some(1), Some(9), &[]);
        prev.meta.funding = funding::parse("liberapay: tool\n");
        let before = BTreeMap::from([("tool".to_string(), prev)]);
        let mut unread = resolved(app("v2", Some(1), Some(9), &[]));
        unread.funding_unknown = true;
        let kept = reconcile(vec![unread], &before, &Policy::default(), &mut Alerts::default());
        assert_eq!(kept[0].meta.latest_version.as_deref(), Some("v2"));
        assert_eq!(kept[0].meta.funding[0].url, "https://liberapay.com/tool");

        let gone = reconcile(
            vec![resolved(app("v2", Some(1), Some(9), &[]))],
            &before,
            &Policy::default(),
            &mut Alerts::default(),
        );
        assert!(gone[0].meta.funding.is_empty());
    }

    #[test]
    fn a_funding_file_that_cannot_be_read_is_not_taken_for_none() {
        use std::cell::RefCell;
        let asked = RefCell::new(Vec::new());
        let read = |status: &'static str| {
            let asked = &asked;
            move |repo: &str, _: &str, path: &str| -> rustyard_core::Result<Option<String>> {
                asked.borrow_mut().push(format!("{repo}/{path}"));
                match (repo, status) {
                    (".github", _) => Ok(Some("github: org\n".into())),
                    (_, "404") => Ok(None),
                    _ => Err(rustyard_core::Error::new("HTTP 429")),
                }
            }
        };
        assert!(funding_text(read("429"), "tool", "main").is_err());
        assert_eq!(*asked.borrow(), ["tool/.github/FUNDING.yml"]);

        asked.borrow_mut().clear();
        assert_eq!(
            funding_text(read("404"), "tool", "main").unwrap().as_deref(),
            Some("github: org\n")
        );
        assert_eq!(asked.borrow().len(), funding::PATHS.len() + 1);
    }

    #[test]
    fn a_newer_release_replaces_the_previous_one_but_an_older_never_does() {
        let prev = app("v1", Some(1), Some(9), &[]);
        let before = BTreeMap::from([("tool".to_string(), prev.clone())]);
        let mut alerts = Alerts::default();
        let fresh = app("v2", Some(1), Some(9), &[]);
        assert_eq!(
            reconcile(vec![resolved(fresh.clone())], &before, &Policy::default(), &mut alerts),
            std::slice::from_ref(&fresh)
        );
        let older = app("v0.9", Some(1), Some(9), &[]);
        assert_eq!(
            reconcile(vec![resolved(older)], &before, &Policy::default(), &mut alerts),
            [prev]
        );
        assert!(alerts.0.is_empty());
    }

    #[test]
    fn a_newly_blocked_release_is_looked_up_again() {
        let previous = vec![app("v1", None, None, &[])];
        let manifests = vec![previous[0].manifest.clone()];
        let policy =
            Policy::parse("[[block]]\napp = \"tool\"\nversions = [\"v1\"]\nreason = \"x\"\ndate = \"2026-12-17\"\n")
                .unwrap();
        let (same, changed) = reuse(manifests.clone(), previous.clone(), &policy);
        assert!(same.is_empty());
        assert_eq!(changed.len(), 1);
        assert_eq!(reuse(manifests, previous, &Policy::default()).0.len(), 1);
    }

    #[test]
    fn an_app_blocked_as_a_whole_is_left_out() {
        let policy = Policy::parse("[[block]]\napp = \"two\"\nreason = \"x\"\ndate = \"2026-12-17\"\n").unwrap();
        assert_eq!(ids(&without_blocked(manifests("blocked"), &policy)), ["one", "three"]);
    }

    /// The index's size in bytes, raw and compressed with gzip -9.
    fn sizes(index: &Index) -> (usize, usize) {
        use std::io::Write;
        let json = serde_json::to_string(index).unwrap();
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        gz.write_all(json.as_bytes()).unwrap();
        (json.len(), gz.finish().unwrap().len())
    }

    #[test]
    fn pruned_assets_install_the_same_files() {
        use rustyard_core::config::Config;
        use rustyard_core::install::{Host, plan};
        let full = Index::parse(bundled().as_bytes()).unwrap();
        let mut pruned = full.clone();
        for a in &mut pruned.apps {
            assets::prune(&a.manifest, &mut a.meta.assets);
        }
        let config = Config {
            use_package_managers: false,
            ..Config::default()
        };
        for (before, after) in full.apps.iter().zip(&pruned.apps) {
            let id = before.id();
            // An empty list sends clients to the GitHub API.
            assert_eq!(after.meta.assets.is_empty(), before.meta.assets.is_empty(), "{id}");
            if before.meta.latest_version.is_none() || before.meta.assets.is_empty() {
                continue;
            }
            for platform in Platform::TARGETS {
                for (dpkg, rpm) in [(false, false), (true, false), (false, true), (true, true)] {
                    let mut host = Host::with_managers(platform, Vec::new());
                    (host.dpkg, host.rpm) = (dpkg, rpm);
                    let run = |app| plan(app, &host, &config, &full.blocked).map_err(|e| e.to_string());
                    assert_eq!(run(after), run(before), "{id} on {platform}, dpkg {dpkg}, rpm {rpm}");
                }
            }
        }
        let (raw, gz) = sizes(&full);
        let (pruned_raw, pruned_gz) = sizes(&pruned);
        let count = |i: &Index| i.apps.iter().map(|a| a.meta.assets.len()).sum::<usize>();
        println!(
            "assets {} -> {}, index {raw} -> {pruned_raw} bytes, gzip -9 {gz} -> {pruned_gz} bytes",
            count(&full),
            count(&pruned)
        );
        assert!(pruned_raw * 10 < raw * 6, "{raw} -> {pruned_raw}");
    }

    #[test]
    fn only_the_projects_own_crate_is_installable() {
        let reply = |repository: &str, bins: &str| {
            format!(
                r#"{{"crate":{{"default_version":"1.0.0","repository":{repository}}},
                "versions":[{{"num":"0.9.0","bin_names":["old"]}},{{"num":"1.0.0","bin_names":{bins}}}]}}"#
            )
        };
        let ours = |r: &str| is_program_from(&reply(r, r#"["tool"]"#), "Owner", "Tool");
        assert!(ours(r#""https://github.com/owner/tool""#));
        assert!(ours(r#""https://github.com/Owner/Tool.git""#));
        assert!(ours(r#""https://github.com/owner/tool/tree/main/cli""#));
        assert!(!ours(r#""https://github.com/someone/tool""#));
        assert!(!ours(r#""https://gitlab.com/owner/tool""#));
        assert!(!ours(r#""https://github.com/owner/tool-fork""#));
        assert!(!ours("null"));
        // A library with that name has nothing to run.
        let library = reply(r#""https://github.com/owner/tool""#, "[]");
        assert!(!is_program_from(&library, "Owner", "Tool"));
        assert!(!is_program_from(
            r#"{"errors":[{"detail":"does not exist"}]}"#,
            "Owner",
            "Tool"
        ));
    }

    #[test]
    fn a_sample_is_spread_over_the_registry_and_the_same_each_time() {
        let manifests: Vec<Manifest> = Index::parse(bundled().as_bytes())
            .unwrap()
            .apps
            .into_iter()
            .map(|a| a.manifest)
            .collect();
        let picked = sample(&manifests, 10);
        assert_eq!(picked.len(), 10);
        assert_eq!(picked, sample(&manifests, 10));
        let mut ids: Vec<&str> = manifests.iter().map(|m| m.id.as_str()).collect();
        ids.sort_unstable();
        let last = ids.iter().rposition(|id| picked.contains(*id)).unwrap();
        assert!(last >= ids.len() * 8 / 10, "the sample reaches the end of the alphabet");
        assert!(sample(&manifests, 0).is_empty());
        assert_eq!(sample(&manifests, 10_000).len(), manifests.len());
    }

    #[test]
    fn build_takes_previous_full_sample_and_compat_in_any_order() {
        let o = build_options(&["prev.json", "--compat", "compat.json", "--full", "--sample", "40"]).unwrap();
        assert_eq!(o.previous, Some(Path::new("prev.json")));
        assert_eq!(o.compat, Some(Path::new("compat.json")));
        assert!(o.full);
        assert_eq!(o.sample, 40);
        assert_eq!(build_options(&[]).unwrap().sample, 0);
        assert!(build_options(&["--sample"]).is_none());
        assert!(build_options(&["--sample", "many"]).is_none());
        assert!(build_options(&["--compat"]).is_none());
        assert!(build_options(&["a.json", "b.json"]).is_none());
        assert!(build_options(&["--fast"]).is_none());
    }

    #[test]
    fn the_index_carries_only_tests_of_the_offered_release() {
        use rustyard_core::platform::Arch;
        let linux = Platform {
            os: Os::Linux,
            arch: Arch::X86_64,
        };
        let test = |version: &str| compat::Report {
            platform: linux,
            version: version.into(),
            sha256: Some(SHA.into()),
            outcome: compat::Outcome::Starts,
            tested_at: "2026-12-18T10:00:00Z".into(),
            detail: None,
        };
        let digest = format!("sha256:{SHA}");
        let mut a = app("v2", None, None, &[(TAR, &digest)]);
        let mut results = compat::Results::new();
        results.record("tool", test("v1"));
        assert!(tests_of(&a, Some(&results)).is_empty());
        results.record("tool", test("v2"));
        assert_eq!(tests_of(&a, Some(&results)), vec![test("v2")]);

        a.meta.tested = vec![test("v2")];
        assert_eq!(tests_of(&a, None), vec![test("v2")], "kept without a results file");
        a.meta.latest_version = Some("v3".into());
        assert!(tests_of(&a, None).is_empty(), "dropped once a newer release is offered");
    }
}
