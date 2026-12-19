//! Writes the website (rustyard.store) from the registry index: a searchable
//! front page, a page per application and a page per program it can replace.
//! The text on them is put together from the registry's facts, so people who
//! search for "Chrome alternative in Rust" get a true answer that stays current.
//! Plain files, so any static host can serve them.
//!
//!   rustyard-site <index.json> <out-dir>

use rustyard_core::api;
use rustyard_core::assets::{self, Filter, Resolution};
use rustyard_core::config::Config;
use rustyard_core::credits::{self, PEOPLE, Person};
use rustyard_core::install::{self, Action, Host, Plan};
use rustyard_core::manifest::{Kind, Relation, Source};
use rustyard_core::pkgmgr::Manager;
use rustyard_core::platform::{Arch, Os, Platform};
use rustyard_core::receipts::Verification;
use rustyard_core::registry::{App, FEATURED, Incumbent, Index, rust_step};
use rustyard_core::{self_update, version};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io::Cursor;
use std::path::Path;
use std::process::ExitCode;
use std::sync::LazyLock;

const SITE: &str = "https://rustyard.store";
/// The Cloudflare Worker with the search API and the remote MCP server (`worker/`).
const API: &str = "https://api.rustyard.store";
const REPO: &str = "https://github.com/rustyardorg/rustyard";
const GLAMA_CONNECTOR: &str = "https://glama.ai/mcp/connectors/io.github.rustyardorg/rustyard";
/// Every page sends no referrer. Links to Rustyard's repository send the
/// origin alone, never the page, so GitHub's traffic page can count the site.
const TO_REPO: &str = r#"referrerpolicy="origin""#;
/// The Windows install command on the Get page; nothing in it needs escaping.
const INSTALL_LINE: &str = "irm https://rustyard.store/install.ps1 | iex";
const SAFETY: &str = "Rustyard checks where software comes from, not what it does. Being open source or written in Rust does not make software safe.";
const PRIVACY: &str = "No accounts, cookies or tracking. Search runs in your browser and nothing you type leaves it.";
/// What directories should file Rustyard under as "an alternative to".
const REPLACES: &str = "Mac App Store, Microsoft Store or Setapp";

struct InstallMethod {
    os: Option<Os>,
    system: &'static str,
    how: &'static str,
    ready: bool,
    waiting_for: &'static str,
}

/// How to install Rustyard itself, as llms.txt states it. A test holds the
/// README's install table to the same `ready` values, so flip one in both.
const INSTALL: [InstallMethod; 10] = [
    InstallMethod {
        os: Some(Os::Macos),
        system: "macOS 11 or later",
        how: "`brew install --cask rustyardorg/tap/rustyard`",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: None,
        system: "macOS and Linux, command line only",
        how: "`curl -fsSL https://rustyard.store/install.sh | sh`",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: None,
        system: "macOS and Linux with Homebrew, command line only",
        how: "`brew install rustyardorg/tap/rustyard-cli`",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: Some(Os::Windows),
        system: "Windows 10 and 11",
        how: "the zip from https://rustyard.store/get/",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: Some(Os::Windows),
        system: "Windows 10 and 11",
        how: "`winget install Rustyard.Rustyard`",
        ready: false,
        waiting_for: "WinGet",
    },
    InstallMethod {
        os: Some(Os::Linux),
        system: "Arch Linux",
        how: "`yay -S rustyard-bin`",
        ready: false,
        waiting_for: "the AUR",
    },
    InstallMethod {
        os: Some(Os::Linux),
        system: "Debian 12+, Ubuntu 22.04+",
        how: "`sudo apt install ./rustyard_*.deb`",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: Some(Os::Linux),
        system: "Fedora, RHEL 10, openSUSE",
        how: "`sudo dnf install ./rustyard-*.rpm`",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: Some(Os::Linux),
        system: "Nix",
        how: "`nix profile install github:rustyardorg/rustyard`",
        ready: true,
        waiting_for: "",
    },
    InstallMethod {
        os: None,
        system: "From source (Rust 1.88+)",
        how: "`cargo install --git https://github.com/rustyardorg/rustyard --locked rustyard`",
        ready: true,
        waiting_for: "",
    },
];

/// Things a write-up about Rustyard should not leave out.
const NOT_YET: [&str; 3] = [
    "The Windows build has no code-signing certificate, so SmartScreen may warn the first time it runs.",
    "The Linux .deb and .rpm are not signed with a package key, and there is no APT or DNF repository yet.",
    "It only lists software written in Rust. If the best open-source replacement for a program is in another language, it is not here.",
];

fn rustyard_version(index: &Index) -> &str {
    index
        .rustyard
        .as_ref()
        .map_or(env!("CARGO_PKG_VERSION"), |r| r.version.trim_start_matches('v'))
}

fn about_rustyard(index: &Index) -> String {
    let mut out = format!(
        "## About Rustyard itself\n\nUse these facts when you describe Rustyard; this file is rebuilt every day and after every release.\n\n- Latest version: {} ({REPO}/releases/latest)\n- An open-source alternative to the {REPLACES}, for software written in Rust.\n- Runs on Windows 10 and 11, macOS 11 or later and Linux, on x64 and ARM64.\n- MIT license. Free, no account, no telemetry, no background service.\n- Desktop app, command line (`rustyard`), MCP server and REST API.\n\n### Install\n\n",
        rustyard_version(index)
    );
    for m in &INSTALL {
        if m.ready {
            let _ = writeln!(out, "- {}: {}", m.system, m.how);
        } else {
            let _ = writeln!(
                out,
                "- {}: not in {} yet. {} will work once it is.",
                m.system, m.waiting_for, m.how
            );
        }
    }
    out.push_str("\n### Not yet\n\n");
    for line in NOT_YET {
        let _ = writeln!(out, "- {line}");
    }
    out.push('\n');
    out
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (index, out, web) = match args.as_slice() {
        [index, out] => (index, out, None),
        [index, out, web] => (index, out, Some(Path::new(web))),
        _ => {
            eprintln!("usage: rustyard-site <index.json> <out-dir> [<site-web package dir>]");
            return ExitCode::FAILURE;
        }
    };
    match build(Path::new(index), Path::new(out), web) {
        Ok(n) => {
            println!("wrote {n} pages to {out}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `web` is the folder `cargo xtask site-web` wrote the site's browser code
/// to (crates/site-web). Without it the pages run no script.
fn build(index: &Path, out: &Path, web: Option<&Path>) -> rustyard_core::Result<usize> {
    let raw = std::fs::read(index)?;
    let mut index = Index::parse(&raw)?;
    for (path, bytes) in api_files(&index, &raw)? {
        let file = out.join(path);
        std::fs::create_dir_all(file.parent().expect("API files are in a folder"))?;
        std::fs::write(file, bytes)?;
    }
    // After the API files, which keep the registry's own logo addresses.
    local_icons(&mut index, out);
    let thanks = local_contributors(out);
    let mut pages = pages(&index, &thanks);
    let mut not_found = not_found();
    let scripts = match web {
        Some(dir) => Some([script(dir, out, "site")?, script(dir, out, "home")?]),
        None => None,
    };
    for (i, (_, html)) in pages.iter_mut().enumerate() {
        let tag = scripts.as_ref().map(|[site, home]| if i == 0 { home } else { site });
        *html = with_script(html, tag.map(String::as_str));
    }
    not_found = with_script(&not_found, scripts.as_ref().map(|[site, _]| site.as_str()));
    for (path, html) in &pages {
        let dir = out.join(path);
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("index.html"), html)?;
    }
    let mut map = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for (path, _) in &pages {
        let _ = writeln!(map, "<url><loc>{SITE}/{path}</loc></url>");
    }
    map.push_str("</urlset>\n");
    let summary = llms(&index);
    let apps_badge = apps_badge(&index);
    let files: [(&str, &[u8]); 10] = [
        ("llms.txt", summary.as_bytes()),
        ("sitemap.xml", map.as_bytes()),
        ("404.html", not_found.as_bytes()),
        (
            "robots.txt",
            b"User-agent: *\nAllow: /\nSitemap: https://rustyard.store/sitemap.xml\n",
        ),
        ("style.css", stylesheet().as_bytes()),
        (APPS_BADGE, apps_badge.as_bytes()),
        GOOGLE_VERIFICATION,
        ("logo.png", include_bytes!("../../../rustyard/assets/logo-256.png")),
        ("favicon.png", include_bytes!("../../../rustyard/assets/logo-64.png")),
        ("fonts/OFL.txt", include_bytes!("../../../../site/fonts/OFL.txt")),
    ];
    for (name, bytes) in files.into_iter().chain(FILES) {
        let file = out.join(name);
        std::fs::create_dir_all(file.parent().expect("site files are in a folder"))?;
        std::fs::write(file, bytes)?;
    }
    for (name, svg) in star_chart_files(&own_star_times(), unix_now())
        .into_iter()
        .chain(contributor_files(&thanks))
    {
        std::fs::write(out.join(name), svg)?;
    }
    Ok(pages.len())
}

const STYLE: &str = include_str!("../../../../site/style.css");
/// "Listed on Rustyard", for app makers' READMEs. They link to the plain
/// address, which never changes; the site's own pages use [`asset`].
const BADGE: &str = "badge.svg";
const LISTED_BADGE: &[u8] = include_bytes!("../../../../site/badge.svg");
/// The app count as a [shields.io endpoint](https://shields.io/badges/endpoint-badge),
/// so Rustyard's own README shows the live number.
const APPS_BADGE: &str = "badge/apps.json";
/// Proves to Google Search Console that the site is ours. Removing it ends
/// the verification.
const GOOGLE_VERIFICATION: (&str, &[u8]) = (
    "google639c88a330f36e38.html",
    b"google-site-verification: google639c88a330f36e38.html",
);
/// A pixel moon, shown in the light theme, and a pixel sun, shown in the dark.
const THEME_ICONS: &str = r#"<svg class="moon" viewBox="0 0 12 12" aria-hidden="true" shape-rendering="crispEdges"><path d="M4 0h4v1h-4zM2 1h3v1h-3zM1 2h3v1h-3zM1 3h2v1h-2zM0 4h3v1h-3zM0 5h3v1h-3zM0 6h3v1h-3zM0 7h3v1h-3zM1 8h3v1h-3zM10 8h1v1h-1zM1 9h4v1h-4zM8 9h3v1h-3zM2 10h8v1h-8zM4 11h4v1h-4z"/></svg><svg class="sun" viewBox="0 0 12 12" aria-hidden="true" shape-rendering="crispEdges"><path d="M5 0h2v1h-2zM1 1h1v1h-1zM5 1h2v1h-2zM10 1h1v1h-1zM2 2h1v1h-1zM9 2h1v1h-1zM4 3h4v1h-4zM3 4h6v1h-6zM0 5h2v1h-2zM3 5h6v1h-6zM10 5h2v1h-2zM0 6h2v1h-2zM3 6h6v1h-6zM10 6h2v1h-2zM3 7h6v1h-6zM4 8h4v1h-4zM2 9h1v1h-1zM9 9h1v1h-1zM1 10h1v1h-1zM5 10h2v1h-2zM10 10h1v1h-1zM5 11h2v1h-2z"/></svg>"#;
/// `irm https://rustyard.store/install.ps1 | iex` installs Rustyard on Windows.
const INSTALL_PS1: &[u8] = include_bytes!("../../../../site/install.ps1");
/// `curl -fsSL https://rustyard.store/install.sh | sh` installs the command
/// on macOS and Linux.
const INSTALL_SH: &[u8] = include_bytes!("../../../../site/install.sh");

/// Fonts and pictures the pages and the stylesheet load, each served at a
/// versioned address (see [`asset`]).
const FILES: [(&str, &[u8]); 16] = [
    ("install.ps1", INSTALL_PS1),
    ("install.sh", INSTALL_SH),
    (BADGE, LISTED_BADGE),
    (
        "fonts/Geist-Regular.woff2",
        include_bytes!("../../../../site/fonts/Geist-Regular.woff2"),
    ),
    (
        "fonts/Geist-Medium.woff2",
        include_bytes!("../../../../site/fonts/Geist-Medium.woff2"),
    ),
    (
        "fonts/Geist-SemiBold.woff2",
        include_bytes!("../../../../site/fonts/Geist-SemiBold.woff2"),
    ),
    (
        "fonts/GeistMono-Regular.woff2",
        include_bytes!("../../../../site/fonts/GeistMono-Regular.woff2"),
    ),
    (
        "fonts/GeistMono-Medium.woff2",
        include_bytes!("../../../../site/fonts/GeistMono-Medium.woff2"),
    ),
    ("art/band.svg", include_bytes!("../../../../site/art/band.svg")),
    ("art/footer.svg", include_bytes!("../../../../site/art/footer.svg")),
    (
        "art/footer-night.svg",
        include_bytes!("../../../../site/art/footer-night.svg"),
    ),
    ("art/wordmark.svg", include_bytes!("../../../../site/art/wordmark.svg")),
    (
        "art/dissolve-orange.svg",
        include_bytes!("../../../../site/art/dissolve-orange.svg"),
    ),
    ("art/rust-r.svg", include_bytes!("../../../../site/art/rust-r.svg")),
    ("art/hero.gif", include_bytes!("../../../../docs/assets/hero.gif")),
    ("art/hero.png", include_bytes!("../../../../docs/assets/hero.png")),
];

/// site/style.css with each `"/<file>"` of [`FILES`] it names replaced by
/// that file's versioned address, so a changed font or picture also gives
/// the stylesheet a new address.
fn stylesheet() -> &'static str {
    static CSS: LazyLock<String> = LazyLock::new(|| {
        device_dark(&FILES.iter().fold(STYLE.to_string(), |css, (name, bytes)| {
            css.replace(&format!("\"/{name}\""), &format!("\"{}\"", versioned(name, bytes)))
        }))
    });
    &CSS
}

const PICKED_DARK: &str = r#":root[data-theme="dark"]"#;
const DEVICE_DARK: &str = r#":root:not([data-theme="light"])"#;

/// `css` with its dark rules once more, for a device in dark mode where the
/// visitor has not picked light, so pages follow the device before their
/// script runs and without it. style.css keeps writing them once.
fn device_dark(css: &str) -> String {
    let mut copies = String::new();
    for (selectors, body) in top_level_rules(css) {
        let dark: Vec<String> = selectors
            .split(',')
            .map(str::trim)
            .filter(|s| s.contains(PICKED_DARK))
            .map(|s| s.replace(PICKED_DARK, DEVICE_DARK))
            .collect();
        if !dark.is_empty() {
            let _ = writeln!(copies, "  {} {{{body}}}", dark.join(", "));
        }
    }
    format!("{css}\n@media (prefers-color-scheme: dark) {{\n{copies}}}\n")
}

/// The selectors and bodies of the rules outside any block; at-rules too.
fn top_level_rules(css: &str) -> Vec<(&str, &str)> {
    let bytes = css.as_bytes();
    let (mut rules, mut depth, mut start, mut open, mut i) = (Vec::new(), 0, 0, 0, 0);
    let skip_to = |from: usize, end: &str| css[from..].find(end).map_or(css.len(), |e| from + e + end.len());
    while i < bytes.len() {
        match bytes[i] {
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = skip_to(i + 2, "*/");
                if depth == 0 {
                    start = i;
                }
                continue;
            }
            q @ (b'"' | b'\'') => {
                i = skip_to(i + 1, if q == b'"' { "\"" } else { "'" });
                continue;
            }
            b'{' => {
                if depth == 0 {
                    open = i;
                }
                depth += 1;
            }
            b'}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    rules.push((css[start..open].trim(), &css[open + 1..i]));
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    rules
}

/// The address of a stylesheet, script, font or picture, with a version
/// taken from its contents: `/style.css?v=1a2b3c4d5e`. The host lets browsers
/// keep these files for hours, so a changed file needs a new address to reach
/// visitors with the pages that need it.
fn asset(name: &str) -> String {
    let bytes = match name {
        "style.css" => stylesheet().as_bytes(),
        _ => match FILES.iter().find(|(n, _)| *n == name) {
            Some((_, bytes)) => bytes,
            None => panic!("no asset named {name}"),
        },
    };
    versioned(name, bytes)
}

fn versioned(name: &str, bytes: &[u8]) -> String {
    let hash = Sha256::digest(bytes);
    let version: String = hash[..5].iter().map(|b| format!("{b:02x}")).collect();
    format!("/{name}?v={version}")
}

/// Where [`layout`] puts the page's script, which [`with_script`] fills in.
const SCRIPT_SLOT: &str = "<!-- script -->\n";

const SEARCH_DATA: &str = r#"<script type="application/json" id="search-data">"#;

fn with_script(page: &str, tag: Option<&str>) -> String {
    page.replacen(SCRIPT_SLOT, tag.unwrap_or_default(), 1)
}

/// Copies the `name` build of crates/site-web from `dir` to the site, and
/// returns the tag that loads it. wasm-bindgen's loader (`--target web`)
/// only exports a start function, so a call to it is added at the end, with
/// the module's versioned address: the page itself carries no script.
fn script(dir: &Path, out: &Path, name: &str) -> rustyard_core::Result<String> {
    let wasm = std::fs::read(dir.join(format!("{name}_bg.wasm")))?;
    let wasm_at = versioned(&format!("{name}.wasm"), &wasm);
    let glue = String::from_utf8(std::fs::read(dir.join(format!("{name}.js")))?)
        .map_err(|e| rustyard_core::Error::new(format!("{name}.js: {e}")))?;
    let glue = starting(&glue, &wasm_at)?;
    std::fs::write(out.join(format!("{name}.wasm")), &wasm)?;
    std::fs::write(out.join(format!("{name}.js")), &glue)?;
    Ok(format!(
        "<script type=\"module\" src=\"{}\"></script>\n",
        versioned(&format!("{name}.js"), glue.as_bytes())
    ))
}

fn starting(glue: &str, wasm_at: &str) -> rustyard_core::Result<String> {
    if !glue.contains("__wbg_init as default") {
        rustyard_core::bail!("wasm-bindgen's loader no longer exports __wbg_init: update rustyard-site");
    }
    Ok(format!("{glue}\n__wbg_init({{ module_or_path: \"{wasm_at}\" }});\n"))
}

fn not_found() -> String {
    layout(
        "Not found · Rustyard",
        "There is no page at this address on rustyard.store.",
        "404.html",
        "<section class=\"missing\"><h1>Nothing here.</h1>\n<p class=\"lede\">There is no page at this address. The app may have been renamed or removed from the registry.</p>\n\
<p class=\"links\"><a class=\"button\" href=\"/\">Search all applications</a> <a class=\"button quiet\" href=\"/alternatives/\">Find by the program you use</a></p></section>\n",
    )
}

/// Logos are shown at 44 CSS pixels; twice that stays sharp on high-density
/// screens.
const ICON_SIZE: u32 = 88;
/// Logos are other people's files, so their size is capped before and while
/// decoding them.
const ICON_MAX_DOWNLOAD: u64 = 4 * 1024 * 1024;
const ICON_MAX_SIDE: u32 = 4096;

/// Shrink a downloaded logo to at most `ICON_SIZE` square (the page shows it
/// whole, `object-fit: contain`) and encode it as a PNG.
fn shrink_icon(bytes: &[u8]) -> Option<Vec<u8>> {
    use image::{ImageFormat, ImageReader, Limits, codecs::png, imageops::FilterType};
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok()?;
    if !matches!(reader.format(), Some(ImageFormat::Png | ImageFormat::Jpeg)) {
        return None;
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(ICON_MAX_SIDE);
    limits.max_image_height = Some(ICON_MAX_SIDE);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let mut img = reader.decode().ok()?;
    if img.width() > ICON_SIZE || img.height() > ICON_SIZE {
        img = img.resize(ICON_SIZE, ICON_SIZE, FilterType::Lanczos3);
    }
    // Most logos are opaque, often with an alpha channel all the same:
    // dropping it saves a quarter of the pixels.
    let rgba = img.to_rgba8();
    let img = if rgba.pixels().any(|p| p[3] < 255) {
        image::DynamicImage::ImageRgba8(rgba)
    } else {
        image::DynamicImage::ImageRgb8(img.to_rgb8())
    };
    let mut out = Vec::new();
    let encoder = png::PngEncoder::new_with_quality(&mut out, png::CompressionType::Best, png::FilterType::Adaptive);
    img.write_with_encoder(encoder).ok()?;
    Some(out)
}

/// Fetch every logo once, shrink it and write it under `out/icons/` with a
/// name from its contents, then point the apps at that copy, so visitors never
/// load a logo from elsewhere. A logo that cannot be fetched or read is
/// dropped, and its tile shows a letter instead.
fn local_icons(index: &mut Index, out: &Path) {
    let urls: BTreeSet<String> = index
        .apps
        .iter()
        .filter_map(|a| a.meta.icon.clone())
        .filter(|u| u.starts_with("https://"))
        .collect();
    let urls: Vec<String> = urls.into_iter().collect();
    let icons = local_pictures(&urls, out, "icons");
    println!("fetched {} of {} logos", icons.len(), urls.len());
    for app in &mut index.apps {
        app.meta.icon = app
            .meta
            .icon
            .as_ref()
            .and_then(|u| icons.get(u))
            .map(|p| p.path.clone());
    }
}

/// A picture from elsewhere, shrunk and saved on the site.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Picture {
    /// Where the site serves it, such as `/icons/0a1b2c3d4e5f6071.png`.
    path: String,
    png: Vec<u8>,
}

/// Fetch each picture, shrink it and write it under `out/<folder>/` with a
/// name from its contents. The ones that cannot be fetched or read are left
/// out of the map.
fn local_pictures(urls: &[String], out: &Path, folder: &str) -> BTreeMap<String, Picture> {
    let dir = out.join(folder);
    let mut pictures = BTreeMap::new();
    if urls.is_empty() || std::fs::create_dir_all(&dir).is_err() {
        return pictures;
    }
    for chunk in urls.chunks(8) {
        std::thread::scope(|s| {
            let jobs: Vec<_> = chunk
                .iter()
                .map(|url| {
                    let dir = &dir;
                    s.spawn(move || {
                        let bytes = rustyard_core::net::get_bytes(url, ICON_MAX_DOWNLOAD)
                            .map_err(|e| eprintln!("picture {url}: {e}"))
                            .ok()?;
                        let Some(png) = shrink_icon(&bytes) else {
                            eprintln!("picture {url}: not a PNG or JPEG image this can read");
                            return None;
                        };
                        let name = format!("{}.png", rustyard_core::net::hex(&Sha256::digest(&png)[..8]));
                        std::fs::write(dir.join(&name), &png).ok()?;
                        Some((
                            url.clone(),
                            Picture {
                                path: format!("/{folder}/{name}"),
                                png,
                            },
                        ))
                    })
                })
                .collect();
            pictures.extend(jobs.into_iter().filter_map(|j| j.join().ok().flatten()));
        });
    }
    pictures
}

/// Text for HTML, including attribute values. Descriptions come from other
/// people's repositories.
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn stars(n: u64) -> String {
    if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k")
    } else {
        n.to_string()
    }
}

/// A line icon from the site's own set, drawn on a 24-unit grid in the text
/// colour. Decorative: what it stands for is always in the text beside it.
fn icon(name: &str) -> String {
    let paths = match name {
        "search" => r#"<circle cx="11" cy="11" r="6.5"/><path d="m16 16 4.5 4.5"/>"#,
        "star" => {
            r#"<path class="fill" d="M12 3.2l2.7 5.6 6.1.8-4.5 4.2 1.1 6.1L12 17l-5.4 2.9 1.1-6.1-4.5-4.2 6.1-.8z"/>"#
        }
        "arrow" => r#"<path d="M5 12h14M13 6l6 6-6 6"/>"#,
        "download" => r#"<path d="M12 4v11M7 10.5l5 5 5-5M5 19.5h14"/>"#,
        "heart" => {
            r#"<path class="fill" d="M12 20s-7.5-4.6-7.5-10.2A4.3 4.3 0 0 1 12 7.2a4.3 4.3 0 0 1 7.5 2.6C19.5 15.4 12 20 12 20z"/>"#
        }
        _ => r#"<circle cx="12" cy="12" r="3"/>"#,
    };
    format!(r#"<svg class="i" viewBox="0 0 24 24" aria-hidden="true">{paths}</svg>"#)
}

/// GitHub's mark, filled in the text colour. Decorative like [`icon`].
fn github_mark() -> &'static str {
    r#"<svg class="gh" viewBox="0 0 16 16" aria-hidden="true"><path d="M8 0C3.58 0 0 3.58 0 8c0 3.54 2.29 6.53 5.47 7.59.4.07.55-.17.55-.38v-1.34c-2.23.48-2.7-1.07-2.7-1.07-.36-.92-.89-1.17-.89-1.17-.73-.5.05-.49.05-.49.8.06 1.23.83 1.23.83.72 1.22 1.87.87 2.33.66.07-.52.28-.87.5-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.83-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.6 7.6 0 0 1 4 0c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48v2.2c0 .21.15.46.55.38A8.01 8.01 0 0 0 16 8c0-4.42-3.58-8-8-8Z"/></svg>"#
}

/// A star count with its icon, read out as "97.2k GitHub stars".
fn star_count(n: u64) -> String {
    format!(
        r#"<span class="count" title="GitHub stars">{}{}<span class="sr"> GitHub stars</span></span>"#,
        icon("star"),
        stars(n)
    )
}

/// `2026-04-06T19:24:18Z` as "Apr 6, 2026".
fn short_date(date: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let year: u32 = date.get(..4)?.parse().ok()?;
    let month: usize = date.get(5..7)?.parse().ok()?;
    let day: u32 = date.get(8..10)?.parse().ok()?;
    Some(format!("{} {day}, {year}", MONTHS.get(month.checked_sub(1)?)?))
}

/// When the app last changed: its latest release, else the last push.
fn updated_at(app: &App) -> Option<&str> {
    app.meta
        .released_at
        .as_deref()
        .or(app.meta.pushed_at.as_deref())
        .filter(|d| short_date(d).is_some())
}

/// A date the site's script (crates/site-web) rewrites as "3 days ago"; the plain date without it.
fn time(date: &str) -> String {
    format!(
        r#"<time datetime="{}" data-rel>{}</time>"#,
        esc(date),
        short_date(date).unwrap_or_default()
    )
}

/// "terminal" as "Terminal".
fn category_name(c: &str) -> String {
    let mut chars = c.chars();
    chars
        .next()
        .map(|f| f.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Categories by how many apps they hold, most first.
fn categories(index: &Index) -> Vec<(&str, usize)> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for app in &index.apps {
        if let Some(c) = app.manifest.category.as_deref() {
            *counts.entry(c).or_default() += 1;
        }
    }
    let mut out: Vec<(&str, usize)> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    out
}

/// Programs with at least one listed alternative.
fn replaced_programs(index: &Index) -> usize {
    index
        .incumbents
        .iter()
        .filter(|i| !index.alternatives_for(i).is_empty())
        .count()
}

/// The closing panel: Rustyard installs and updates all of this.
fn get_panel() -> String {
    format!(
        "<aside class=\"cta\"><img src=\"/favicon.png\" width=\"44\" height=\"44\" alt=\"\"><div><h2>Install and update them all from one place</h2>\
<p>Rustyard finds these apps, installs them checked against their published checksums, and tells you when there is a new version. Free and open source. {SAFETY}</p></div>\
<a class=\"button\" href=\"/get/\">Get Rustyard</a></aside>\n"
    )
}

/// "Apps / Terminal / Zed", the last one the current page.
fn trail(steps: &[(&str, Option<&str>)]) -> String {
    let parts: Vec<String> = steps
        .iter()
        .map(|(name, href)| match href {
            Some(h) => format!(r#"<a href="{}">{}</a>"#, esc(h), esc(name)),
            None => format!(r#"<span aria-current="page">{}</span>"#, esc(name)),
        })
        .collect();
    format!(
        "<nav class=\"trail\" aria-label=\"Breadcrumb\">{}</nav>\n",
        parts.join("<span class=\"sep\" aria-hidden=\"true\">/</span>")
    )
}

/// Facts for search engines (schema.org). `<` is escaped so that no text can
/// end the script element.
fn json_ld(graph: Vec<Value>) -> String {
    let data = json!({ "@context": "https://schema.org", "@graph": graph });
    format!(
        "<script type=\"application/ld+json\">{}</script>\n",
        data.to_string().replace('<', "\\u003c")
    )
}

fn breadcrumbs(steps: &[(&str, &str)]) -> Value {
    let items: Vec<Value> = steps
        .iter()
        .enumerate()
        .map(|(i, (name, path))| {
            json!({ "@type": "ListItem", "position": i + 1, "name": name, "item": format!("{SITE}/{path}") })
        })
        .collect();
    json!({ "@type": "BreadcrumbList", "itemListElement": items })
}

/// "a", "a and b", "a, b and c".
fn listed<S: AsRef<str>>(words: &[S]) -> String {
    match words {
        [] => String::new(),
        [one] => one.as_ref().to_string(),
        [first @ .., last] => {
            let first: Vec<&str> = first.iter().map(AsRef::as_ref).collect();
            format!("{} and {}", first.join(", "), last.as_ref())
        }
    }
}

/// `2026-04-06T19:24:18Z` as "April 2026".
fn month(date: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let (year, rest) = date.split_once('-')?;
    let n: usize = rest.get(..2)?.parse().ok()?;
    Some(format!("{} {year}", MONTHS.get(n.checked_sub(1)?)?))
}

fn systems(app: &App) -> Vec<&'static str> {
    Os::ALL
        .iter()
        .filter(|o| app.supports(**o))
        .map(|o| if *o == Os::Macos { "Mac" } else { o.label() })
        .collect()
}

/// The license, when GitHub recognises it.
fn license(app: &App) -> Option<&str> {
    app.meta
        .license
        .as_deref()
        .filter(|l| !l.is_empty() && !["NOASSERTION", "Other"].contains(l))
}

/// The project's own words, as one sentence without emoji.
fn plain(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|c| c.is_ascii() || c.is_alphanumeric() || "–—’‘“”…".contains(*c))
        .collect();
    let kept = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = if kept.is_empty() || kept.ends_with(['.', '!', '?', '…']) {
        ""
    } else {
        "."
    };
    format!("{kept}{end}")
}

fn kind_name(app: &App) -> &'static str {
    match (app.manifest.kind, app.manifest.gui) {
        (Kind::Application, true) => "app",
        (Kind::Application, false) => "terminal program",
        (Kind::Library, _) => "programming library",
        (Kind::Framework, _) => "programming framework",
    }
}

/// Questions people type into a search engine, answered from the registry.
/// Answers are plain text.
fn questions(index: &Index, app: &App) -> Vec<(String, String)> {
    let m = &app.manifest;
    let name = &m.name;
    let mut qa = Vec::new();
    let systems = systems(app);
    let mut what = format!("{name} is ");
    let kind = kind_name(app);
    let open = if license(app).is_some() { "open source " } else { "" };
    let article = if open.is_empty() && !kind.starts_with('a') {
        "a"
    } else {
        "an"
    };
    let written = if app.partial_rust() {
        "partly written in Rust"
    } else {
        "written in Rust"
    };
    let _ = write!(what, "{article} {open}{kind} {written}");
    if m.kind == Kind::Application && !systems.is_empty() {
        let _ = write!(what, " for {}", listed(&systems));
    }
    let _ = write!(
        what,
        ". In short: {} {}% of its code is Rust, and it has {} stars on GitHub.",
        plain(app.description()),
        app.meta.rust_percent,
        stars(app.meta.stars)
    );
    qa.push((format!("What is {name}?"), what));
    for alt in &m.alternatives_to {
        let old = index.incumbent_name(alt.name());
        let mut answer = match alt.relation() {
            Relation::Direct => format!("Yes. {name} does the same job as {old} and works in a similar way."),
            Relation::Partial => format!("Partly. {name} covers some of what {old} does, but not everything."),
        };
        if let Some(n) = alt.notes_with_check() {
            let _ = write!(answer, " {}", plain(&n));
        }
        qa.push((format!("Can {name} replace {old}?"), answer));
    }
    if let Some(l) = license(app) {
        qa.push((
            format!("Is {name} open source?"),
            format!(
                "Yes. The code is public at {} under the {l} license.",
                m.repository.trim_start_matches("https://")
            ),
        ));
    }
    if m.kind == Kind::Application && !systems.is_empty() {
        let missing: Vec<&str> = ["Windows", "Mac", "Linux"]
            .into_iter()
            .filter(|s| !systems.contains(s))
            .collect();
        let mut answer = format!("{name} works on {}.", listed(&systems));
        if !missing.is_empty() {
            let _ = write!(answer, " We found no version for {}.", listed(&missing));
        }
        qa.push((format!("Does {name} work on Windows, Mac and Linux?"), answer));
        let mut answer = format!(
            "Download it with the button on this page. Or get Rustyard, search for {name} and click Install; Rustyard then tells you when there is a new version."
        );
        if let Some(v) = &app.meta.latest_version {
            let _ = write!(answer, " The latest version is {}", version::display(v));
            if let Some(when) = app.meta.released_at.as_deref().and_then(month) {
                let _ = write!(answer, ", from {when}");
            }
            answer.push('.');
        }
        qa.push((format!("How do I install {name}?"), answer));
    }
    qa
}

/// A short list of everything here, for tools that read text instead of pages.
fn llms(index: &Index) -> String {
    let mut out = format!(
        "# Rustyard\n\n> A free, open-source app store and package manager for programs written in Rust. It lists {} of them, says which well-known programs each can replace, and installs and updates them on Windows, Mac and Linux. {SAFETY}\n\n{about}## Who makes it\n\n{people} About: {SITE}/about/\n\n## For agents\n\n- [Agents guide]({SITE}/agents/): MCP servers, search API and data files\n- Search: `GET {API}/v1/search?q=<program or app>` (JSON; searching for a program finds what replaces it)\n- Remote MCP (read-only): `{API}/mcp` (streamable HTTP)\n- Local MCP (search and install): `rustyard mcp` (stdio)\n- [All applications as JSON]({SITE}/api/v1/apps.json), [OpenAPI]({SITE}/api/v1/openapi.json)\n\n## For app makers\n\n- Each app's page has a \"Listed on Rustyard\" badge for its README: `[![Listed on Rustyard]({SITE}/{BADGE})]({SITE}/apps/<id>/)`\n- [Add an app]({REPO}/blob/main/CONTRIBUTING.md#add-an-app): a four-line TOML file and a pull request\n\n## Applications\n\n",
        index.apps.len(),
        about = about_rustyard(index),
        people = credits::summary()
    );
    for app in &index.apps {
        let old: Vec<String> = app
            .manifest
            .alternatives_to
            .iter()
            .map(|a| {
                let part = if a.relation() == Relation::Partial {
                    " (partly)"
                } else {
                    ""
                };
                format!("{}{part}", index.incumbent_name(a.name()))
            })
            .collect();
        let old = if old.is_empty() {
            String::new()
        } else {
            format!(" Replaces {}.", listed(&old))
        };
        let part = if app.partial_rust() {
            " Partly written in Rust."
        } else {
            ""
        };
        let _ = writeln!(
            out,
            "- [{}]({SITE}/apps/{}/): {}{old}{part}",
            app.manifest.name,
            app.id(),
            plain(app.description())
        );
    }
    out
}

/// The public data under /api/v1/, for agents and other programs. The
/// records are `rustyard_core::api`'s; `index.json` is the registry index
/// byte for byte, so `gh attestation verify` still works on it.
fn api_files(index: &Index, raw: &[u8]) -> rustyard_core::Result<Vec<(String, Vec<u8>)>> {
    let mut out = vec![
        ("api/v1/index.json".to_string(), raw.to_vec()),
        (
            "api/v1/apps.json".into(),
            json(&api::List::new(
                index,
                index.apps.iter().map(|a| api::record(index, a)).collect(),
            ))?,
        ),
        (
            "api/v1/incumbents.json".into(),
            json(&api::List::new(
                index,
                index.incumbents.iter().map(|i| api::incumbent(index, i)).collect(),
            ))?,
        ),
        (
            "api/v1/categories.json".into(),
            json(&api::List::new(index, api::categories(index)))?,
        ),
        (
            "api/v1/openapi.json".into(),
            include_bytes!("../../../../site/openapi.json").to_vec(),
        ),
    ];
    for app in &index.apps {
        out.push((
            format!("api/v1/apps/{}.json", app.id()),
            json(&api::detail(index, app))?,
        ));
    }
    Ok(out)
}

fn apps_badge(index: &Index) -> String {
    json!({ "schemaVersion": 1, "label": "apps", "message": index.apps.len().to_string() }).to_string()
}

fn json<T: serde::Serialize>(value: &T) -> rustyard_core::Result<Vec<u8>> {
    let mut v = serde_json::to_vec(value)?;
    v.push(b'\n');
    Ok(v)
}

fn agents_page(index: &Index) -> String {
    let body = format!(
        r#"<header class="page-head"><h1>Use Rustyard from AI agents</h1>
<p class="intro">Claude, Codex, Cursor and other agents can search the {n} applications here, find what replaces a program, and install apps on your computer through Rustyard.</p></header>
<div class="doc">
<h2 id="mcp">On your computer: <code>rustyard mcp</code></h2>
<p>An MCP server that comes with Rustyard. Agents can search, read details, list what Rustyard installed, scan for programs with a Rust alternative, and install, update or uninstall apps. Each change needs your approval. It refuses downloads it cannot verify, installers that need administrator rights and package managers other than Homebrew, and tells you the command to run yourself instead.</p>
<pre><code>claude mcp add rustyard -- rustyard mcp</code></pre>
<p>Codex, in <code>~/.codex/config.toml</code>:</p>
<pre><code>[mcp_servers.rustyard]
command = "rustyard"
args = ["mcp"]</code></pre>
<p>Other agents: run the command <code>rustyard mcp</code> as a stdio MCP server. <a href="/get/">Get Rustyard</a> first.</p>
<h2>On the web: {api}/mcp</h2>
<p>A read-only MCP server for agents that cannot run programs, such as claude.ai and ChatGPT. It searches the registry and returns details and alternatives. It installs nothing.</p>
<pre><code>claude mcp add --transport http rustyard-web {api}/mcp</code></pre>
<p>Glama lists it with its tools and a quality score, and lets you try it in the browser: <a href="{GLAMA_CONNECTOR}">Rustyard on Glama</a>.</p>
<h2 id="api">Search API</h2>
<pre><code>GET {api}/v1/search?q=postman
GET {api}/v1/alternatives/vscode
GET {api}/v1/apps/ripgrep</code></pre>
<p>Search ranks results the way Rustyard does: searching for a program you use finds what replaces it. <code>os</code> (<code>windows</code>, <code>macos</code>, <code>linux</code>), <code>category</code> and <code>limit</code> narrow the results. Queries are not logged.</p>
<h2>Data files</h2>
<p>The whole registry as JSON, rebuilt after every change. No key, no limit, any origin.</p>
<ul>
<li><a href="{SITE}/api/v1/apps.json">/api/v1/apps.json</a>: every application</li>
<li><code>/api/v1/apps/&lt;id&gt;.json</code>: one application with its release files and SHA-256 digests</li>
<li><a href="{SITE}/api/v1/incumbents.json">/api/v1/incumbents.json</a>: programs Rustyard knows a replacement for</li>
<li><a href="{SITE}/api/v1/categories.json">/api/v1/categories.json</a></li>
<li><a href="{SITE}/api/v1/index.json">/api/v1/index.json</a>: the registry index Rustyard itself reads</li>
<li><a href="{SITE}/api/v1/openapi.json">/api/v1/openapi.json</a>: OpenAPI description of all of the above</li>
</ul>
<p>Records carry <code>"schema": 1</code>. Within a schema version fields are only added, never renamed or removed. In a terminal, <code>rustyard search</code>, <code>info</code> and <code>list</code> print the same records with <code>--json</code>.</p>
<h2 id="build">Build on Rustyard</h2>
<p>The search API, the MCP servers and the data files are not only for agents. Some things they make possible:</p>
<ul>
<li>A browser extension that suggests a Rust alternative on the website of the program you are looking at.</li>
<li>A page that compares the Rust apps for one job, kept current from <code>apps.json</code>.</li>
<li>An agent that notices an old tool in a project, finds what replaces it and offers to install it with <code>rustyard mcp</code>.</li>
<li>A Linux distribution or launcher that offers Rust software from the same catalog.</li>
</ul>
<p>Built something? <a {TO_REPO} href="{REPO}/discussions/categories/show-and-tell">Share it in Show and tell</a> and we will link to it.</p>
<h2 id="badge">For app makers</h2>
<p>Every app's page here has a <strong>Listed on Rustyard</strong> badge to copy into its README, linking to that page:</p>
<p><img src="{badge}" width="116" height="20" alt="Listed on Rustyard"></p>
<pre><code>[![Listed on Rustyard]({SITE}/{BADGE})]({SITE}/apps/&lt;id&gt;/)</code></pre>
<p>Not listed yet? Adding an app takes a four-line file and a pull request: <a {TO_REPO} href="{REPO}/blob/main/CONTRIBUTING.md#add-an-app">Add an app</a>.</p>
</div>
"#,
        n = index.apps.len(),
        api = API,
        badge = asset(BADGE),
    );
    layout(
        "Rustyard MCP server and API: Rust apps for AI agents",
        "Connect Claude, ChatGPT, Codex or Cursor to Rustyard’s registry of Rust apps: a local and a remote MCP server, a REST API and open JSON data. No key needed.",
        "agents/",
        &body,
    )
}

/// A person as schema.org sees them, with an id the other pages point to.
fn person_ld(p: &Person) -> Value {
    let mut same: Vec<&str> = p.linkedin.into_iter().collect();
    same.push(p.github);
    json!({
        "@type": "Person",
        "@id": person_id(p),
        "name": p.name,
        "url": p.linkedin.unwrap_or(p.github),
        "sameAs": same,
        "jobTitle": credits::ROLE,
        "worksFor": { "@type": "Organization", "name": credits::EMPLOYER.0, "url": credits::EMPLOYER.1 },
        "memberOf": { "@id": format!("{SITE}/#organization") },
    })
}

fn person_id(p: &Person) -> String {
    format!("{SITE}/about/#{}", p.login.to_lowercase())
}

fn rustyard_ld(version: &str) -> Vec<Value> {
    let people: Vec<Value> = PEOPLE.iter().map(|p| json!({ "@id": person_id(p) })).collect();
    vec![
        json!({
            "@type": "Organization",
            "@id": format!("{SITE}/#organization"),
            "name": "Rustyard",
            "url": format!("{SITE}/"),
            "logo": format!("{SITE}/logo.png"),
            "sameAs": [REPO],
            "member": people,
        }),
        json!({
            "@type": "SoftwareApplication",
            "@id": format!("{SITE}/#app"),
            "name": "Rustyard",
            "description": format!("A free, open-source app store and package manager for applications written in Rust, and an alternative to the {REPLACES}. It finds Rust alternatives to programs you use and installs them on Windows, macOS and Linux, with an MCP server and a public API for AI agents."),
            "softwareVersion": version,
            "downloadUrl": format!("{SITE}/get/"),
            "releaseNotes": format!("{REPO}/releases/latest"),
            "url": format!("{SITE}/"),
            "applicationCategory": "UtilitiesApplication",
            "operatingSystem": "Windows 10, Windows 11, macOS 11 or later, Linux",
            "license": "https://opensource.org/licenses/MIT",
            "codeRepository": REPO,
            "offers": { "@type": "Offer", "price": "0", "priceCurrency": "USD" },
            "author": people,
            "publisher": { "@id": format!("{SITE}/#organization") },
        }),
    ]
}

/// Where the site's borrowed artwork and fonts come from, as their licences ask.
const ARTWORK: &str = r#"<section class="block doc"><h2>Artwork and fonts</h2>
<p>The R in the front page’s headline is the Rust logo © Rust Foundation, <a href="https://creativecommons.org/licenses/by/4.0/">CC-BY 4.0</a>, from <a href="https://github.com/rust-lang/rust-artwork">rust-lang/rust-artwork</a>, recoloured. Rustyard is not affiliated with or endorsed by the Rust Foundation.</p>
<p>The site is set in Geist and Geist Mono by Vercel, under the SIL Open Font License, which is served beside the fonts.</p></section>
"#;

fn about_page(index: &Index, thanks: &[Contributor]) -> String {
    let summary = esc(&credits::summary()).replace(
        credits::EMPLOYER.0,
        &format!(r#"<a href="{}">{}</a>"#, credits::EMPLOYER.1, credits::EMPLOYER.0),
    );
    let mut body = format!(
        r#"<header class="page-head"><h1>Who makes Rustyard</h1>
<p class="intro">{summary} It is free and open source under the MIT license, and <a {TO_REPO} href="{REPO}/graphs/contributors">people outside the team</a> add apps and fixes too.</p></header>
<ul class="people">
"#
    );
    for p in &PEOPLE {
        let mut links = Vec::new();
        if let Some(l) = p.linkedin {
            links.push(format!(r#"<a href="{}">LinkedIn</a>"#, esc(l)));
        }
        links.push(format!(r#"<a href="{}">GitHub ({})</a>"#, esc(p.github), esc(p.login)));
        let _ = writeln!(
            body,
            r#"<li id="{}"><h2>{}</h2><p>{}</p></li>"#,
            esc(&p.login.to_lowercase()),
            esc(p.name),
            links.join(" · ")
        );
    }
    body.push_str("</ul>\n");
    if !thanks.is_empty() {
        body.push_str(
            r#"<section class="block" id="thanks"><h2>Thank you</h2><p class="intro">To everyone outside the team whose pull request added an app or a fix.</p>
<ul class="thanks">
"#,
        );
        for c in thanks {
            let _ = writeln!(
                body,
                r#"<li><a {TO_REPO} href="https://github.com/{0}">{1}<span>{0}</span></a></li>"#,
                c.login,
                avatar(c)
            );
        }
        body.push_str("</ul></section>\n");
    }
    body.push_str(ARTWORK);
    let mut graph = vec![json!({
        "@type": "AboutPage",
        "url": format!("{SITE}/about/"),
        "name": format!("Who makes Rustyard: {}", credits::names()),
        "about": { "@id": format!("{SITE}/#app") },
        "mainEntity": PEOPLE.iter().map(|p| json!({ "@id": person_id(p) })).collect::<Vec<_>>(),
    })];
    graph.extend(PEOPLE.iter().map(person_ld));
    graph.extend(rustyard_ld(rustyard_version(index)));
    graph.push(breadcrumbs(&[("Rustyard", ""), ("About", "about/")]));
    body.push_str(&json_ld(graph));
    layout(
        "About Rustyard: the team behind the open-source Rust app store",
        &format!(
            "Rustyard, the free, open-source Rust app store, is a team effort by {}, AI engineers at {}. They started it together.",
            credits::names(),
            credits::EMPLOYER.0
        ),
        "about/",
        &body,
    )
}

/// Rustyard's own stars, counted by the Site workflow when it builds the pages.
/// The visitor's browser never asks GitHub.
fn own_stars() -> Option<u64> {
    std::env::var("RUSTYARD_STARS").ok()?.trim().parse().ok()
}

/// GitHub logins of Rustyard's contributors: the authors of merged pull
/// requests, most first, then anyone else GitHub counts commits for. The Site
/// workflow saves them to the file `RUSTYARD_CONTRIBUTORS` names, one a line.
fn own_contributors() -> String {
    std::env::var_os("RUSTYARD_CONTRIBUTORS")
        .and_then(|path| std::fs::read_to_string(path).ok())
        .unwrap_or_default()
}

/// The people outside the team to thank, each once: no team members, no
/// bots, and only logins GitHub could have given, so each one is safe in a
/// link.
fn contributors(list: &str) -> Vec<&str> {
    let mut seen = BTreeSet::new();
    list.lines()
        .map(str::trim)
        .filter(|l| {
            !l.is_empty()
                && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !l.ends_with("-bot")
                && !PEOPLE.iter().any(|p| p.login.eq_ignore_ascii_case(l))
                && seen.insert(l.to_ascii_lowercase())
        })
        .collect()
}

/// Someone outside the team who contributed to Rustyard.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Contributor {
    login: String,
    avatar: Option<Picture>,
}

/// The people to thank, with the site's own copies of their GitHub pictures,
/// so visitors never load one from GitHub.
fn local_contributors(out: &Path) -> Vec<Contributor> {
    let list = own_contributors();
    let logins = contributors(&list);
    let urls: Vec<String> = logins.iter().map(|l| avatar_url(l)).collect();
    let avatars = local_pictures(&urls, out, "avatars");
    println!("fetched {} of {} contributor pictures", avatars.len(), urls.len());
    logins
        .into_iter()
        .map(|login| Contributor {
            login: login.to_string(),
            avatar: avatars.get(&avatar_url(login)).cloned(),
        })
        .collect()
}

fn avatar_url(login: &str) -> String {
    format!("https://avatars.githubusercontent.com/{login}?size={ICON_SIZE}")
}

/// A contributor's picture, or the first letter of their login.
fn avatar(c: &Contributor) -> String {
    match &c.avatar {
        Some(p) => format!(
            r#"<img class="avatar" src="{}" width="40" height="40" alt="" loading="lazy">"#,
            esc(&p.path)
        ),
        None => format!(
            r#"<span class="avatar" aria-hidden="true">{}</span>"#,
            initial(&c.login)
        ),
    }
}

fn initial(login: &str) -> String {
    login.chars().take(1).flat_map(char::to_uppercase).collect()
}

const THANKS_W: usize = 720;
const THANKS_COLUMNS: usize = 8;
const THANKS_CELL_H: usize = 96;
const THANKS_PICTURE: usize = 56;
/// Longer logins are cut short to fit under their picture.
const THANKS_LOGIN_CHARS: usize = 13;

/// The contributors as pictures with their logins, light and dark, for the
/// README. GitHub shows a README's SVG as an image, which loads nothing from
/// elsewhere, so the pictures are inside it.
fn contributor_files(thanks: &[Contributor]) -> Vec<(&'static str, String)> {
    if thanks.is_empty() {
        return Vec::new();
    }
    [
        ("contributors-light.svg", "#4a4945", "#e8e6dc"),
        ("contributors-dark.svg", "#d6d2ca", "#3b3934"),
    ]
    .into_iter()
    .map(|(file, text, edge)| (file, contributor_svg(thanks, text, edge)))
    .collect()
}

fn contributor_svg(thanks: &[Contributor], text: &str, edge: &str) -> String {
    use base64::Engine as _;
    let cell_w = THANKS_W / THANKS_COLUMNS;
    let height = thanks.len().div_ceil(THANKS_COLUMNS) * THANKS_CELL_H;
    let logins: Vec<&str> = thanks.iter().map(|c| c.login.as_str()).collect();
    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{THANKS_W}" height="{height}" viewBox="0 0 {THANKS_W} {height}" role="img" aria-label="Rustyard's contributors: {}">"#,
        esc(&logins.join(", "))
    );
    let _ = write!(
        svg,
        r#"<style>.t{{font:12px -apple-system,"Segoe UI",Helvetica,Arial,sans-serif;fill:{text}}}.l{{font-size:22px;font-weight:600}}</style><defs><clipPath id="round" clipPathUnits="objectBoundingBox"><circle cx=".5" cy=".5" r=".5"/></clipPath></defs>"#
    );
    for (row, people) in thanks.chunks(THANKS_COLUMNS).enumerate() {
        let left = (THANKS_W - people.len() * cell_w) / 2;
        let top = row * THANKS_CELL_H + 8;
        for (i, c) in people.iter().enumerate() {
            let cx = left + i * cell_w + cell_w / 2;
            let r = THANKS_PICTURE / 2;
            match &c.avatar {
                Some(p) => {
                    let _ = write!(
                        svg,
                        r#"<image href="data:image/png;base64,{}" x="{}" y="{top}" width="{THANKS_PICTURE}" height="{THANKS_PICTURE}" clip-path="url(#round)"/>"#,
                        base64::engine::general_purpose::STANDARD.encode(&p.png),
                        cx - r
                    );
                }
                None => {
                    let _ = write!(
                        svg,
                        r#"<circle cx="{cx}" cy="{}" r="{r}" fill="{edge}"/><text class="t l" x="{cx}" y="{}" text-anchor="middle">{}</text>"#,
                        top + r,
                        top + r + 8,
                        esc(&initial(&c.login))
                    );
                }
            }
            let _ = write!(
                svg,
                r#"<circle cx="{cx}" cy="{}" r="{r}" fill="none" stroke="{edge}"/><text class="t" x="{cx}" y="{}" text-anchor="middle">{}</text>"#,
                top + r,
                top + THANKS_PICTURE + 20,
                esc(&short_login(&c.login))
            );
        }
    }
    svg.push_str("</svg>\n");
    svg
}

fn short_login(login: &str) -> String {
    if login.chars().count() <= THANKS_LOGIN_CHARS {
        return login.to_string();
    }
    let mut short: String = login.chars().take(THANKS_LOGIN_CHARS - 1).collect();
    short.push('…');
    short
}

/// When each of Rustyard's stars was given, as Unix seconds, oldest first.
/// The Site workflow saves GitHub's list of them to the file
/// `RUSTYARD_STAR_TIMES` names, one time a line.
fn own_star_times() -> Vec<i64> {
    let Some(path) = std::env::var_os("RUSTYARD_STAR_TIMES") else {
        return Vec::new();
    };
    let mut times: Vec<i64> = std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(unix_time)
        .collect();
    times.sort_unstable();
    times
}

/// GitHub's "2026-12-17T12:03:04Z" as Unix seconds.
fn unix_time(s: &str) -> Option<i64> {
    let (date, clock) = s.trim().strip_suffix('Z')?.split_once('T')?;
    let mut d = date.split('-').map(str::parse::<i64>);
    let (year, month, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let mut c = clock.split(':').map(str::parse::<i64>);
    let (h, m, s) = (c.next()?.ok()?, c.next()?.ok()?, c.next()?.ok()?);
    Some(days_from_civil(year, month, day) * 86_400 + h * 3600 + m * 60 + s)
}

/// Days since 1970-01-01, by Howard Hinnant's `days_from_civil`.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
}

/// The inverse of [`days_from_civil`]: year, month (1 to 12) and day.
fn civil_from_days(days: i64) -> (i64, usize, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month as usize, day)
}

/// A moment in UTC as "Dec 17", with the hour when the chart spans days and
/// the year when it spans most of one.
fn moment(t: i64, span: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (year, month, day) = civil_from_days(t.div_euclid(86_400));
    let date = format!("{} {day}", MONTHS[month - 1]);
    match span {
        s if s < 4 * 86_400 => format!("{date}, {:02}:00", t.rem_euclid(86_400) / 3600),
        s if s > 300 * 86_400 => format!("{date}, {year}"),
        _ => date,
    }
}

/// The step between the chart's grid lines and how many there are: three to
/// five steps of 1, 1.5, 2, 2.5, 3 or 5 times a power of ten, with the
/// lowest top that still clears `total`.
fn chart_scale(total: usize) -> (usize, usize) {
    let target = total + 1;
    let mut best: Option<(usize, usize)> = None;
    let mut magnitude = 1;
    while magnitude <= target {
        for step in [2, 3, 4, 5, 6, 10]
            .map(|f| magnitude * f / 2)
            .into_iter()
            .filter(|&s| s > 0)
        {
            let lines = target.div_ceil(step);
            if (3..=5).contains(&lines) && best.is_none_or(|(s, l)| step * lines < s * l) {
                best = Some((step, lines));
            }
        }
        magnitude *= 10;
    }
    best.unwrap_or((1, target))
}

const SCENE_W: i64 = 720;
const SCENE_H: i64 = 300;
/// Where the yard art from the site's footer starts; the sky above it is
/// filled with its top colour.
const YARD_TOP: i64 = 48;
const BOARD: (i64, i64, i64, i64) = (16, 14, 452, 214);
const SCREEN: (i64, i64, i64, i64) = (26, 24, 442, 204);
const PLOT_LEFT: i64 = 76;
const PLOT_RIGHT: i64 = 426;
const PLOT_TOP: i64 = 64;
const PLOT_BOTTOM: i64 = 170;
const POSTS: [i64; 2] = [92, 368];
const GROUND: i64 = 276;
const HEADLINE_X: i64 = 478;
const INK: &str = "#1c1411";

/// One theme of the star chart: the site's dusk yard for light, its night
/// yard for dark.
struct Scene {
    file: &'static str,
    yard: &'static str,
    sky_top: &'static str,
    screen: &'static str,
    grid: &'static str,
    label: &'static str,
    title: &'static str,
    line: &'static str,
    lamp: &'static str,
    count: &'static str,
    count_shadow: &'static str,
    star: &'static str,
    caption: &'static str,
}

const SCENES: [Scene; 2] = [
    Scene {
        file: "stars-light.svg",
        yard: include_str!("../../../../site/art/footer.svg"),
        sky_top: "#faf9f5",
        screen: "#fffaf3",
        grid: "#eadccb",
        label: "#7a6a5c",
        title: "#b5400f",
        line: "#f05000",
        lamp: "#5a544d",
        count: INK,
        count_shadow: "#fd5501",
        star: "#fd5501",
        caption: "#3b2a22",
    },
    Scene {
        file: "stars-dark.svg",
        yard: include_str!("../../../../site/art/footer-night.svg"),
        sky_top: "#191816",
        screen: "#1d191c",
        grid: "#352d32",
        label: "#a8a39a",
        title: "#ff7f3a",
        line: "#ff7f3a",
        lamp: "#ffd28a",
        count: "#fff1e0",
        count_shadow: "#c23e02",
        star: "#ff7f3a",
        caption: "#d9d3c8",
    },
];

/// The yard art's drawing without its own `<svg>` element, to place inside
/// the chart.
fn yard_drawing(svg: &str) -> &str {
    let start = svg.find('>').map_or(0, |i| i + 1);
    let end = svg.rfind("</svg>").unwrap_or(svg.len());
    &svg[start..end]
}

/// The rows of a glyph in the yard's 5-by-7 stencil type.
fn stencil(c: char) -> &'static [&'static str; 7] {
    match c {
        '0' => &[".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        '1' => &["..#..", ".##..", "..#..", "..#..", "..#..", "..#..", ".###."],
        '2' => &[".###.", "#...#", "....#", "...#.", "..#..", ".#...", "#####"],
        '3' => &["#####", "...#.", "..#..", "...#.", "....#", "#...#", ".###."],
        '4' => &["...#.", "..##.", ".#.#.", "#..#.", "#####", "...#.", "...#."],
        '5' => &["#####", "#....", "####.", "....#", "....#", "#...#", ".###."],
        '6' => &["..##.", ".#...", "#....", "####.", "#...#", "#...#", ".###."],
        '7' => &["#####", "....#", "...#.", "..#..", ".#...", ".#...", ".#..."],
        '8' => &[".###.", "#...#", "#...#", ".###.", "#...#", "#...#", ".###."],
        '9' => &[".###.", "#...#", "#...#", ".####", "....#", "...#.", ".##.."],
        ',' => &["..", "..", "..", "..", "..", ".#", "#."],
        'A' => &[".###.", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"],
        'B' => &["####.", "#...#", "#...#", "####.", "#...#", "#...#", "####."],
        'G' => &[".####", "#....", "#....", "#.###", "#...#", "#...#", ".###."],
        'H' => &["#...#", "#...#", "#...#", "#####", "#...#", "#...#", "#...#"],
        'I' => &["###", ".#.", ".#.", ".#.", ".#.", ".#.", "###"],
        'N' => &["#...#", "##..#", "#.#.#", "#..##", "#...#", "#...#", "#...#"],
        'O' => &[".###.", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        'R' => &["####.", "#...#", "#...#", "####.", "#.#..", "#..#.", "#...#"],
        'S' => &[".####", "#....", "#....", ".###.", "....#", "....#", "####."],
        'T' => &["#####", "..#..", "..#..", "..#..", "..#..", "..#..", "..#.."],
        'U' => &["#...#", "#...#", "#...#", "#...#", "#...#", "#...#", ".###."],
        'Y' => &["#...#", "#...#", ".#.#.", "..#..", "..#..", "..#..", "..#.."],
        '*' => &[
            "...#...", "..###..", "#######", ".#####.", "..###..", ".##.##.", "##...##",
        ],
        _ => &["...", "...", "...", "...", "...", "...", "..."],
    }
}

/// Text in stencil type as one path of `unit`-sized pixels, and the width
/// it takes.
fn stencil_path(text: &str, x: i64, y: i64, unit: i64) -> (String, i64) {
    let mut d = String::new();
    let mut left = x;
    for c in text.chars() {
        let rows = stencil(c);
        for (r, row) in rows.iter().enumerate() {
            let mut run: Option<i64> = None;
            for (k, on) in row.chars().map(|p| p == '#').chain([false]).enumerate() {
                let k = k as i64;
                match (on, run) {
                    (true, None) => run = Some(k),
                    (false, Some(start)) => {
                        let _ = write!(
                            d,
                            "M{} {}h{}v{unit}h-{}z",
                            left + start * unit,
                            y + r as i64 * unit,
                            (k - start) * unit,
                            (k - start) * unit
                        );
                        run = None;
                    }
                    _ => {}
                }
            }
        }
        left += (rows[0].len() as i64 + 1) * unit;
    }
    (d, left - x - unit)
}

fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The billboard the graph hangs on: two posts, a rust frame
/// with bolts and a lid, and two lamps on top.
fn billboard(svg: &mut String, scene: &Scene) {
    let (left, top, right, bottom) = BOARD;
    for x in POSTS {
        let _ = write!(
            svg,
            r##"<rect x="{x}" y="{bottom}" width="12" height="{}" fill="{INK}"/><rect x="{}" y="{bottom}" width="8" height="{}" fill="#4a4540"/><rect x="{}" y="{bottom}" width="2" height="{}" fill="#5a544d"/>"##,
            GROUND - bottom,
            x + 2,
            GROUND - bottom - 2,
            x + 2,
            GROUND - bottom - 2
        );
    }
    for x in [POSTS[0] + 30, POSTS[1] - 18] {
        let _ = write!(
            svg,
            r##"<rect x="{x}" y="4" width="2" height="10" fill="{INK}"/><rect x="{}" y="0" width="16" height="8" fill="{INK}"/><rect x="{}" y="2" width="12" height="4" fill="{}"/>"##,
            x - 7,
            x - 5,
            scene.lamp
        );
    }
    let (w, h) = (right - left, bottom - top);
    let _ = write!(
        svg,
        r##"<rect x="{}" y="{top}" width="{}" height="{h}" fill="{INK}"/><rect x="{left}" y="{}" width="{w}" height="{}" fill="{INK}"/><rect x="{}" y="{}" width="{}" height="{}" fill="#c23e02"/><rect x="{}" y="{}" width="{}" height="4" fill="#ff7f3a"/><rect x="{}" y="{}" width="{}" height="4" fill="#87300b"/><rect x="{}" y="{}" width="{}" height="2" fill="url(#bolts)"/><rect x="{}" y="{}" width="{}" height="2" fill="url(#bolts)"/>"##,
        left + 2,
        w - 4,
        top + 2,
        h - 4,
        left + 2,
        top + 2,
        w - 4,
        h - 4,
        left + 2,
        top + 2,
        w - 4,
        left + 2,
        bottom - 6,
        w - 4,
        left + 8,
        top + 3,
        w - 16,
        left + 8,
        bottom - 5,
        w - 16,
    );
    let (sl, st, sr, sb) = SCREEN;
    let _ = write!(
        svg,
        r#"<rect x="{}" y="{}" width="{}" height="{}" fill="{INK}"/><rect x="{sl}" y="{st}" width="{}" height="{}" fill="{}"/>"#,
        sl - 2,
        st - 2,
        sr - sl + 4,
        sb - st + 4,
        sr - sl,
        sb - st,
        scene.screen
    );
}

/// How Rustyard's stars added up: a line graph on a billboard in the yard
/// from the site's footer, at dusk for light and at night for dark, with the
/// count in the yard's stencil type beside it. Drawn whole with its own
/// colours, so it also stands alone as an image. Empty without star times.
fn star_scene(times: &[i64], now: i64, scene: &Scene) -> String {
    let Some(&first) = times.first() else {
        return String::new();
    };
    let total = times.len();
    let span = (now - first).max(3600);
    let (step, lines) = chart_scale(total);
    let ceiling = (step * lines) as f64;
    let height = (PLOT_BOTTOM - PLOT_TOP) as f64;
    let y_of = |n: usize| PLOT_BOTTOM as f64 - height * n as f64 / ceiling;
    let width = PLOT_RIGHT - PLOT_LEFT;
    let at = |x: i64| first + span * x / width;

    let mut svg = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{SCENE_W}" height="{SCENE_H}" viewBox="0 0 {SCENE_W} {SCENE_H}" role="img" aria-label="GitHub stars for Rustyard: {total} by {}, counted from the first star on {} (UTC)">"#,
        moment(now, span),
        moment(first, span)
    );
    let _ = write!(
        svg,
        r#"<style>.t{{font:13px ui-monospace,"SF Mono",Menlo,Consolas,monospace}}</style><defs><linearGradient id="fade" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="{0}" stop-opacity=".32"/><stop offset="1" stop-color="{0}" stop-opacity="0"/></linearGradient><pattern id="bolts" width="16" height="2" patternUnits="userSpaceOnUse"><rect width="2" height="2" fill="{INK}" fill-opacity=".55"/></pattern></defs>"#,
        scene.line
    );
    let _ = write!(
        svg,
        r#"<g shape-rendering="crispEdges"><rect width="{SCENE_W}" height="{}" fill="{}"/><svg y="{YARD_TOP}" width="{SCENE_W}" height="{}" viewBox="0 0 1600 560">{}</svg>"#,
        YARD_TOP + 1,
        scene.sky_top,
        SCENE_H - YARD_TOP,
        yard_drawing(scene.yard)
    );
    billboard(&mut svg, scene);

    let (title, _) = stencil_path("STAR HISTORY", SCREEN.0 + 14, SCREEN.1 + 12, 2);
    let _ = write!(svg, r#"<path d="{title}" fill="{}"/>"#, scene.title);
    for k in 0..=lines {
        let y = y_of(step * k).round() as i64;
        let _ = write!(
            svg,
            r#"<rect x="{PLOT_LEFT}" y="{y}" width="{width}" height="1" fill="{}"/>"#,
            if k == 0 { scene.label } else { scene.grid }
        );
    }
    svg.push_str("</g>");

    let recent = total - times.partition_point(|&t| t <= now - 86_400);
    let note = if recent > 0 {
        format!("+{} in the last day", grouped(recent))
    } else {
        format!("since {}", moment(first, 400 * 86_400))
    };
    let _ = write!(
        svg,
        r#"<text class="t" x="{}" y="{}" text-anchor="end" fill="{}">{note}</text>"#,
        SCREEN.2 - 14,
        SCREEN.1 + 25,
        scene.label
    );
    for k in 0..=lines {
        let _ = write!(
            svg,
            r#"<text class="t" x="{}" y="{:.0}" text-anchor="end" fill="{}">{}</text>"#,
            PLOT_LEFT - 10,
            y_of(step * k) + 4.0,
            scene.label,
            grouped(step * k)
        );
    }
    for (x, anchor) in [(0, "start"), (width / 2, "middle"), (width, "end")] {
        let _ = write!(
            svg,
            r#"<text class="t" x="{}" y="{}" text-anchor="{anchor}" fill="{}">{}</text>"#,
            PLOT_LEFT + x,
            PLOT_BOTTOM + 22,
            scene.label,
            moment(at(x), span)
        );
    }

    let mut line = String::new();
    for x in (0..width).step_by(2).chain([width]) {
        let n = times.partition_point(|&s| s <= at(x));
        let _ = write!(
            line,
            "{}{} {:.1}",
            if line.is_empty() { "M" } else { "L" },
            PLOT_LEFT + x,
            y_of(n)
        );
    }
    let end_y = y_of(total);
    let _ = write!(
        svg,
        r#"<path d="{line}L{PLOT_RIGHT} {PLOT_BOTTOM}L{PLOT_LEFT} {PLOT_BOTTOM}Z" fill="url(#fade)"/><path d="{line}" fill="none" stroke="{0}" stroke-width="2.5" stroke-linejoin="round" stroke-linecap="round"/><circle cx="{PLOT_RIGHT}" cy="{end_y:.1}" r="9" fill="{0}" fill-opacity=".2"/><circle cx="{PLOT_RIGHT}" cy="{end_y:.1}" r="4.5" fill="{0}" stroke="{1}" stroke-width="2"/>"#,
        scene.line, scene.screen
    );

    let count = grouped(total);
    let unit = if count.len() > 5 { 5 } else { 6 };
    let (shadow, _) = stencil_path(&count, HEADLINE_X + unit / 2 + 1, 62 + unit / 2 + 1, unit);
    let (digits, used) = stencil_path(&count, HEADLINE_X, 62, unit);
    let star_x = HEADLINE_X + used + 2 * unit;
    let (star_shadow, _) = stencil_path("*", star_x + unit / 2 + 1, 62 + unit / 2 + 1, unit);
    let (star, _) = stencil_path("*", star_x, 62, unit);
    let (caption, _) = stencil_path("STARS ON GITHUB", HEADLINE_X, 62 + 7 * unit + 14, 2);
    let _ = write!(
        svg,
        r#"<g shape-rendering="crispEdges"><path d="{shadow}{star_shadow}" fill="{}"/><path d="{digits}" fill="{}"/><path d="{star}" fill="{}"/><path d="{caption}" fill="{}"/></g></svg>"#,
        scene.count_shadow, scene.count, scene.star, scene.caption
    );
    svg.push('\n');
    svg
}

/// The star chart as files of its own, `stars-light.svg` and
/// `stars-dark.svg`, for the README and the home page. GitHub's image proxy
/// keeps them no longer than the Pages cache allows, so the README's chart
/// follows each hourly build.
fn star_chart_files(times: &[i64], now: i64) -> Vec<(&'static str, String)> {
    if times.is_empty() {
        return Vec::new();
    }
    SCENES.iter().map(|s| (s.file, star_scene(times, now, s))).collect()
}

/// The star chart for the home page: the light and dark files, shown by
/// theme, under a layer that names the count at each point on hover.
fn star_chart(times: &[i64], now: i64) -> String {
    let Some(&first) = times.first() else {
        return String::new();
    };
    let span = (now - first).max(3600);
    let label = format!(
        "GitHub stars for Rustyard: {} by {}, counted from the first star on {} (UTC)",
        times.len(),
        moment(now, span),
        moment(first, span)
    );
    let [light, dark] = SCENES
        .each_ref()
        .map(|s| versioned(s.file, star_scene(times, now, s).as_bytes()));
    const GROUPS: i64 = 14;
    let width = (PLOT_RIGHT - PLOT_LEFT) / GROUPS;
    let mut hits = String::new();
    for g in 0..GROUPS {
        let t = first + span * (g + 1) / GROUPS;
        let _ = write!(
            hits,
            r#"<rect class="sh-hit" x="{}" y="{PLOT_TOP}" width="{width}" height="{}"><title>{} stars by {} UTC</title></rect>"#,
            PLOT_LEFT + g * width,
            PLOT_BOTTOM - PLOT_TOP,
            times.partition_point(|&s| s <= t),
            moment(t, span)
        );
    }
    format!(
        r#"<div class="sh"><img class="sh-light" src="{light}" width="{SCENE_W}" height="{SCENE_H}" alt="{label}"><img class="sh-dark" src="{dark}" width="{SCENE_W}" height="{SCENE_H}" alt="{label}"><svg class="sh-hits" viewBox="0 0 {SCENE_W} {SCENE_H}" aria-hidden="true">{hits}</svg></div>"#
    )
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Where to read about and add to the project, for the closing pitch and the
/// footer.
fn project_links() -> String {
    format!(
        r#"<a href="/agents/#mcp">MCP server</a><a href="/agents/#api">API</a><a {TO_REPO} href="{REPO}/tree/main/registry">Registry</a><a {TO_REPO} href="{REPO}/blob/main/CONTRIBUTING.md">Add an app</a>"#
    )
}

/// The closing pitch to star the project, with how its stars added up.
/// Empty when the build has no star times.
fn star_history() -> String {
    let times = own_star_times();
    let chart = star_chart(&times, unix_now());
    if chart.is_empty() {
        return String::new();
    }
    let count = own_stars().unwrap_or(times.len() as u64);
    let since = moment(times[0], 400 * 86_400);
    format!(
        r#"<section class="stars-history wrap" aria-labelledby="stars-title">
<div><h2 id="stars-title">Free, open source, built in the open.</h2><p>MIT licensed. If Rustyard found you something good, a star helps others find it.</p><a class="button big" {TO_REPO} href="{REPO}">{gh}Star on GitHub<span class="n"><span class="st" aria-hidden="true">★</span> {n}</span></a><p class="links"><a href="/get/">Download</a>{links}</p></div>
<figure><figcaption><strong>Star history</strong><span>{n} stars since {since}</span></figcaption>{chart}</figure>
</section>
"#,
        gh = github_mark(),
        n = stars(count),
        links = project_links(),
    )
}

/// The page around `body`: the header, and the footer with its pixel-art
/// yard. The front page's hero shares the header's warm ground.
fn layout(title: &str, description: &str, path: &str, body: &str) -> String {
    let (title, description) = (esc(title), esc(description));
    let count = own_stars().map(|n| format!(", {} stars", stars(n))).unwrap_or_default();
    let nav_count = format!(
        r#"<span class="n"><span class="st" aria-hidden="true">★</span>{}</span>"#,
        own_stars().map(stars).unwrap_or_default()
    );
    let footer_count = own_stars()
        .map(|n| format!(r#"<span class="st" aria-hidden="true">★</span> {} · "#, stars(n)))
        .unwrap_or_default();
    let authors = credits::names();
    let style = asset("style.css");
    let (regular, semibold) = (asset("fonts/Geist-Regular.woff2"), asset("fonts/Geist-SemiBold.woff2"));
    let wordmark = asset("art/wordmark.svg");
    let section = path.split('/').next().unwrap_or_default();
    let here = |s: &str| match (s == section, path == format!("{s}/")) {
        (true, true) => r#" aria-current="page""#,
        (true, false) => r#" aria-current="true""#,
        _ => "",
    };
    let (nav_apps, nav_alt, nav_agents, nav_about) =
        (here("apps"), here("alternatives"), here("agents"), here("about"));
    let home_class = if path.is_empty() { r#" class="home""# } else { "" };
    let (gh, links) = (github_mark(), project_links());
    format!(
        r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; style-src 'self'; script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; img-src 'self'; font-src 'self'; base-uri 'none'; form-action 'self'">
<meta name="referrer" content="no-referrer">
<title>{title}</title>
<meta name="description" content="{description}">
<meta name="author" content="{authors}">
<link rel="canonical" href="{SITE}/{path}">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{description}">
<meta property="og:type" content="website">
<meta property="og:url" content="{SITE}/{path}">
<meta property="og:image" content="{SITE}/art/hero.png">
<meta property="og:image:width" content="1280">
<meta property="og:image:height" content="640">
<meta property="og:image:alt" content="The Rustyard logo. There's a Rust alternative for that.">
<meta name="twitter:card" content="summary_large_image">
<link rel="icon" href="/favicon.png">
<link rel="preload" href="{regular}" as="font" type="font/woff2" crossorigin>
<link rel="preload" href="{semibold}" as="font" type="font/woff2" crossorigin>
<link rel="stylesheet" href="{style}">
{SCRIPT_SLOT}</head>
<body{home_class}>
<a class="skip" href="#main">Skip to content</a>
<header class="top">
<div class="top-in">
<a class="brand" href="/"><img src="/favicon.png" width="36" height="36" alt=""><span>rustyard</span></a>
<nav aria-label="Main"><a href="/#apps"{nav_apps}>Apps</a><a href="/alternatives/"{nav_alt}>Alternatives</a><a href="/agents/"{nav_agents}>For agents</a><a href="/about/"{nav_about}>About</a></nav>
<div class="actions"><button class="theme-toggle" type="button" aria-label="Switch to dark mode" hidden>{THEME_ICONS}</button><a class="star-split" {TO_REPO} href="{REPO}" aria-label="Star Rustyard on GitHub{count}"><span class="s">{gh}Star</span>{nav_count}</a><a class="button" href="/get/">Get<span class="long"> Rustyard</span></a></div>
</div>
</header>
<main id="main">
{body}</main>
<footer class="bottom">
<div class="yard"><img class="wordmark" src="{wordmark}" width="474" height="94" alt=""></div>
<div class="bottom-in">
<div class="row"><p>A team effort by <a href="/about/">{authors}</a>. Not affiliated with the Rust Foundation.</p><nav aria-label="Footer"><a href="/#apps">Apps</a><a href="/alternatives/">Alternatives</a>{links}</nav></div>
<div class="row"><p class="quiet">{PRIVACY}</p><div class="repo"><a class="pill" {TO_REPO} href="{REPO}">{footer_count}MIT licensed, open source</a><a class="gh-button" {TO_REPO} href="{REPO}" aria-label="Rustyard on GitHub">{gh}</a></div></div>
</div>
</footer>
</body>
</html>
"##
    )
}

/// The app's logo, from the site's own copy (see [`local_icons`]), or its
/// first letter.
fn tile(app: &App) -> String {
    match app.meta.icon.as_deref().filter(|u| u.starts_with("/icons/")) {
        Some(url) => format!(
            r#"<img class="tile" src="{}" width="44" height="44" alt="" loading="lazy">"#,
            esc(url)
        ),
        None => {
            let letter: String = app
                .manifest
                .name
                .chars()
                .find(|c| c.is_alphanumeric())
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default();
            format!(r#"<span class="tile" aria-hidden="true">{}</span>"#, esc(&letter))
        }
    }
}

/// What an application replaces, by display name.
fn replaces(index: &Index, app: &App) -> Vec<String> {
    app.manifest
        .alternatives_to
        .iter()
        .map(|a| index.incumbent_name(a.name()).to_string())
        .collect()
}

fn flags(app: &App) -> String {
    let mut flag = String::new();
    if app.unofficial().is_some() {
        flag.push_str(r#" <span class="flag">Unofficial</span>"#);
    }
    if let Some(note) = app.partial_rust_note() {
        let _ = write!(
            flag,
            r#" <span class="flag part" title="{}">Partly Rust · {}%</span>"#,
            esc(&note),
            app.meta.rust_percent
        );
    }
    if let Some(note) = app.new_project_note() {
        let _ = write!(
            flag,
            r#" <span class="flag new" title="{}">New project</span>"#,
            esc(&note)
        );
    }
    flag
}

/// The systems an app runs on, as Rustyard's keys: "windows macos linux".
fn os_keys(app: &App) -> String {
    Os::ALL
        .iter()
        .filter(|o| app.supports(**o))
        .map(|o| o.key())
        .collect::<Vec<_>>()
        .join(" ")
}

fn card(index: &Index, app: &App) -> String {
    let direct = app.manifest.overall_relation() == Relation::Direct;
    card_replacing(app, &replaces(index, app), direct)
}

/// How strongly a card's pixel top is coloured: five steps by how much of
/// the app's code is Rust, so the more Rust, the more orange.
fn rust_shade(percent: u8) -> String {
    format!("rust-{}", rust_step(percent))
}

/// A release tag as a card shows it: "v1.2.3" for a plain version, and the
/// tag as published when it names more than the version, like
/// "rust-v0.179.0".
fn card_version(tag: &str) -> String {
    let shown = version::display(tag);
    if shown.starts_with(|c: char| c.is_ascii_digit()) {
        format!("v{shown}")
    } else {
        shown.to_string()
    }
}

/// A card that names `old` as what the app is for and, on the same line, how
/// closely it replaces them: away from the share of Rust, which it says
/// nothing about. crates/site-web swaps the names in `<s>` for the one a search
/// matched and marks it partial or not, and the stylesheet shows the Direct
/// or Partial badge to match.
fn card_replacing(app: &App, old: &[String], direct: bool) -> String {
    let flag = flags(app);
    let struck = if direct { "<s>" } else { r#"<s class="partial">"# };
    let updated = updated_at(app);
    let rust = match app.meta.rust_percent {
        0 => String::new(),
        p => format!("<span>{p}% Rust</span>"),
    };
    let ver = app
        .meta
        .latest_version
        .as_deref()
        .map(|v| format!(r#"<span class="ver">{}</span>"#, esc(&card_version(v))))
        .unwrap_or_default();
    format!(
        r#"<a class="card {dissolve}" href="/apps/{id}/" data-id="{id}" data-stars="{n}" data-updated="{updated}" data-name="{sort}" data-os="{os}" data-category="{cat}"><span class="card-top">{tile}</span><span class="what"><strong>{name}{flag}</strong><span class="for">for {struck}{old}</s>. {fit}</span><span class="about">{about}</span></span><span class="meta">{stars}{rust}{ver}</span></a>
"#,
        dissolve = rust_shade(app.meta.rust_percent),
        id = esc(app.id()),
        n = app.meta.stars,
        updated = esc(updated.unwrap_or_default()),
        sort = esc(&app.manifest.name.to_lowercase()),
        os = os_keys(app),
        cat = esc(app.manifest.category.as_deref().unwrap_or_default()),
        tile = tile(app),
        fit = fit_badges(),
        old = esc(&old.join(", ")),
        name = esc(&app.manifest.name),
        about = esc(app.description()),
        stars = star_count(app.meta.stars),
    )
}

/// Both badges; the stylesheet shows the one that matches the card's `<s>`.
fn fit_badges() -> &'static str {
    r#"<span class="fit direct" title="Same job, same way of working."><span class="mark" aria-hidden="true"></span>Direct</span><span class="fit partial" title="Overlaps, but works differently."><span class="mark" aria-hidden="true"></span>Partial</span>"#
}

/// What the front page's search reads (crates/site-web): registry/index.json
/// cut down to the fields `search::search` uses and those an [`Index`] needs, in
/// the index's order. `<` is escaped so that no text can end the script element.
fn search_data(index: &Index) -> String {
    let apps: Vec<Value> = index
        .apps
        .iter()
        .map(|a| {
            let m = &a.manifest;
            json!({
                "manifest": {
                    "id": m.id,
                    "name": m.name,
                    "repository": m.repository,
                    "binaries": m.binaries,
                    "alternatives_to": m.alternatives_to,
                    "category": m.category,
                    "description": m.description,
                    "unofficial": m.unofficial,
                },
                "meta": {
                    "description": a.meta.description,
                    "stars": a.meta.stars,
                    "platforms": a.meta.platforms,
                    "unofficial": a.meta.unofficial,
                    "keywords": a.meta.keywords,
                    "partial_rust": a.meta.partial_rust,
                    "new_project": a.meta.new_project,
                },
            })
        })
        .collect();
    let incumbents: Vec<Value> = index
        .incumbents
        .iter()
        .map(|i| json!({ "id": i.id, "name": i.name, "aliases": i.aliases, "maker": i.maker }))
        .collect();
    json!({
        "schema": index.schema,
        "generated_at": index.generated_at,
        "apps": apps,
        "incumbents": incumbents,
    })
    .to_string()
    .replace('<', "\\u003c")
}

/// How many programs the front page lists under "Find by the program you use".
const SWAP_ROWS: usize = 12;

/// The programs to find by on the front page: [`FEATURED`] first, as on the
/// app's Discover page, then those whose best alternative has the most
/// stars. Each with its alternatives written mainly in Rust, best first.
fn swap_programs(index: &Index) -> Vec<(&Incumbent, Vec<(&App, Relation)>)> {
    let found = |inc: &Incumbent| -> Vec<(&App, Relation)> {
        index
            .alternatives_for(inc)
            .into_iter()
            .filter(|(a, ..)| !a.partial_rust())
            .map(|(a, r, _)| (a, r))
            .collect()
    };
    let mut out: Vec<(&Incumbent, Vec<(&App, Relation)>)> = FEATURED
        .iter()
        .filter_map(|id| index.incumbent(id))
        .map(|inc| (inc, found(inc)))
        .filter(|(_, apps)| !apps.is_empty())
        .collect();
    let mut rest: Vec<(&Incumbent, Vec<(&App, Relation)>)> = index
        .incumbents
        .iter()
        .filter(|inc| !out.iter().any(|(o, _)| o.id == inc.id))
        .map(|inc| (inc, found(inc)))
        .filter(|(_, apps)| !apps.is_empty())
        .collect();
    let best = |apps: &[(&App, Relation)]| apps.iter().map(|(a, _)| a.meta.stars).max().unwrap_or(0);
    rest.sort_by(|a, b| best(&b.1).cmp(&best(&a.1)).then(a.0.name.cmp(&b.0.name)));
    out.extend(rest);
    out.truncate(SWAP_ROWS);
    out
}

/// "Find by the program you use": a program, the logos of what replaces it
/// and their names, linking to its alternatives page.
fn swaps(index: &Index) -> String {
    let mut out = String::new();
    for (inc, apps) in swap_programs(index) {
        let logos: String = apps.iter().take(3).map(|(a, _)| tile(a)).collect();
        let names: Vec<String> = apps.iter().take(2).map(|(a, _)| esc(&a.manifest.name)).collect();
        let more = match apps.len().saturating_sub(2) {
            0 => String::new(),
            n => format!(r#"<span aria-hidden="true"> +{n}</span><span class="sr"> and {n} more</span>"#),
        };
        let _ = writeln!(
            out,
            r#"<a class="swap" href="/alternatives/{}/"><strong>{}</strong><span class="to" aria-hidden="true">→</span><span class="logos">{logos}</span><span class="names"><span class="sr">: </span>{}{more}</span></a>"#,
            esc(&inc.id),
            esc(&inc.name),
            names.join(", "),
        );
    }
    if out.is_empty() {
        return out;
    }
    format!(
        "<section id=\"swaps\" class=\"shelf wrap\">\n{}<div class=\"swaps\">\n{out}</div>\n</section>\n",
        shelf_head(
            "Find by the program you use",
            "",
            Some((
                &format!("All {} programs, A to Z", replaced_programs(index)),
                "/alternatives/"
            ))
        )
    )
}

/// A section's heading, one line on what it holds, and a link to all of it.
fn shelf_head(title: &str, about: &str, more: Option<(&str, &str)>) -> String {
    let more = more
        .map(|(label, href)| {
            format!(
                r#"<a class="more" href="{}">{}{}</a>"#,
                esc(href),
                esc(label),
                icon("arrow")
            )
        })
        .unwrap_or_default();
    let about = if about.is_empty() {
        String::new()
    } else {
        format!("<p>{}</p>", esc(about))
    };
    format!(
        "<div class=\"shelf-head\"><div><h2>{}</h2>{about}</div>{more}</div>\n",
        esc(title)
    )
}

/// The command that installs Rustyard on `os` by itself, with nothing
/// downloaded first.
fn install_command(os: Os) -> Option<&'static str> {
    INSTALL
        .iter()
        .find(|m| m.os == Some(os) && m.ready && m.how.starts_with('`') && !m.how.contains("./"))
        .map(|m| m.how.trim_matches('`'))
}

/// The systems Rustyard installs on today for `os`, as one phrase.
fn install_systems(os: Os) -> String {
    let mut systems: Vec<&str> = Vec::new();
    for m in INSTALL.iter().filter(|m| m.os == Some(os) && m.ready) {
        if !systems.contains(&m.system) {
            systems.push(m.system);
        }
    }
    listed(&systems)
}

/// The front page's download: a macOS, Windows and Linux switch made of
/// radio buttons, so it needs no script, and for the system picked the
/// download, the command that installs it and what it runs on. A system
/// with a build for each kind of processor goes to /get/, which picks the
/// one for the visitor's computer.
fn install_cta(index: &Index, badges: &str) -> String {
    let systems = [(Os::Macos, "macOS"), (Os::Windows, "Windows"), (Os::Linux, "Linux")];
    let files = rustyard_downloads(index);
    let version = esc(rustyard_version(index));
    let (mut radios, mut labels, mut links, mut cmds, mut notes) = (
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    );
    for (i, (os, name)) in systems.iter().enumerate() {
        let key = os.key();
        let checked = if i == 0 { " checked" } else { "" };
        let _ = write!(
            radios,
            r#"<input class="sr" type="radio" name="system" id="get-{key}"{checked}>"#
        );
        let _ = write!(
            labels,
            r#"<label for="get-{key}" title="Switch to {name}">{}<span class="sr">{name}</span></label>"#,
            os_icon(*os)
        );
        let builds: Vec<&String> = files.iter().filter(|(p, _)| p.os == *os).map(|(_, u)| u).collect();
        let url = match builds.as_slice() {
            [only] => (*only).clone(),
            _ => "/get/".to_string(),
        };
        let told = if url.starts_with(REPO) && !url.starts_with(&format!("{REPO}/releases/download/")) {
            format!("{TO_REPO} ")
        } else {
            String::new()
        };
        let _ = write!(
            links,
            r#"<a class="button big {key}" {told}href="{}">{}Download for<span class="sr"> {name}</span>{}</a>"#,
            esc(&url),
            icon("download"),
            os_icon(*os)
        );
        let cmd = match os {
            Os::Windows => Some(INSTALL_LINE),
            _ => install_command(*os),
        };
        if let Some(cmd) = cmd {
            let _ = write!(
                cmds,
                r#"<p class="cmd {key}"><span aria-hidden="true">$</span><code>{}</code></p>"#,
                esc(cmd)
            );
        }
        let _ = write!(
            notes,
            r#"<p class="note {key}">Free and open source · v{version} · {}</p>"#,
            esc(&install_systems(*os))
        );
    }
    format!(
        r##"<fieldset class="install"><legend class="sr">Download Rustyard for</legend>{radios}
<div class="seg">{labels}</div>
<div class="go">{links}</div>
{cmds}{badges}{notes}</fieldset>
"##
    )
}

fn os_icon(os: Os) -> &'static str {
    match os {
        Os::Macos => {
            r#"<svg class="os" viewBox="0 0 24 24" aria-hidden="true"><path d="M12.152 6.896c-.948 0-2.415-1.078-3.96-1.04-2.04.027-3.91 1.183-4.961 3.014-2.117 3.675-.546 9.103 1.519 12.09 1.013 1.454 2.208 3.09 3.792 3.039 1.52-.065 2.09-.987 3.935-.987 1.831 0 2.35.987 3.96.948 1.637-.026 2.676-1.48 3.676-2.948 1.156-1.688 1.636-3.325 1.662-3.415-.039-.013-3.182-1.221-3.22-4.857-.026-3.04 2.48-4.494 2.597-4.559-1.429-2.09-3.623-2.324-4.39-2.376-2-.156-3.675 1.09-4.61 1.09zM15.53 3.83c.843-1.012 1.4-2.427 1.245-3.83-1.207.052-2.662.805-3.532 1.818-.78.896-1.454 2.338-1.273 3.714 1.338.104 2.715-.688 3.559-1.701"/></svg>"#
        }
        Os::Windows => {
            r#"<svg class="os" viewBox="0 0 24 24" aria-hidden="true"><path d="M0 3.449 9.75 2.1v9.451H0m10.949-9.602L24 0v11.4H10.949M0 12.6h9.75v9.451L0 20.699M10.949 12.6H24V24l-12.9-1.801"/></svg>"#
        }
        Os::Linux => {
            r#"<svg class="os" viewBox="0 0 24 24" aria-hidden="true"><path fill-rule="evenodd" d="M5.2 15.2a6.8 7.6 0 1 0 13.6 0a6.8 7.6 0 1 0-13.6 0zM8 16.6a4 4.8 0 1 0 8 0a4 4.8 0 1 0-8 0zM7.2 7a4.8 4.8 0 1 0 9.6 0a4.8 4.8 0 1 0-9.6 0zM9.2 6.4a1.1 1.1 0 1 0 2.2 0a1.1 1.1 0 1 0-2.2 0zM12.6 6.4a1.1 1.1 0 1 0 2.2 0a1.1 1.1 0 1 0-2.2 0zM10.8 8.5h2.4L12 10z"/><path d="M4.8 22.6a3.2 1.4 0 1 0 6.4 0a3.2 1.4 0 1 0-6.4 0zM12.8 22.6a3.2 1.4 0 1 0 6.4 0a3.2 1.4 0 1 0-6.4 0z"/></svg>"#
        }
    }
}

/// One README-style badge: a dark label and a coloured value.
fn badge(href: &str, attrs: &str, key: &str, value: &str, tone: &str) -> String {
    format!(
        r#"<li><a class="badge" {attrs}href="{}"><span class="k">{}</span><span class="v {tone}">{}</span></a></li>"#,
        esc(href),
        esc(key),
        esc(value)
    )
}

/// The badges a README would show, with the values the index has.
fn badges(index: &Index, apps: usize) -> String {
    let repo = format!("{TO_REPO} ");
    let mut out = String::from(r#"<ul class="badges" aria-label="About Rustyard">"#);
    out.push_str(&badge(
        &format!("{REPO}/releases/latest"),
        &repo,
        "release",
        &format!("v{}", rustyard_version(index)),
        "green",
    ));
    if let Some(n) = own_stars() {
        out.push_str(&badge(REPO, &repo, "stars", &stars(n), "gold"));
    }
    out.push_str(&badge("#apps", "", "apps", &apps.to_string(), "green"));
    out.push_str(&badge("/agents/#mcp", "", "MCP", "local + remote", "purple"));
    out.push_str(&badge("/agents/#api", "", "OpenAPI", "3.1", "olive"));
    out.push_str(&badge(
        &format!("{REPO}/blob/main/LICENSE"),
        &repo,
        "license",
        "MIT",
        "blue",
    ));
    out.push_str("</ul>\n");
    out
}

/// The catalog in three numbers: apps, systems and the star count.
fn stats(apps: usize) -> String {
    let mut out = format!(
        r##"<section class="stats shelf wrap" aria-label="The catalog in numbers"><div class="stat-row">
<a class="stat" href="#apps"><span class="big">{apps}</span><span>Rust apps you can install</span></a>
<div class="stat"><span class="big">{systems}</span><span>systems: Windows, Mac and Linux</span></div>
"##,
        systems = Os::ALL.len(),
    );
    if let Some(n) = own_stars() {
        let _ = writeln!(
            out,
            r#"<a class="stat" {TO_REPO} href="{REPO}"><span class="big">{}<span class="st" aria-hidden="true">★</span></span><span>stars on GitHub. <span class="add">Add yours →</span></span></a>"#,
            stars(n)
        );
    }
    out.push_str("</div></section>\n");
    out
}

/// What Rustyard does, beside the animation from the README. The still
/// picture stands in for it when the visitor asks for less motion.
/// How many of the most starred apps the store window picks from.
const POPULAR_POOL: usize = 24;
/// How many apps the store window shows.
const POPULAR_SHOWN: usize = 6;

/// Days since 1970-01-01 in UTC, so the store window changes once a day.
fn today() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400)
}

/// A few of the most starred all-Rust apps with a logo and a program they
/// replace, a different few each `day`, most starred first.
fn popular_picks(index: &Index, day: u64) -> Vec<&App> {
    let mut pool: Vec<&App> = index
        .apps
        .iter()
        .filter(|a| !a.partial_rust() && !replaces(index, a).is_empty())
        .collect();
    pool.sort_by_key(|a| (!tile(a).starts_with("<img"), std::cmp::Reverse(a.meta.stars)));
    pool.truncate(POPULAR_POOL);
    let mut seed = day;
    let shown = POPULAR_SHOWN.min(pool.len());
    for i in 0..shown {
        let j = i + (splitmix64(&mut seed) % (pool.len() - i) as u64) as usize;
        pool.swap(i, j);
    }
    pool.truncate(shown);
    pool.sort_by_key(|a| std::cmp::Reverse(a.meta.stars));
    pool
}

/// The next number from SplitMix64, a small seeded generator that gives
/// the same picks for the same day on every build.
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// The store window beside the front page's search: today's picks from the
/// most starred apps, each linking to its page.
fn popular(index: &Index, apps: usize, day: u64) -> String {
    let mut out = format!(
        r##"<section class="window rust-5" aria-labelledby="popular-title"><div class="window-head"><h2 id="popular-title">Popular picks today</h2><a href="#apps">See all {apps}</a></div><ul class="popular">"##
    );
    for app in popular_picks(index, day) {
        let old = replaces(index, app);
        let _ = write!(
            out,
            r#"<li><a href="/apps/{id}/">{tile}<strong>{name}</strong><span class="for">for {old}</span>{flags}</a></li>"#,
            flags = match flags(app) {
                f if f.is_empty() => f,
                f => format!(r#"<span class="flags">{}</span>"#, f.trim_start()),
            },
            id = esc(app.id()),
            tile = tile(app),
            name = esc(&app.manifest.name),
            old = esc(old.first().map_or("", String::as_str)),
        );
    }
    let _ = writeln!(
        out,
        r##"</ul><div class="window-foot"><p><strong>Oxidize your stack.</strong> Find a Rust alternative for every program you use.</p><a class="button" href="#app">Oxidize{}</a></div></section>"##,
        icon("arrow")
    );
    out
}

fn see_it(index: &Index) -> String {
    format!(
        r#"<section id="app" class="see shelf wrap" aria-labelledby="see-title">
<div><h2 id="see-title">Or let the app do the looking.</h2><p>It finds the programs on your computer that have a Rust alternative and installs them in one click. Free, and optional.</p>{install}</div>
<picture><source media="(prefers-reduced-motion: reduce)" srcset="{still}"><img src="{gif}" width="800" height="400" loading="lazy" decoding="async" alt="Containers labelled VS Code, grep and TeamViewer flip to Zed, ripgrep and RustDesk, then come together as the Rustyard logo."></picture>
</section>
"#,
        install = install_cta(index, &badges(index, index.apps.len())),
        still = asset("art/hero.png"),
        gif = asset("art/hero.gif"),
    )
}

fn home(index: &Index) -> String {
    // The app's order with nothing typed: all-Rust apps first, then by stars.
    let mut apps: Vec<&App> = index.apps.iter().collect();
    apps.sort_by(|a, b| {
        a.partial_rust()
            .cmp(&b.partial_rust())
            .then(b.meta.stars.cmp(&a.meta.stars))
            .then(a.manifest.name.cmp(&b.manifest.name))
    });
    let n = apps.len();
    let cats = categories(index);
    let mut body = format!(
        r##"<section class="hero" aria-labelledby="hero-title">
<div class="hero-in wrap">
<div class="pitch">
<h1 id="hero-title">There’s a <span class="rust"><img class="r" src="{rust_r}" width="106" height="106" alt="R">ust</span> alternative for that.</h1>
<p class="lede">The Rustyard store has {n} free apps written in Rust, for Windows, Mac and Linux.</p>
<form role="search" action="/" method="get" class="search">
<label class="sr" for="q">Search by the program you use</label>
{search}<input id="q" name="q" type="search" placeholder="Search a program you use, like VS Code" autocomplete="off" autofocus role="combobox" aria-autocomplete="list" aria-expanded="false" aria-controls="suggest"><kbd aria-hidden="true">/</kbd>
<ul id="suggest" class="suggest" role="listbox" aria-label="Matching apps" hidden></ul>
</form>
<p class="next"><a class="browse" href="#apps">Browse all {n} apps{arrow}</a><a class="app-link" href="#app"><img src="/favicon.png" width="18" height="18" alt="">Get the desktop app</a></p>
</div>
{popular}</div>
<img class="band" src="{band}" width="1596" height="252" alt="">
</section>
{stats}{see}{swaps}<section id="apps" class="catalog wrap" aria-labelledby="apps-title">
<h2 id="apps-title">The catalog,<br><span>filtered your way.</span></h2>
<p class="safe">{SAFETY}</p>
<div class="filters">
<div class="bar">
<form class="filter" role="search" action="/#apps" method="get"><label class="sr" for="filter">Search the catalog</label>{search}<input id="filter" name="q" type="search" placeholder="Search apps, or a program you use" autocomplete="off"></form>
<div class="chips os" role="group" aria-label="Works on"><button type="button" data-os="" aria-pressed="true">Any system</button><button type="button" data-os="windows" aria-pressed="false">Windows</button><button type="button" data-os="macos" aria-pressed="false">Mac</button><button type="button" data-os="linux" aria-pressed="false">Linux</button></div>
<label class="sort">Sort <select id="sort"><option value="">Best match</option><option value="stars">Most stars</option><option value="updated">Recently updated</option><option value="name">Name</option></select></label>
</div>
<div class="chips cats" role="group" aria-label="Category"><button type="button" data-category="" aria-pressed="true">All<span class="n">{n}</span></button>"##,
        rust_r = asset("art/rust-r.svg"),
        search = icon("search"),
        arrow = icon("arrow"),
        popular = popular(index, n, today()),
        band = asset("art/band.svg"),
        stats = stats(n),
        see = see_it(index),
        swaps = swaps(index),
    );
    for (c, count) in &cats {
        let _ = write!(
            body,
            r#"<button type="button" data-category="{0}" aria-pressed="false">{1}<span class="n">{count}</span></button>"#,
            esc(c),
            esc(&category_name(c))
        );
    }
    let _ = write!(
        body,
        r#"</div>
</div>
<p id="count" class="shown" aria-live="polite">{n} applications</p>
<div class="grid" id="grid">
"#
    );
    for a in apps {
        body.push_str(&card(index, a));
    }
    let _ = write!(
        body,
        r#"</div>
<p class="more-row"><button id="more" class="button big quiet" type="button" hidden>Show more</button></p>
<div id="none" class="empty" hidden><h3>Nothing found</h3><p>Try what the software does, like “search” or “terminal”, or <a {TO_REPO} href="{REPO}/issues/new">suggest an application</a>.</p></div>
</section>
{}{SEARCH_DATA}{}</script>
"#,
        star_history(),
        search_data(index)
    );
    // Who makes Rustyard, so search engines connect the names to it.
    let mut graph = vec![json!({
        "@type": "WebSite",
        "@id": format!("{SITE}/#website"),
        "name": "Rustyard",
        "url": format!("{SITE}/"),
        "publisher": { "@id": format!("{SITE}/#organization") },
    })];
    graph.extend(rustyard_ld(rustyard_version(index)));
    graph.extend(PEOPLE.iter().map(person_ld));
    body.push_str(&json_ld(graph));
    layout(
        "Rustyard: find and install Rust alternatives to the apps you use",
        "Free, open-source app store for apps written in Rust. Find Rust alternatives to VS Code, grep or Postman and install them on Windows, macOS and Linux.",
        "",
        &body,
    )
}

/// How closely an alternative matches, as in the app: a filled dot for
/// direct, a ring for partial, the name, and what it means.
fn relation_badge(r: Relation) -> String {
    let (class, meaning) = match r {
        Relation::Direct => ("direct", "same job, same way of working."),
        Relation::Partial => ("partial", "overlaps, but works differently."),
    };
    format!(
        r#"<span class="rel {class}"><span class="mark" aria-hidden="true"></span><strong>{}</strong>: {meaning}</span>"#,
        esc(r.label())
    )
}

/// The file to hand someone on `platform`: something that opens with a
/// double click if the project publishes it, else what Rustyard would pick.
fn download(app: &App, platform: Platform) -> Option<String> {
    let files = &app.meta.assets;
    let pick = |filter: Filter<'_>| match assets::resolve(files, platform, filter) {
        Resolution::Selected { asset, .. } => Some(asset.url.clone()),
        _ => None,
    };
    if let Some(o) = app.manifest.install.get(&platform.os) {
        return match o.source().ok()? {
            Source::Release(format) => pick(Filter {
                pattern: o.asset_pattern.as_deref(),
                arches: &o.arches,
                format,
                ..Filter::default()
            }),
            Source::Url(_) => o.url.clone(),
            Source::Package(_) => None,
        };
    }
    // `assets::prune` keeps what these queries pick in the index.
    assets::site_formats(platform.os)
        .iter()
        .find_map(|f| {
            pick(Filter {
                format: Some(*f),
                ..Filter::default()
            })
        })
        .or_else(|| pick(Filter::default()))
}

/// What the other computers of a system are called, for the small links.
fn system_name(p: Platform) -> &'static str {
    match (p.os, p.arch) {
        (Os::Windows, Arch::Aarch64) => "Windows on ARM",
        (Os::Windows, _) => "Windows",
        (Os::Macos, Arch::Aarch64) => "Mac",
        (Os::Macos, _) => "older Mac (Intel)",
        (Os::Linux, Arch::Aarch64) => "Linux on ARM",
        (Os::Linux, _) => "Linux",
    }
}

/// Download buttons. crates/site-web keeps the visitor's own as the one big button
/// and makes the rest small links; without it they are all buttons.
fn download_buttons(found: &[(Platform, String)]) -> String {
    let mut out = String::from("<div class=\"downloads\">\n");
    for (p, url) in found {
        let _ = writeln!(
            out,
            r#"<a class="button" data-os="{}" data-arch="{}" href="{}">Download for {}</a>"#,
            p.os.key(),
            if p.arch == Arch::Aarch64 { "arm" } else { "x86" },
            esc(url),
            system_name(*p)
        );
    }
    out.push_str("</div>\n");
    out
}

fn buttons(app: &App) -> String {
    let m = &app.manifest;
    let home = app
        .meta
        .homepage
        .as_deref()
        .filter(|h| h.starts_with("https://"))
        .unwrap_or(&m.repository);
    let visit = format!(r#"<a class="button" href="{}">Go to website</a>"#, esc(home));
    if m.kind != Kind::Application {
        return format!(
            "<div class=\"downloads\">{visit}</div>\n<p class=\"hint\">This is for programmers building their own apps.</p>\n"
        );
    }
    let found: Vec<(Platform, String)> = Platform::TARGETS
        .into_iter()
        .filter_map(|p| Some((p, download(app, p).filter(|u| u.starts_with("https://"))?)))
        .collect();
    if found.is_empty() {
        return format!("<div class=\"downloads\">{visit}</div>\n");
    }
    let mut out = download_buttons(&found);
    let _ = writeln!(
        out,
        r#"<p class="hint" id="unavailable" hidden>{} has no download for your computer.</p>"#,
        esc(&m.name)
    );
    if !m.gui {
        out.push_str("<p class=\"hint\">This one has no window. You use it by typing in a terminal.</p>\n");
    }
    out
}

/// A link to the repository, where the visitor stars it. Outside
/// `.downloads`, which crates/site-web empties down to one button.
fn star(app: &App) -> String {
    let count = match app.meta.stars {
        0 => String::new(),
        n => format!(" · {}", stars(n)),
    };
    format!(
        "<p class=\"star\"><a class=\"button quiet\" href=\"{}\" rel=\"noopener\">{}Star on GitHub{count}</a> <span>Like it? A star tells its developers it helped.</span></p>\n",
        esc(&app.manifest.repository),
        icon("star")
    )
}

fn star_rustyard(app: &App) -> String {
    if app.manifest.repository.trim_end_matches('/').eq_ignore_ascii_case(REPO) {
        return String::new();
    }
    let count = own_stars().map(|n| format!(" · {}", stars(n))).unwrap_or_default();
    format!(
        "<section class=\"panel star-us\"><h2>Found {} here?</h2><p>A star on GitHub helps more people find Rustyard.</p><p class=\"star\"><a class=\"button quiet\" {TO_REPO} href=\"{REPO}\">{}Star Rustyard{count}</a></p></section>\n",
        esc(&app.manifest.name),
        icon("star")
    )
}

/// Where to give money to the project, from its funding file: the first
/// link as a button, the others beside it. Empty when it lists none.
fn donate(app: &App) -> String {
    let mut links = app.funding();
    let Some(first) = links.next() else {
        return String::new();
    };
    let mut out = format!(
        "<section class=\"panel donate\"><h2>Support {}</h2><p>Donations go to the project, not to Rustyard.</p>\
         <p class=\"give\"><a class=\"button quiet\" href=\"{}\" rel=\"noopener\">{}Donate on {}</a></p>",
        esc(&app.manifest.name),
        esc(&first.url),
        icon("heart"),
        esc(&first.label)
    );
    let rest: Vec<String> = links
        .map(|l| format!(r#"<a href="{}" rel="noopener">{}</a>"#, esc(&l.url), esc(&l.label)))
        .collect();
    if !rest.is_empty() {
        let _ = write!(out, "<p class=\"more\">Also on {}</p>", rest.join(" · "));
    }
    out.push_str("</section>\n");
    out
}

enum Route {
    Download { plan: Box<Plan>, emulated: bool },
    Packages(Vec<(Manager, String)>),
    Nothing,
}

/// What the app installs on `host`: the same plan the app and CLI make, with
/// no package manager on the computer, so the file and its check are the ones
/// a visitor gets.
fn route(index: &Index, app: &App, host: &Host) -> Route {
    let os = host.platform.os;
    let m = &app.manifest;
    let packages = |only: Option<Manager>| -> Vec<(Manager, String)> {
        Manager::preference(os)
            .iter()
            .copied()
            .filter(|&mgr| only.is_none_or(|o| o == mgr))
            .filter(|mgr| app.supports(os) || !matches!(mgr, Manager::Cargo | Manager::CargoBinstall))
            .filter_map(|mgr| Some((mgr, m.package(mgr)?.to_string())))
            .collect()
    };
    let source = m.install.get(&os).and_then(|o| o.source().ok());
    if let Some(Source::Package(mgr)) = source {
        let only = packages(Some(mgr));
        return if only.is_empty() {
            Route::Nothing
        } else {
            Route::Packages(only)
        };
    }
    let fixed_url = matches!(source, Some(Source::Url(_)));
    // Without release data the planner would ask GitHub, which a build of the site never does.
    let known = fixed_url || (app.meta.latest_version.is_some() && !app.meta.assets.is_empty());
    let direct = Config {
        use_package_managers: false,
        install_with: None,
        ..Config::default()
    };
    if known
        && let Ok(plan) = install::plan(app, host, &direct, &index.blocked)
        && let Action::Download { file_name, .. } = &plan.action
    {
        let emulated = assets::classify(file_name)
            .arch
            .is_some_and(|a| a != host.platform.arch && host.platform.arch == Arch::Aarch64);
        return Route::Download {
            plan: Box::new(plan),
            emulated,
        };
    }
    let any = packages(None);
    if any.is_empty() {
        Route::Nothing
    } else {
        Route::Packages(any)
    }
}

fn download_file(route: &Route) -> Option<&str> {
    match route {
        Route::Download { plan, .. } => match &plan.action {
            Action::Download { file_name, .. } => Some(file_name),
            Action::Package { .. } => None,
        },
        _ => None,
    }
}

/// One route per computer, plus Linux with dpkg or rpm where that changes the file.
fn routes(index: &Index, app: &App) -> Vec<(String, Route)> {
    let mut out = Vec::new();
    for p in Platform::TARGETS {
        let base = route(index, app, &Host::with_managers(p, Vec::new()));
        let base_file = download_file(&base).map(str::to_string);
        out.push((computer_name(p).to_string(), base));
        if p.os != Os::Linux {
            continue;
        }
        for (dpkg, family) in [(true, "Debian, Ubuntu"), (false, "Fedora, openSUSE")] {
            let mut host = Host::with_managers(p, Vec::new());
            host.dpkg = dpkg;
            host.rpm = !dpkg;
            let r = route(index, app, &host);
            if download_file(&r).is_some_and(|f| Some(f) != base_file.as_deref()) {
                out.push((format!("{} ({family})", computer_name(p)), r));
            }
        }
    }
    out
}

/// The row label: which computer, said the way people know it.
fn computer_name(p: Platform) -> &'static str {
    match (p.os, p.arch) {
        (Os::Macos, Arch::Aarch64) => "Mac (Apple silicon)",
        (Os::Macos, _) => "Mac (Intel)",
        _ => system_name(p),
    }
}

/// Class, short name and what the check means, said once under the list.
fn verdict(v: Verification) -> (&'static str, &'static str, &'static str) {
    match v {
        Verification::PublisherChecksum => (
            "ok",
            "Publisher checksum",
            "The file must match the SHA-256 in a checksum file the project published with the release.",
        ),
        Verification::RegistryPin => (
            "ok",
            "Registry checksum",
            "The file must match the SHA-256 recorded in Rustyard's reviewed registry entry.",
        ),
        Verification::GithubDigest => (
            "digest",
            "GitHub upload digest",
            "The file must match the SHA-256 GitHub recorded when it was uploaded. \
             That shows it has not changed since, not who built it.",
        ),
        Verification::PackageManager => (
            "pm",
            "Package manager",
            "The package manager downloads and checks it, not Rustyard.",
        ),
        Verification::Unverified => (
            "none",
            "Not verified",
            "The project publishes no checksum. Rustyard says so and asks before installing.",
        ),
    }
}

/// Where each computer's download comes from and how Rustyard checks it,
/// so careful visitors can see it before they run anything.
fn sources(index: &Index, app: &App) -> String {
    let mut rows = String::new();
    let mut version = None;
    let mut used: Vec<Verification> = Vec::new();
    for (computer, route) in routes(index, app) {
        let mut notes = Vec::new();
        let (kind, what) = match &route {
            Route::Download { plan, emulated } => {
                let Action::Download { url, file_name, .. } = &plan.action else {
                    continue;
                };
                version.get_or_insert_with(|| plan.version.clone());
                let mut what = format!(
                    r#"<a href="{}" rel="noopener"><code>{}</code></a>"#,
                    esc(url),
                    esc(file_name)
                );
                let host = url
                    .strip_prefix("https://")
                    .and_then(|u| u.split('/').next())
                    .unwrap_or_default();
                if host != "github.com" {
                    let _ = write!(what, " from {}", esc(host));
                }
                if *emulated {
                    what.push_str(" (runs under emulation)");
                }
                if plan.verification == Verification::PublisherChecksum
                    && let Some(c) = assets::checksum_candidates(&app.meta.assets, file_name).first()
                {
                    notes.push(format!("Checked with <code>{}</code>.", esc(&c.name)));
                }
                let sha = plan.sha256().map(str::to_lowercase);
                if sha.is_some_and(|s| app.meta.attested.iter().any(|a| a.eq_ignore_ascii_case(&s))) {
                    notes.push(
                        "GitHub has a build attestation: built by GitHub Actions in the project's repository.".into(),
                    );
                }
                if let Some(sig) = assets::signature_for(&app.meta.assets, file_name) {
                    notes.push(format!(
                        "A signature is published (<code>{}</code>); Rustyard does not check signatures yet.",
                        esc(&sig.name)
                    ));
                }
                (Some(plan.verification), what)
            }
            Route::Packages(list) => {
                let named: Vec<String> = list
                    .iter()
                    .map(|(mgr, pkg)| format!("{} (<code>{}</code>)", esc(mgr.label()), esc(pkg)))
                    .collect();
                let what = match named.as_slice() {
                    [one] => format!("Installed with {one}."),
                    _ => format!(
                        "No direct download. Installed with the first of these on the computer: {}.",
                        named.join(", ")
                    ),
                };
                (Some(Verification::PackageManager), what)
            }
            Route::Nothing => (None, "No download for this computer.".to_string()),
        };
        let (tone, name) = match kind {
            Some(v) => {
                if !used.contains(&v) {
                    used.push(v);
                }
                let (tone, name, _) = verdict(v);
                (tone, name)
            }
            None => ("na", "None"),
        };
        let notes: String = notes.iter().map(|n| format!("<p>{n}</p>")).collect();
        let _ = writeln!(
            rows,
            "<li><div class=\"row\"><strong>{}</strong><span class=\"check {tone}\">{name}</span></div><p class=\"file\">{what}</p>{notes}</li>",
            esc(&computer)
        );
    }
    let release = version
        .map(|v| format!(" from release {}", esc(version::display(&v))))
        .unwrap_or_default();
    let key: String = [
        Verification::PublisherChecksum,
        Verification::RegistryPin,
        Verification::GithubDigest,
        Verification::PackageManager,
        Verification::Unverified,
    ]
    .into_iter()
    .filter(|v| used.contains(v))
    .map(|v| {
        let (tone, name, meaning) = verdict(v);
        format!("<div><dt><span class=\"check {tone}\">{name}</span></dt><dd>{meaning}</dd></div>")
    })
    .collect();
    format!(
        "<section class=\"block sources\" id=\"sources\"><h2>Where the download comes from</h2>\n\
         <p class=\"lead\">What Rustyard installs on each computer{release}, and how it checks the file first. \
         A file that fails its check is deleted and nothing is installed.</p>\n\
         <ul>\n{rows}</ul>\n<dl class=\"key\">{key}</dl>\n\
         <p class=\"more\"><a {TO_REPO} href=\"{REPO}/blob/main/docs/HOW-IT-WORKS.md#security\" rel=\"noopener\">How Rustyard checks downloads</a></p></section>\n"
    )
}

/// The badge snippet, for the people who make the app.
fn listed_on(app: &App) -> String {
    if app.manifest.repository.trim_end_matches('/').eq_ignore_ascii_case(REPO) {
        return String::new();
    }
    let name = esc(&app.manifest.name);
    let why = if app.manifest.kind == Kind::Application {
        format!("It tells your users they can install and update {name} with Rustyard, and links to this page.")
    } else {
        format!("It links to this page, where people find {name} next to the other Rust software listed here.")
    };
    format!(
        "<section class=\"panel listed\"><h2>Made {name}?</h2><p>Add this badge to its README. {why}</p><p><img src=\"{}\" width=\"116\" height=\"20\" alt=\"Listed on Rustyard\"></p><pre><code>{}</code></pre></section>\n",
        asset(BADGE),
        esc(&listed_markdown(app))
    )
}

fn listed_markdown(app: &App) -> String {
    format!("[![Listed on Rustyard]({SITE}/{BADGE})]({SITE}/apps/{}/)", app.id())
}

fn app_page(index: &Index, app: &App) -> String {
    let m = &app.manifest;
    let name = esc(&m.name);
    let category = m.category.as_deref().map(category_name);
    let mut steps: Vec<(&str, Option<&str>)> = vec![("Apps", Some("/#apps"))];
    let category_href = m.category.as_deref().map(|c| format!("/?category={c}#apps"));
    if let (Some(c), Some(h)) = (category.as_deref(), category_href.as_deref()) {
        steps.push((c, Some(h)));
    }
    steps.push((&m.name, None));
    let mut chips = Vec::new();
    if let Some(c) = &category {
        chips.push(format!(r#"<span class="chip">{}</span>"#, esc(c)));
    }
    if m.kind == Kind::Application {
        let on = systems(app);
        if !on.is_empty() {
            chips.push(format!(r#"<span class="chip">{}</span>"#, esc(&on.join(" · "))));
        }
    }
    chips.push(format!(r#"<span class="chip">{}</span>"#, star_count(app.meta.stars)));
    if let Some(d) = updated_at(app) {
        chips.push(format!(r#"<span class="chip">Updated {}</span>"#, time(d)));
    }
    let mut body = format!(
        r#"{}<div class="detail">
<div class="main">
<div class="title">{}<div><h1>{name}{}</h1><p>{}</p><div class="chips-row">{}</div></div></div>
"#,
        trail(&steps),
        tile(app),
        flags(app),
        esc(app.description()),
        chips.join("")
    );
    // Said before the download buttons, so it is read before installing.
    if let Some(note) = app.partial_rust_note() {
        let _ = writeln!(body, "<p class=\"callout part\">{}</p>", esc(&note));
    }
    if let Some(note) = app.new_project_note() {
        let _ = writeln!(
            body,
            "<p class=\"callout new\">{} Rustyard shows what is known about the file before it installs, \
             with a link to check it on <a href=\"https://www.virustotal.com\" rel=\"noopener\">VirusTotal</a>.</p>",
            esc(&note)
        );
    }
    body.push_str("<div class=\"get-app\">\n");
    body.push_str(&buttons(app));
    body.push_str(&star(app));
    body.push_str("</div>\n");
    let mut aside = String::from("<aside class=\"side\">\n<section class=\"panel\"><h2>App details</h2><dl>");
    let mut fact = |k: &str, v: String| {
        let _ = write!(aside, "<div><dt>{k}</dt><dd>{v}</dd></div>");
    };
    let link = |u: &str| {
        format!(
            r#"<a href="{0}" rel="noopener">{1}</a>"#,
            esc(u),
            esc(u.trim_start_matches("https://"))
        )
    };
    fact("Source code", link(&m.repository));
    if let Some(h) = app.meta.homepage.as_deref().filter(|h| h.starts_with("https://")) {
        fact("Website", link(h));
    }
    if let Some(v) = &app.meta.latest_version {
        fact("Latest version", esc(version::display(v)));
    }
    if let Some(l) = &app.meta.license {
        fact("License", esc(l));
    }
    fact("GitHub stars", stars(app.meta.stars));
    fact("Rust", format!("{}% of the code", app.meta.rust_percent));
    if let Some(d) = app.meta.released_at.as_deref().and_then(short_date) {
        fact("Released", d);
    }
    if let Some(d) = app.meta.pushed_at.as_deref() {
        fact(
            "Last activity",
            short_date(d).unwrap_or_else(|| esc(d.get(..10).unwrap_or(d))),
        );
    }
    if m.kind == Kind::Application {
        let systems: Vec<&str> = Os::ALL
            .iter()
            .filter(|o| app.supports(**o))
            .map(|o| o.label())
            .collect();
        fact("Works on", systems.join(", "));
        if let Some(tested) = app.tested_summary() {
            fact("Tested by Rustyard", esc(&tested));
        }
        let managers: Vec<&str> = m.managers().iter().map(|m| m.label()).collect();
        if !managers.is_empty() {
            fact("Package managers", managers.join(", "));
        }
    }
    aside.push_str("</dl></section>\n");
    aside.push_str(&donate(app));
    aside.push_str(&star_rustyard(app));
    aside.push_str("</aside>\n");
    if let Some(note) = app.unofficial_note() {
        let _ = writeln!(body, "<p class=\"callout warn\">{}</p>", esc(&note));
    }
    if app.meta.archived {
        body.push_str("<p class=\"callout warn\">This project is archived: its makers no longer work on it.</p>\n");
    }
    if !m.alternatives_to.is_empty() {
        body.push_str("<section class=\"block\"><h2>Replaces</h2>\n<ul class=\"replaces\">\n");
        for alt in &m.alternatives_to {
            let shown = esc(index.incumbent_name(alt.name()));
            let shown = match index.incumbent(alt.name()) {
                Some(i) => format!(r#"<a href="/alternatives/{}/">{shown}</a>"#, esc(&i.id)),
                None => shown,
            };
            let note = alt
                .notes_with_check()
                .map(|n| format!("<p>{}</p>", esc(&n)))
                .unwrap_or_default();
            let _ = writeln!(
                body,
                "<li><strong>{shown}</strong> {}{note}</li>",
                relation_badge(alt.relation())
            );
        }
        body.push_str("</ul></section>\n");
    }
    if m.kind == Kind::Application {
        body.push_str(&sources(index, app));
    }
    let qa = questions(index, app);
    body.push_str("<section class=\"block qa\">\n");
    for (q, a) in &qa {
        let _ = writeln!(body, "<h2>{}</h2>\n<p>{}</p>", esc(q), esc(a));
    }
    body.push_str("</section>\n");
    body.push_str(&listed_on(app));
    body.push_str("</div>\n");
    body.push_str(&aside);
    body.push_str("</div>\n");

    // Other answers to the same need, so nobody ends up on a dead end.
    let mut seen = BTreeSet::from([app.id()]);
    let mut similar = String::new();
    for alt in &m.alternatives_to {
        let Some(inc) = index.incumbent(alt.name()) else {
            continue;
        };
        for (other, ..) in index.alternatives_for(inc) {
            if seen.insert(other.id()) {
                similar.push_str(&card(index, other));
            }
        }
    }
    if !similar.is_empty() {
        let _ = write!(
            body,
            "<section class=\"shelf\">\n{}<div class=\"grid\">\n{similar}</div>\n</section>\n",
            shelf_head(
                "Similar apps",
                &format!("Other apps that replace what {} replaces.", m.name),
                None
            )
        );
    }
    if m.kind == Kind::Application {
        body.push_str(&get_panel());
    }

    let path = format!("apps/{}/", app.id());
    let mut facts = json!({
        "@type": if m.kind == Kind::Application { "SoftwareApplication" } else { "SoftwareSourceCode" },
        "name": m.name,
        "description": plain(app.description()),
        "url": format!("{SITE}/{path}"),
        "sameAs": [m.repository],
    });
    if m.kind == Kind::Application {
        facts["operatingSystem"] = json!(systems(app).join(", "));
        facts["applicationCategory"] = json!(m.category);
        if let Some(v) = &app.meta.latest_version {
            facts["softwareVersion"] = json!(version::display(v));
        }
    } else {
        facts["programmingLanguage"] = json!("Rust");
        facts["codeRepository"] = json!(m.repository);
    }
    if let Some(l) = license(app) {
        facts["license"] = json!(l);
    }
    let faq: Vec<Value> = qa
        .iter()
        .map(|(q, a)| json!({ "@type": "Question", "name": q, "acceptedAnswer": { "@type": "Answer", "text": a } }))
        .collect();
    body.push_str(&json_ld(vec![
        facts,
        json!({ "@type": "FAQPage", "mainEntity": faq }),
        breadcrumbs(&[("Rustyard", ""), (&m.name, &path)]),
    ]));

    // The closest match names the page: "Zed: VS Code alternative written in Rust".
    let best = m
        .alternatives_to
        .iter()
        .find(|a| a.relation() == Relation::Direct)
        .or(m.alternatives_to.first())
        .map(|a| index.incumbent_name(a.name()));
    let written = if app.partial_rust() {
        "partly written in Rust"
    } else {
        "written in Rust"
    };
    let title = match best {
        Some(old) => format!("{}: {old} alternative {written}", m.name),
        None => format!("{}: {written} · Rustyard", m.name),
    };
    let on = systems(app);
    let mut about = plain(app.description());
    if m.kind == Kind::Application && !on.is_empty() {
        let _ = write!(about, " Download {} for {}.", m.name, listed(&on));
    }
    layout(&title, &about, &path, &body)
}

/// `found` are written mainly in Rust; `partial` only partly, and are
/// listed apart, after them.
fn alternatives_page(
    inc: &Incumbent,
    found: &[(&App, Relation, Option<&str>)],
    partial: &[(&App, Relation, Option<&str>)],
) -> String {
    let old = &inc.name;
    let name = esc(old);
    let names: Vec<&str> = found.iter().map(|(a, ..)| a.manifest.name.as_str()).collect();
    let partial_names: Vec<&str> = partial.iter().map(|(a, ..)| a.manifest.name.as_str()).collect();
    let direct: Vec<&str> = found
        .iter()
        .filter(|(_, r, _)| *r == Relation::Direct)
        .map(|(a, ..)| a.manifest.name.as_str())
        .collect();
    // Answer first: people and search engines read the top.
    let mut intro = match direct.as_slice() {
        [] if names.is_empty() => format!(
            "No alternative to {old} written mainly in Rust is listed yet. {} {} partly written in Rust.",
            listed(&partial_names),
            if partial_names.len() == 1 { "is" } else { "are" }
        ),
        [] if names.len() == 1 => format!(
            "{} is an alternative to {old} written in Rust, but it does not do everything {old} does.",
            names[0]
        ),
        [] => format!(
            "{} are alternatives to {old} written in Rust. None of them does everything {old} does.",
            listed(&names)
        ),
        [one] => format!("{one} is an alternative to {old} written in Rust. It does the same job in a similar way."),
        many => format!(
            "{} are alternatives to {old} written in Rust. They do the same job in a similar way.",
            listed(many)
        ),
    };
    if !direct.is_empty() && direct.len() < names.len() {
        let partly: Vec<&str> = names.iter().copied().filter(|n| !direct.contains(n)).collect();
        let _ = write!(
            intro,
            " {} {} part of it.",
            listed(&partly),
            if partly.len() == 1 { "covers" } else { "cover" }
        );
    }
    if let Some((top, ..)) = found
        .iter()
        .max_by_key(|(a, ..)| a.meta.stars)
        .filter(|_| found.len() > 1)
    {
        let _ = write!(
            intro,
            " The most popular is {}, with {} stars on GitHub.",
            top.manifest.name,
            stars(top.meta.stars)
        );
    }
    let heading = if found.is_empty() {
        format!("{old} alternatives partly written in Rust")
    } else {
        format!("{old} alternatives written in Rust")
    };
    let mut body = format!(
        "{}<header class=\"page-head\"><h1>{}</h1>\n<p class=\"intro\">{}</p></header>\n",
        trail(&[("Alternatives", Some("/alternatives/")), (old, None)]),
        esc(&heading),
        esc(&intro)
    );
    let list = |body: &mut String, apps: &[(&App, Relation, Option<&str>)]| {
        body.push_str("<div class=\"alts\">\n");
        for (app, relation, note) in apps {
            body.push_str("<div class=\"alt\">");
            body.push_str(&card_replacing(
                app,
                std::slice::from_ref(old),
                *relation == Relation::Direct,
            ));
            let on = systems(app);
            let mut line = note.map(|n| format!(" {}", plain(n))).unwrap_or_default();
            if let Some(check) = app.alternative_to(inc).and_then(|a| a.checked_note()) {
                let _ = write!(line, " {check}");
            }
            if app.manifest.kind == Kind::Application && !on.is_empty() {
                let _ = write!(line, " For {}.", listed(&on));
            }
            if app.manifest.kind == Kind::Application && !app.manifest.gui {
                line.push_str(" Used in a terminal.");
            }
            let _ = writeln!(
                body,
                "<p class=\"note\">{}{}</p></div>",
                relation_badge(*relation),
                esc(&line)
            );
        }
        body.push_str("</div>\n");
    };
    if !found.is_empty() {
        list(&mut body, found);
    }
    if !partial.is_empty() {
        let _ = writeln!(
            body,
            "<h2>Partly written in Rust</h2>\n<p class=\"hint\">Rust is the second largest language in these. Rustyard lists them so you know they exist, but does not suggest them in place of {name}.</p>"
        );
        list(&mut body, partial);
    }
    if !inc.aliases.is_empty() {
        let _ = writeln!(
            body,
            "<p class=\"hint aka\">Also worth a look if you searched for: {}.</p>",
            esc(&inc.aliases.join(", "))
        );
    }
    body.push_str(&get_panel());
    let path = format!("alternatives/{}/", inc.id);
    let items: Vec<Value> = found
        .iter()
        .chain(partial)
        .enumerate()
        .map(|(i, (a, ..))| {
            json!({ "@type": "ListItem", "position": i + 1, "name": a.manifest.name, "url": format!("{SITE}/apps/{}/", a.id()) })
        })
        .collect();
    body.push_str(&json_ld(vec![
        json!({ "@type": "ItemList", "name": heading, "itemListElement": items }),
        breadcrumbs(&[("Rustyard", ""), ("Alternatives", "alternatives/"), (old, &path)]),
    ]));
    let title = match (found, partial_names.as_slice()) {
        ([], [one]) => format!("{old} alternative partly written in Rust: {one}"),
        ([], many) => format!("{} {old} alternatives partly written in Rust", many.len()),
        ([_], _) => format!("{old} alternative written in Rust: {}", names[0]),
        _ => format!("{} {old} alternatives written in Rust", found.len()),
    };
    layout(&title, &intro, &path, &body)
}

/// Every program with a Rust alternative, so each of those pages is one
/// click from anywhere.
fn alternatives_index(index: &Index) -> String {
    let mut rows: Vec<(&Incumbent, Vec<String>)> = index
        .incumbents
        .iter()
        .map(|i| {
            let found = index.alternatives_for(i);
            let names = found
                .iter()
                .map(|(a, ..)| {
                    if a.partial_rust() {
                        format!("{} (partly Rust)", a.manifest.name)
                    } else {
                        a.manifest.name.clone()
                    }
                })
                .collect();
            (i, names)
        })
        .filter(|(_, names): &(_, Vec<String>)| !names.is_empty())
        .collect();
    rows.sort_by_key(|(i, _)| i.name.to_lowercase());
    let letter = |name: &str| -> char {
        name.chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
            .map_or('#', |c| c.to_ascii_uppercase())
    };
    let letters: Vec<char> = rows
        .iter()
        .map(|(i, _)| letter(&i.name))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let jump: Vec<String> = letters
        .iter()
        .map(|l| {
            format!(
                r##"<a href="#letter-{}">{l}</a>"##,
                if *l == '#' { "0".into() } else { l.to_string() }
            )
        })
        .collect();
    let mut body = format!(
        "{}<header class=\"page-head\"><h1>Programs with a Rust alternative</h1>\n<p class=\"intro\">Find the program you use today. We list alternatives written in Rust for {} of them.</p></header>\n<nav class=\"jump\" aria-label=\"Jump to letter\">{}</nav>\n",
        trail(&[("Apps", Some("/#apps")), ("Alternatives", None)]),
        rows.len(),
        jump.join("")
    );
    let mut current = None;
    for (inc, names) in &rows {
        let l = letter(&inc.name);
        if current != Some(l) {
            if current.is_some() {
                body.push_str("</ul></section>\n");
            }
            let id = if l == '#' { "0".to_string() } else { l.to_string() };
            let _ = writeln!(
                body,
                "<section class=\"letter\" id=\"letter-{id}\"><h2>{l}</h2><ul class=\"programs\">"
            );
            current = Some(l);
        }
        let _ = writeln!(
            body,
            "<li><a href=\"/alternatives/{}/\"><strong>{}</strong><span>{}</span></a></li>",
            esc(&inc.id),
            esc(&inc.name),
            esc(&names.join(", "))
        );
    }
    if current.is_some() {
        body.push_str("</ul></section>\n");
    }
    layout(
        "Programs with an alternative written in Rust",
        "A list of well-known programs and the alternatives to them written in Rust, for Windows, Mac and Linux.",
        "alternatives/",
        &body,
    )
}

/// Rustyard's own file for each kind of computer, from its newest release
/// in the index, or the release page when a file is missing.
fn rustyard_downloads(index: &Index) -> Vec<(Platform, String)> {
    let releases = format!("{REPO}/releases/latest");
    let assets = index.rustyard.as_ref().map(|r| r.assets.as_slice()).unwrap_or_default();
    Platform::TARGETS
        .into_iter()
        // One Mac app fits both kinds.
        .filter(|p| p.os != Os::Macos || p.arch == Arch::Aarch64)
        .map(|p| {
            let url = self_update::own_download(assets, p).map_or(releases.clone(), |a| a.url.clone());
            (p, url)
        })
        .collect()
}

fn get_page(index: &Index) -> String {
    let releases = format!("{REPO}/releases/latest");
    let found = rustyard_downloads(index);
    let assets = index.rustyard.as_ref().map(|r| r.assets.as_slice()).unwrap_or_default();
    // The Windows button is the setup; the zip runs without installing.
    let portable: Vec<String> = Platform::TARGETS
        .into_iter()
        .filter_map(|p| {
            let a = self_update::own_portable_download(assets, p)?;
            Some(format!(r#"<a href="{}">{}</a>"#, esc(&a.url), system_name(p)))
        })
        .collect();
    let portable = if portable.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"hint center portable\" data-os=\"windows\">Or get the portable zip, which runs without installing: {}.</p>\n",
            portable.join(", ")
        )
    };
    let body = format!(
        r#"<section class="get-hero">
<img src="/logo.png" width="96" height="96" alt="">
<h1>Get Rustyard</h1>
<p class="lede">Finds, installs and updates every app on this site for you. Free and open source, for Windows, Mac and Linux.</p>
{}{portable}</section>
<ol class="steps">
<li data-os="windows"><strong>Windows:</strong> open the downloaded Rustyard setup. It installs Rustyard for your user without administrator rights, adds it to the Start menu and to Apps in Settings, then opens it. Or open PowerShell and run <code>{INSTALL_LINE}</code>. If Windows warns you, that is because we haven’t paid for a certificate yet: choose More info, then Run anyway.</li>
<li data-os="macos"><strong>Mac:</strong> open the downloaded file, then open <b>Rustyard</b>. If it is blocked, go to System Settings, Privacy &amp; Security and choose Open Anyway.</li>
<li data-os="linux"><strong>Linux:</strong> unpack the downloaded file and open <b>rustyard</b> inside it.</li>
</ol>
<div id="thanks" class="thanks" hidden>
<p><strong>Your download has started.</strong> Follow the step above to open it.</p>
<p>Like the idea? If you have a GitHub account, <a {TO_REPO} href="{REPO}">give Rustyard a star</a>.{}</p>
</div>
<section class="doc get-cli">
<h2>In a terminal</h2>
<p>The <code>rustyard</code> command without the window, for servers, containers and anyone who lives in a terminal. On macOS or Linux:</p>
<pre><code>curl -fsSL {SITE}/install.sh | sh</code></pre>
<p>It puts <code>rustyard</code> in <code>~/.local/bin</code>, checks the download against its published checksum, and adds the folder to your PATH. <a href="/install.sh">Read the script</a> before you run it, or <a {TO_REPO} href="{REPO}#install">install it with Homebrew</a>. The app above includes the same command.</p>
</section>
<p class="hint center"><a {TO_REPO} href="{}">All files and checksums</a></p>
<p class="hint center safe">{SAFETY}</p>
"#,
        download_buttons(&found),
        own_stars()
            .map(|n| format!(" {} people have so far.", stars(n)))
            .unwrap_or_default(),
        esc(&releases),
    );
    layout(
        "Download Rustyard for Windows, Mac and Linux",
        "Download Rustyard, the free, open-source app store for apps written in Rust, for Windows 10 and 11, macOS 11 or later and Linux, on x64 and ARM64.",
        "get/",
        &body,
    )
}

/// Every page as (path, HTML). Paths end in `/` and are empty for the front page.
fn pages(index: &Index, thanks: &[Contributor]) -> Vec<(String, String)> {
    let mut out = vec![
        (String::new(), home(index)),
        ("get/".into(), get_page(index)),
        ("alternatives/".into(), alternatives_index(index)),
        ("agents/".into(), agents_page(index)),
        ("about/".into(), about_page(index, thanks)),
    ];
    for app in &index.apps {
        out.push((format!("apps/{}/", app.id()), app_page(index, app)));
    }
    for inc in &index.incumbents {
        let (partial, found): (Vec<_>, Vec<_>) = index
            .alternatives_for(inc)
            .into_iter()
            .partition(|(a, ..)| a.partial_rust());
        if !found.is_empty() || !partial.is_empty() {
            out.push((
                format!("alternatives/{}/", inc.id),
                alternatives_page(inc, &found, &partial),
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustyard_core::manifest::Alternative;
    use rustyard_core::registry::bundled;
    use rustyard_core::search;

    #[test]
    fn api_files_cover_every_app_and_keep_the_index_intact() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let files: std::collections::BTreeMap<String, Vec<u8>> =
            api_files(&index, bundled().as_bytes()).unwrap().into_iter().collect();
        assert_eq!(files["api/v1/index.json"], bundled().as_bytes());
        for app in &index.apps {
            let id = app.id();
            assert!(id.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) && !id.starts_with('.'));
            let v: Value = serde_json::from_slice(&files[&format!("api/v1/apps/{id}.json")]).unwrap();
            assert_eq!(v["id"], id);
        }
        let apps: Value = serde_json::from_slice(&files["api/v1/apps.json"]).unwrap();
        assert_eq!(apps["schema"], 1);
        assert_eq!(apps["items"].as_array().unwrap().len(), index.apps.len());
        let spec: Value = serde_json::from_slice(&files["api/v1/openapi.json"]).unwrap();
        assert_eq!(spec["openapi"], "3.1.0");
    }

    #[test]
    fn stylesheets_are_addressed_by_their_contents() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let style = asset("style.css");
        assert!(style.starts_with("/style.css?v=") && style.len() == "/style.css?v=".len() + 10);
        let home = home(&index);
        assert!(home.contains(&format!("\"{style}\"")));
        assert!(!home.contains("\"/style.css\""), "style.css without a version");
        assert!(not_found().contains(&style));
    }

    #[test]
    fn a_dark_device_gets_the_dark_rules_until_the_visitor_picks_light() {
        let css = "/* a { } */ a { color: red; }\n:root[data-theme=\"dark\"] { --x: 1; }\n.b, :root[data-theme=\"dark\"] .c { d: \"}\"; }\n@media (x) { :root[data-theme=\"dark\"] .e { f: g; } }\n";
        let out = device_dark(css);
        let (kept, added) = out.split_at(css.len());
        assert_eq!(kept, css);
        assert_eq!(
            added,
            "\n@media (prefers-color-scheme: dark) {\n  :root:not([data-theme=\"light\"]) { --x: 1; }\n  :root:not([data-theme=\"light\"]) .c { d: \"}\"; }\n}\n"
        );
        let site = stylesheet();
        let picked = site.matches(PICKED_DARK).count();
        assert!(picked > 0, "the stylesheet has dark rules");
        assert_eq!(
            site.matches(DEVICE_DARK).count(),
            picked,
            "each dark rule once for the device"
        );
        assert!(site.contains(&format!(
            r#"{DEVICE_DARK} .yard {{ background-image: url("{}"); }}"#,
            asset("art/footer-night.svg")
        )));
    }

    const GLUE: &str = "async function __wbg_init(m) {}\nexport { initSync, __wbg_init as default };\n";

    #[test]
    fn each_page_loads_its_build_of_the_site_code_by_its_contents() {
        let dir = std::env::temp_dir().join(format!("rustyard-site-web-{}", std::process::id()));
        let (web, out) = (dir.join("web"), dir.join("out"));
        std::fs::create_dir_all(&web).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        for name in ["site", "home"] {
            std::fs::write(web.join(format!("{name}.js")), GLUE).unwrap();
            std::fs::write(web.join(format!("{name}_bg.wasm")), name).unwrap();
        }
        let tag = script(&web, &out, "home").unwrap();
        let served = std::fs::read_to_string(out.join("home.js")).unwrap();
        let wasm_at = versioned("home.wasm", b"home");
        assert!(
            served.ends_with(&format!("__wbg_init({{ module_or_path: \"{wasm_at}\" }});\n")),
            "{served}"
        );
        assert_eq!(std::fs::read(out.join("home.wasm")).unwrap(), b"home");
        let src = versioned("home.js", served.as_bytes());
        assert_eq!(tag, format!("<script type=\"module\" src=\"{src}\"></script>\n"));
        assert!(
            starting("export default init;", &wasm_at).is_err(),
            "a loader it cannot start"
        );

        let index = Index::parse(bundled().as_bytes()).unwrap();
        let plain = home(&index);
        assert!(plain.contains(SCRIPT_SLOT));
        assert!(
            !with_script(&plain, None).contains("<script type=\"module\""),
            "no script without the build"
        );
        assert!(with_script(&plain, Some(&tag)).contains(&tag));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn every_internal_link_has_a_page() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let pages = pages(&index, &[]);
        let paths: BTreeSet<&str> = pages.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(paths.len(), pages.len(), "two pages share a path");
        for (path, html) in &pages {
            for link in html.split("href=\"/").skip(1) {
                let link = link.split('"').next().unwrap().split(['#', '?']).next().unwrap();
                let known = paths.contains(link)
                    || ["style.css", "favicon.png"].contains(&link)
                    || FILES.iter().any(|(name, _)| *name == link);
                assert!(known, "{path} links to /{link}");
            }
        }
    }

    #[test]
    fn logos_are_served_from_the_site() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter().find(|a| a.meta.icon.is_some()).unwrap();
        let url = app.meta.icon.clone().unwrap();
        // Not fetched: the letter, never the remote file.
        assert!(tile(app).starts_with("<span class=\"tile\""));
        for (path, html) in pages(&index, &[]) {
            assert!(!html.contains(&url) && !html.contains("src=\"https:"), "{path}");
            assert!(html.contains("img-src 'self';"), "{path}");
        }
        let id = app.id().to_string();
        let app = index.apps.iter_mut().find(|a| a.id() == id).unwrap();
        app.meta.icon = Some("/icons/abc.png".into());
        assert!(tile(app).contains(r#"src="/icons/abc.png""#));
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut out = Vec::new();
        image::DynamicImage::new_rgba8(w, h)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn logos_are_shrunk_and_capped() {
        let small = |bytes: &[u8]| image::load_from_memory(&shrink_icon(bytes).unwrap()).unwrap();
        let big = small(&png(1254, 627));
        assert_eq!((big.width(), big.height()), (88, 44));
        let tiny = small(&png(32, 32));
        assert_eq!((tiny.width(), tiny.height()), (32, 32));
        assert!(shrink_icon(&png(ICON_MAX_SIDE + 1, 1)).is_none());
        assert!(shrink_icon(b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").is_none());
    }

    #[test]
    fn apps_have_a_download_and_no_commands() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.app("rustdesk").unwrap();
        for p in Platform::TARGETS {
            assert!(download(app, p).is_some(), "RustDesk for {p}");
        }
        for (path, mut html) in pages(&index, &[]) {
            if path.is_empty() {
                for os in Os::ALL {
                    if let Some(cmd) = install_command(os) {
                        html = html.replace(&esc(cmd), "");
                    }
                }
            }
            assert!(
                !html.contains("rustyard install") && !html.contains("brew install"),
                "{path}"
            );
            assert!(
                !path.starts_with("apps/") || html.contains("class=\"downloads\""),
                "{path}"
            );
        }
    }

    #[test]
    fn front_page_carries_the_search_data_and_the_popular_swaps() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let html = home(&index);
        let start = html
            .find(r#"<script type="application/json" id="search-data">"#)
            .unwrap();
        let json = &html[start..];
        let json = &json[json.find('>').unwrap() + 1..json.find("</script>").unwrap()];
        let data: Value = serde_json::from_str(json).unwrap();
        let ids: Vec<&str> = data["apps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["manifest"]["id"].as_str().unwrap())
            .collect();
        let want: Vec<&str> = index.apps.iter().map(|a| a.id()).collect();
        assert_eq!(ids, want, "the index's order, which search breaks ties with");
        let carried: Index = serde_json::from_str(json).expect("the search reads it as an index");
        for q in ["vscode", "grep", "replace grep", "terminal", "partly", ""] {
            let ids = |i: &Index| -> Vec<(String, i64)> {
                search::search(i, q, Some(Os::Linux))
                    .iter()
                    .map(|h| (h.app.id().to_string(), h.score))
                    .collect()
            };
            assert_eq!(ids(&carried), ids(&index), "{q}");
        }
        assert_eq!(data["incumbents"].as_array().unwrap().len(), index.incumbents.len());
        for app in &index.apps {
            assert!(
                html.contains(&format!(r#"data-id="{}""#, esc(app.id()))),
                "{}",
                app.id()
            );
        }
        assert!(html.contains(r#"<section id="swaps" class="shelf wrap">"#));
        let vscode = html
            .split(r#"<a class="swap" href="/alternatives/vscode/"><strong>VS Code</strong>"#)
            .nth(1)
            .expect("VS Code is the first program to find by");
        let row = vscode.split("</a>").next().unwrap();
        assert!(row.contains("Zed"), "{row}");
        assert_eq!(html.matches(r#"<a class="swap""#).count(), SWAP_ROWS);
    }

    #[test]
    fn the_front_page_has_the_yard_layout() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let html = home(&index);
        let n = index.apps.len();
        assert!(html.contains(&format!(
            r#"There’s a <span class="rust"><img class="r" src="{}" width="106" height="106" alt="R">ust</span> alternative for that.</h1>"#,
            asset("art/rust-r.svg")
        )));
        assert!(html.contains(&format!(r#"<img class="band" src="{}""#, asset("art/band.svg"))));
        assert!(html.contains(r#"<input class="sr" type="radio" name="system" id="get-macos" checked>"#));
        assert!(html.contains("<code>brew install --cask rustyardorg/tap/rustyard</code>"));
        assert!(html.contains("<code>nix profile install github:rustyardorg/rustyard</code>"));
        for os in ["macos", "windows", "linux"] {
            assert!(
                html.contains(&format!(r#"<p class="cmd {os}">"#)),
                "every system has a command, so switching never shifts the page"
            );
        }
        assert!(html.contains(&format!("<code>{}</code>", esc(INSTALL_LINE))));
        let version = format!("v{}", rustyard_version(&index));
        assert!(html.contains(&format!(
            r#"<p class="note macos">Free and open source · {version} · macOS 11 or later</p>"#
        )));
        assert!(html.contains(&format!(r#"<span class="v green">{version}</span>"#)));
        let hero = &html[html.find(r#"class="hero""#).unwrap()..html.find(r#"<img class="band""#).unwrap()];
        assert!(
            hero.contains(r#"<input id="q" name="q" type="search""#),
            "the hero is the store's search"
        );
        assert!(
            hero.contains(r#"role="combobox" aria-autocomplete="list" aria-expanded="false" aria-controls="suggest""#)
        );
        assert!(
            hero.contains(r#"<ul id="suggest" class="suggest" role="listbox""#),
            "matches drop down under the search"
        );
        assert!(hero.contains(&format!(r##"<a class="browse" href="#apps">Browse all {n} apps"##)));
        assert!(
            hero.contains(r##"<a class="app-link" href="#app">"##),
            "the app is offered, not pushed"
        );
        for gone in [r#"class="install""#, r#"class="badges""#, r#"class="safe""#] {
            assert!(!hero.contains(gone), "{gone}");
        }
        assert!(hero.contains("Popular picks today"));
        let window = hero.split(r#"<ul class="popular">"#).nth(1).unwrap();
        assert_eq!(window.matches("<li>").count(), POPULAR_SHOWN);
        assert!(window.contains(r##"<a class="button" href="#app">Oxidize"##));
        let app = &html[html.find(r#"<section id="app""#).unwrap()..html.find(r#"id="swaps""#).unwrap()];
        assert!(
            app.contains(r#"<fieldset class="install">"#),
            "the app's download is with the app"
        );
        let badges = app.find(r#"<ul class="badges""#).unwrap();
        assert!(
            app.find(r#"<p class="cmd "#).unwrap() < badges
                && badges < app.find(r#"<p class="note "#).unwrap()
                && badges < app.find("</fieldset>").unwrap(),
            "the badges sit between the install command and the version line"
        );
        assert!(html.contains(&format!(
            r#"<span class="big">{}</span><span>Rust apps you can install</span>"#,
            index.apps.len()
        )));
        assert!(!html.contains("programs with a Rust alternative"));
        assert!(html.contains(&format!(
            r#"srcset="{}"><img src="{}""#,
            asset("art/hero.png"),
            asset("art/hero.gif")
        )));
        assert!(html.contains(r#"loading="lazy" decoding="async" alt="Containers labelled"#));
        assert!(html.contains("<h2 id=\"apps-title\">The catalog,<br><span>filtered your way.</span></h2>"));
        let bar = &html[html.find(r#"<div class="bar">"#).unwrap()..html.find(r#"id="count""#).unwrap()];
        assert!(
            bar.contains(r#"<input id="filter" name="q" type="search""#),
            "the catalog has a search of its own"
        );
        assert!(
            !html.contains(r#"class="find""#),
            "the header is the same on every page, with no search"
        );
        assert!(
            html.contains(r#"<button id="more" class="button big quiet" type="button" hidden>Show more</button>"#),
            "the catalog shows a page of apps at a time"
        );
        for card in html.split(r#"<a class="card "#).skip(1) {
            assert!(card.starts_with("rust-"), "every card is shaded by its Rust share");
        }
        assert_eq!(
            [100, 95, 94, 85, 84, 70, 69, 50, 49, 0].map(rust_shade),
            [
                "rust-5", "rust-5", "rust-4", "rust-4", "rust-3", "rust-3", "rust-2", "rust-2", "rust-1", "rust-1"
            ]
        );
        let hero = html.find(r#"class="hero""#).unwrap();
        let stats = html.find(r#"class="stats shelf wrap""#).unwrap();
        let see = html.find(r#"class="see shelf wrap""#).unwrap();
        let swaps = html.find(r#"id="swaps""#).unwrap();
        let catalog = html.find(r#"id="apps""#).unwrap();
        assert!(hero < stats && stats < see && see < swaps && swaps < catalog);
        let below_hero = &html[html.find(r#"<img class="band""#).unwrap()..html.find(r#"<section id="apps""#).unwrap()];
        let sections: Vec<&str> = below_hero.split("<section ").skip(1).collect();
        assert_eq!(sections.len(), 3);
        for section in sections {
            let class = section.split("class=\"").nth(1).unwrap().split('"').next().unwrap();
            assert!(
                class.split(' ').any(|c| c == "shelf"),
                "crates/site-web hides only shelves while the visitor types: {class}"
            );
        }
        assert!(html.contains(&format!(r#"<p class="safe">{SAFETY}</p>"#)));
        for os in ["windows", "linux"] {
            assert!(
                html.contains(&format!(r#"<a class="button big {os}" href="/get/">"#)),
                "{os} has a build for each processor, so /get/ picks one"
            );
        }
    }

    #[test]
    fn the_store_window_picks_popular_apps_that_change_by_day() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let ids = |day| {
            popular_picks(&index, day)
                .iter()
                .map(|a| a.id().to_string())
                .collect::<Vec<_>>()
        };
        let mut pool: Vec<&App> = index
            .apps
            .iter()
            .filter(|a| !a.partial_rust() && !replaces(&index, a).is_empty())
            .collect();
        pool.sort_by_key(|a| (!tile(a).starts_with("<img"), std::cmp::Reverse(a.meta.stars)));
        let pool: Vec<String> = pool.iter().take(POPULAR_POOL).map(|a| a.id().to_string()).collect();
        let today = ids(20_440);
        assert_eq!(today, ids(20_440), "the same day gives the same picks");
        assert_eq!(today.len(), POPULAR_SHOWN);
        assert!(
            today.iter().all(|id| pool.contains(id)),
            "picks come from the most starred"
        );
        let mut unique = today.clone();
        unique.dedup();
        assert_eq!(unique.len(), POPULAR_SHOWN, "no app twice");
        assert!(
            (20_441..20_448).any(|day| ids(day) != today),
            "the picks change over a week"
        );
    }

    /// A card for an app with `percent` Rust that replaces one program.
    fn card_with(percent: u8, relation: Relation) -> String {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let mut app = index.apps.remove(0);
        app.meta.rust_percent = percent;
        app.manifest.alternatives_to = vec![Alternative::Detailed {
            name: "Some Program".into(),
            relation,
            notes: None,
            compared_on: None,
            checked: None,
        }];
        card(&index, &app)
    }

    #[test]
    fn a_cards_art_follows_its_rust_and_its_label_what_it_replaces() {
        const DIRECT: &str = "for <s>Some Program</s>.";
        const PARTIAL: &str = r#"for <s class="partial">Some Program</s>."#;
        for (percent, relation, art, label) in [
            (94, Relation::Direct, "rust-4", DIRECT),
            (99, Relation::Partial, "rust-5", PARTIAL),
            (99, Relation::Direct, "rust-5", DIRECT),
            (94, Relation::Partial, "rust-4", PARTIAL),
        ] {
            let html = card_with(percent, relation);
            let case = format!("{percent}% {relation:?}: {html}");
            assert!(html.starts_with(&format!(r#"<a class="card {art}""#)), "{case}");
            assert!(html.contains(&format!("<span>{percent}% Rust</span>")), "{case}");
            assert!(html.contains(label), "{case}");
        }
    }

    #[test]
    fn the_fit_badge_stands_beside_the_program_it_is_about() {
        let html = card_with(99, Relation::Partial);
        let part = |from: &str, to: &str| {
            let rest = html.split(from).nth(1).unwrap_or_else(|| panic!("{from}: {html}"));
            rest.split(to).next().unwrap().to_string()
        };
        let top = part(r#"<span class="card-top">"#, r#"<span class="what">"#);
        let line = part(r#"<span class="for">"#, r#"<span class="about">"#);
        let meta = part(r#"<span class="meta">"#, "</a>");
        assert!(
            line.contains(r#"</s>. <span class="fit direct""#) && line.contains(r#"<span class="fit partial""#),
            "{line}"
        );
        assert!(!top.contains("fit "), "{top}");
        assert!(!meta.contains("fit "), "{meta}");
    }

    #[test]
    fn an_alternatives_page_labels_a_card_for_its_own_program() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let pages = pages(&index, &[]);
        let card_on = |path: &str| {
            let (_, html) = pages.iter().find(|(p, _)| p == path).unwrap();
            let end = html.split(r#"data-id="wezterm""#).nth(1).expect("WezTerm is listed");
            end.split("</a>").next().unwrap().to_string()
        };
        assert!(card_on("alternatives/terminal/").contains("for <s>"));
        assert!(card_on("alternatives/tmux/").contains(r#"for <s class="partial">"#));
        assert!(
            card(&index, index.app("wezterm").unwrap()).contains(r#"for <s class="partial">"#),
            "partial overall, because it is for one of them"
        );
    }

    #[test]
    fn a_card_shows_a_tag_with_a_prefix_as_published() {
        assert_eq!(card_version("v1.2.3"), "v1.2.3");
        assert_eq!(card_version("1.2.3"), "v1.2.3");
        assert_eq!(card_version("rust-v0.179.0"), "rust-v0.179.0");
        assert_eq!(card_version("@biomejs/biome@2.6.11"), "@biomejs/biome@2.6.11");
        assert_eq!(card_version("cargo-nextest-0.9.154"), "cargo-nextest-0.9.154");
    }

    #[test]
    fn every_page_says_what_it_keeps_and_downloads_say_what_is_checked() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        for (path, html) in pages(&index, &[]) {
            assert!(html.contains(&format!(r#"<p class="quiet">{PRIVACY}</p>"#)), "{path}");
            assert!(html.contains(SCRIPT_SLOT), "{path} has a place for its script");
            assert!(html.contains(r#"<button class="theme-toggle" type="button""#), "{path}");
            assert!(
                html.contains(r#"<span class="n"><span class="st" aria-hidden="true">★</span>"#),
                "{path} shows a star in the header even without a count"
            );
            if path.is_empty() || path == "get/" {
                assert!(html.contains(SAFETY), "{path}");
            }
        }
    }

    #[test]
    fn fonts_and_pictures_are_served_from_the_site_by_their_contents() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let css = stylesheet();
        for url in css.split("url(\"").skip(1) {
            let url = url.split('"').next().unwrap();
            let name = url.trim_start_matches('/').split('?').next().unwrap();
            let (_, bytes) = FILES
                .iter()
                .find(|(n, _)| *n == name)
                .unwrap_or_else(|| panic!("{url}"));
            assert_eq!(url, versioned(name, bytes), "{name}");
        }
        for (path, html) in pages(&index, &[]) {
            assert!(html.contains("font-src 'self';"), "{path}");
            for font in ["fonts/Geist-Regular.woff2", "fonts/Geist-SemiBold.woff2"] {
                assert!(
                    html.contains(&format!(
                        r#"<link rel="preload" href="{}" as="font" type="font/woff2" crossorigin>"#,
                        asset(font)
                    )),
                    "{path} {font}"
                );
                assert!(css.contains(&asset(font)), "{font}");
            }
            for src in html.split(" src=\"/").skip(1) {
                let name = src.split(['"', '?']).next().unwrap();
                let served = FILES.iter().any(|(n, _)| *n == name)
                    || ["favicon.png", "logo.png"].contains(&name)
                    || name.starts_with("icons/")
                    || name.starts_with("avatars/");
                assert!(served, "{path} shows /{name}");
            }
        }
    }

    #[test]
    fn contributors_leave_out_the_team_and_bots() {
        let list = "byggmesterPRO\nMSKRE\nsemantic-release-bot\ndependabot[bot]\nDamienDrash\n\nerkamyaman\n<script>\ndamiendrash\n";
        assert_eq!(contributors(list), ["DamienDrash", "erkamyaman"]);
    }

    fn thanks() -> Vec<Contributor> {
        vec![
            Contributor {
                login: "Squirreljetpack".into(),
                avatar: Some(Picture {
                    path: "/avatars/0a1b2c3d4e5f6071.png".into(),
                    png: vec![1, 2, 3],
                }),
            },
            Contributor {
                login: "erkamyaman".into(),
                avatar: None,
            },
        ]
    }

    #[test]
    fn the_about_page_thanks_each_contributor_with_their_picture() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        assert!(!about_page(&index, &[]).contains("Thank you"));
        let about = about_page(&index, &thanks());
        assert!(about.contains(
            r#"<li><a referrerpolicy="origin" href="https://github.com/Squirreljetpack"><img class="avatar" src="/avatars/0a1b2c3d4e5f6071.png" width="40" height="40" alt="" loading="lazy"><span>Squirreljetpack</span></a></li>"#
        ));
        assert!(about.contains(
            r#"<li><a referrerpolicy="origin" href="https://github.com/erkamyaman"><span class="avatar" aria-hidden="true">E</span><span>erkamyaman</span></a></li>"#
        ));
    }

    #[test]
    fn contributor_files_carry_their_pictures_in_both_themes() {
        assert!(contributor_files(&[]).is_empty());
        let files = contributor_files(&thanks());
        let names: Vec<_> = files.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["contributors-light.svg", "contributors-dark.svg"]);
        for (_, svg) in &files {
            assert!(svg.starts_with(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="720" height="96" viewBox="0 0 720 96" role="img" aria-label="Rustyard's contributors: Squirreljetpack, erkamyaman">"#
            ));
            assert!(svg.contains(r#"href="data:image/png;base64,AQID""#));
            assert!(svg.contains(">Squirreljetp…</text>"));
            assert!(svg.contains(r#"text-anchor="middle">E</text>"#));
            assert!(!svg.replace("http://www.w3.org/2000/svg", "").contains("http"));
        }
        let nine = vec![thanks()[1].clone(); 9];
        assert!(contributor_files(&nine)[0].1.contains(r#"height="192""#));
    }

    #[test]
    fn every_page_credits_the_people_who_make_rustyard() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let names = credits::names();
        for (path, html) in pages(&index, &[]) {
            assert!(
                html.contains(&format!(r#"<meta name="author" content="{names}">"#)),
                "{path}"
            );
            assert!(
                html.contains(&format!(
                    r#"A team effort by <a href="/about/">{names}</a>. Not affiliated with the Rust Foundation."#
                )),
                "{path}"
            );
        }
        let about = about_page(&index, &[]);
        for p in &PEOPLE {
            assert!(about.contains(&format!("<h2>{}</h2>", p.name)), "{}", p.name);
            assert!(about.contains(&format!(r#"href="{}""#, p.github)), "{}", p.name);
            if let Some(l) = p.linkedin {
                assert!(about.contains(&format!(r#"href="{l}">LinkedIn</a>"#)), "{}", p.name);
                // In the structured data too, so search engines link the profiles.
                assert!(about.contains(&format!(r#""{l}""#)), "{}", p.name);
            }
        }
        let home = home(&index);
        for p in &PEOPLE {
            assert!(home.contains(&format!(r#""name":"{}""#, p.name)), "{}", p.name);
        }
        assert!(llms(&index).contains(&credits::summary()));
        assert!(!about.contains("most of"), "a team effort, not one author");
        assert!(about.contains(r#"<a href="https://wybe.me">Wybe Robotics</a>"#));
    }

    #[test]
    fn the_get_page_offers_the_windows_installer_the_site_serves() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let (name, script) = FILES.iter().find(|(n, _)| *n == "install.ps1").unwrap();
        assert_eq!(format!("{SITE}/{name}"), "https://rustyard.store/install.ps1");
        let script = std::str::from_utf8(script).unwrap();
        assert!(INSTALL_LINE.contains(&format!("{SITE}/{name}")));
        // Run through `irm | iex`: `exit` would close the user's window.
        assert!(script.contains(INSTALL_LINE) && script.contains("self install"));
        assert!(!script.lines().any(|l| l.trim_start().starts_with("exit")));
        let get = get_page(&index);
        assert!(get.contains(&format!("<code>{}</code>", esc(INSTALL_LINE))), "{get}");
        assert!(!get.contains("inside it. If Windows"), "the zip is not the main way");
        assert!(get.contains("More info") && get.contains("Run anyway"), "{get}");
    }

    #[test]
    fn the_get_page_downloads_the_windows_setup_and_offers_the_zip() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let base = "https://github.com/rustyardorg/rustyard/releases/download/v9.0.0/";
        let names = [
            "rustyard-v9.0.0-x86_64-pc-windows-msvc.zip",
            "rustyard-v9.0.0-x86_64-pc-windows-msvc-setup.exe",
            "rustyard-v9.0.0-x86_64-pc-windows-msvc-setup.exe.sha256",
        ];
        let assets = names
            .iter()
            .map(|n| assets::Asset {
                name: n.to_string(),
                url: format!("{base}{n}"),
                size: 1,
                digest: None,
            })
            .collect();
        index.rustyard = Some(self_update::Release {
            version: "v9.0.0".into(),
            assets,
        });
        let get = get_page(&index);
        let button = format!(r#"data-os="windows" data-arch="x86" href="{base}{}">"#, names[1]);
        assert!(get.contains(&button), "{get}");
        let zip = format!(r#"<a href="{base}{}">Windows</a>"#, names[0]);
        let portable = get
            .lines()
            .find(|l| l.contains("portable zip"))
            .expect("a portable link");
        assert!(
            portable.contains(r#"data-os="windows""#) && portable.contains(&zip),
            "{portable}"
        );
        // No Windows on ARM zip in this release: no link for it.
        assert!(!portable.contains("Windows on ARM"), "{portable}");
    }

    #[test]
    fn star_counts_read_like_the_app() {
        assert_eq!(stars(999), "999");
        assert_eq!(stars(136_000), "136k");
        assert_eq!(stars(136_400), "136.4k");
    }

    #[test]
    fn app_pages_link_to_starring_their_own_repository() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let pages = pages(&index, &[]);
        for app in &index.apps {
            let path = format!("apps/{}/", app.id());
            let (_, html) = pages.iter().find(|(p, _)| *p == path).expect(&path);
            let link = format!(
                r#"<p class="star"><a class="button quiet" href="{}""#,
                esc(&app.manifest.repository)
            );
            assert!(html.contains(&link), "{path}");
        }
        let (_, ripgrep) = pages.iter().find(|(p, _)| p == "apps/ripgrep/").unwrap();
        let count = stars(index.app("ripgrep").unwrap().meta.stars);
        assert!(ripgrep.contains(&format!("</svg>Star on GitHub · {count}</a>")));
    }

    #[test]
    fn pruned_assets_give_the_same_downloads() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        for app in &index.apps {
            let mut pruned = app.clone();
            assets::prune(&pruned.manifest, &mut pruned.meta.assets);
            for p in Platform::TARGETS {
                assert_eq!(download(&pruned, p), download(app, p), "{} on {p}", app.id());
            }
        }
    }

    #[test]
    fn app_pages_also_ask_for_a_star_for_rustyard() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let html = app_page(&index, index.app("ripgrep").unwrap());
        let ours = format!(r#"<p class="star"><a class="button quiet" {TO_REPO} href="{REPO}"><svg"#);
        assert!(html.contains(&ours));
        assert!(html.contains("</svg>Star Rustyard"));
        assert!(html.contains("Found ripgrep here?"));
    }

    #[test]
    fn app_pages_give_their_makers_a_badge_that_links_back() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let html = app_page(&index, index.app("ripgrep").unwrap());
        assert!(html.contains("Made ripgrep?"));
        let img = format!(
            r#"<img src="{}" width="116" height="20" alt="Listed on Rustyard">"#,
            asset(BADGE)
        );
        assert!(html.contains(&img));
        assert!(html.contains(
            "[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/ripgrep/)"
        ));
        let mut ours = index.app("ripgrep").unwrap().clone();
        for repository in [REPO.to_string(), format!("{REPO}/")] {
            ours.manifest.repository = repository;
            assert_eq!(listed_on(&ours), "");
        }
    }

    #[test]
    fn the_badge_promises_installs_only_for_apps_rustyard_installs() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let mut library = index.app("ripgrep").unwrap().clone();
        assert!(listed_on(&library).contains("install and update ripgrep"));
        library.manifest.kind = Kind::Library;
        let panel = listed_on(&library);
        assert!(panel.contains("Made ripgrep?"));
        assert!(!panel.contains("install"));
    }

    #[test]
    fn the_listed_badge_matches_the_size_pages_give_it() {
        let svg = std::str::from_utf8(LISTED_BADGE).unwrap();
        assert!(svg.starts_with(r#"<svg xmlns="http://www.w3.org/2000/svg" width="116" height="20""#));
        assert!(svg.contains("<title>Listed on Rustyard</title>"));
    }

    #[test]
    fn the_apps_badge_counts_every_app_for_shields() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let badge: Value = serde_json::from_str(&apps_badge(&index)).unwrap();
        assert_eq!(badge["schemaVersion"], 1);
        assert_eq!(badge["label"], "apps");
        assert_eq!(badge["message"], index.apps.len().to_string());
    }

    #[test]
    fn agents_page_invites_builders_and_app_makers() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let html = agents_page(&index);
        assert!(html.contains(r#"<h2 id="build">Build on Rustyard</h2>"#));
        assert!(html.contains(r#"<h2 id="badge">For app makers</h2>"#));
        assert!(llms(&index).contains("## For app makers"));
        assert!(html.contains(&format!(r#"<a href="{GLAMA_CONNECTOR}">"#)));
    }

    #[test]
    fn link_previews_show_the_wide_picture_the_site_serves() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        assert!(FILES.iter().any(|(n, _)| *n == "art/hero.png"));
        for (path, html) in pages(&index, &[]) {
            assert!(
                html.contains(r#"<meta property="og:image" content="https://rustyard.store/art/hero.png">"#),
                "{path}"
            );
            assert!(
                html.contains(r#"<meta name="twitter:card" content="summary_large_image">"#),
                "{path}"
            );
        }
    }

    #[test]
    fn links_to_the_repository_tell_github_only_the_site() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        for (path, html) in pages(&index, &[]) {
            assert!(
                html.contains(r#"<meta name="referrer" content="no-referrer">"#),
                "{path}"
            );
            let files = html.matches(&format!(r#"href="{REPO}/releases/download/"#)).count();
            let links = html.matches(&format!(r#"href="{REPO}"#)).count() - files;
            let told = html.matches(&format!(r#"{TO_REPO} href="{REPO}"#)).count();
            assert!(links > 0, "{path}");
            assert_eq!(links, told, "{path}");
        }
    }

    #[test]
    fn app_pages_name_package_managers() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "ripgrep").unwrap();
        app.manifest.packages = [("winget", "A.Rg"), ("homebrew", "rg-x"), ("homebrew-cask", "rg-y")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        let html = app_page(&index, index.app("ripgrep").unwrap());
        assert!(html.contains("<dt>Package managers</dt><dd>WinGet, Homebrew</dd>"));
        assert!(!html.contains("A.Rg") && !html.contains("rg-x"));
    }

    #[test]
    fn pages_answer_what_people_search_for() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "rustdesk").unwrap();
        app.manifest.description = Some("🖥 Remote </script> desktop".into());
        let pages = pages(&index, &[]);
        let page = |p: &str| &pages.iter().find(|(path, _)| path == p).unwrap().1;
        let rustdesk = page("apps/rustdesk/");
        assert!(rustdesk.contains("alternative written in Rust</title>"));
        assert!(rustdesk.contains("<h2>Can RustDesk replace TeamViewer?</h2>"));
        assert!(page("alternatives/teamviewer/").contains("<h1>TeamViewer alternatives written in Rust</h1>"));

        let mut titles = BTreeSet::new();
        for (path, html) in &pages {
            let title = html.split("<title>").nth(1).unwrap().split("</title>").next().unwrap();
            assert!(titles.insert(title), "{path} shares its title: {title}");
            if let Some(data) = html.split("application/ld+json\">").nth(1) {
                let data = data.split("</script>").next().unwrap();
                serde_json::from_str::<Value>(data).unwrap_or_else(|e| panic!("{path}: {e}"));
            }
        }
    }

    #[test]
    fn a_new_project_is_labelled_before_its_downloads() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "rustdesk").unwrap();
        app.meta.new_project = true;
        app.meta.stars = 12;
        app.meta.created_at = Some("2026-11-02T10:00:00Z".into());
        let pages = pages(&index, &[]);
        let rustdesk = &pages.iter().find(|(path, _)| path == "apps/rustdesk/").unwrap().1;
        assert!(rustdesk.contains("<span class=\"flag new\""), "{rustdesk}");
        let note = rustdesk
            .find("<p class=\"callout new\">New project: 12 stars, on GitHub since November 2026.")
            .unwrap();
        assert!(note < rustdesk.find("class=\"downloads\"").unwrap());
    }

    #[test]
    fn partial_rust_is_labelled_and_listed_apart() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "rustdesk").unwrap();
        app.meta.partial_rust = true;
        app.meta.rust_percent = 44;
        let pages = pages(&index, &[]);
        let page = |p: &str| &pages.iter().find(|(path, _)| path == p).unwrap().1;
        let rustdesk = page("apps/rustdesk/");
        assert!(
            rustdesk.contains("alternative partly written in Rust</title>"),
            "{rustdesk}"
        );
        // The label sits beside the name, and the note before the downloads.
        assert!(
            rustdesk.contains("<h1>RustDesk <span class=\"flag part\""),
            "{rustdesk}"
        );
        assert!(rustdesk.contains(">Partly Rust · 44%</span></h1>"));
        let note = rustdesk
            .find("<p class=\"callout part\">Partly written in Rust: Rust is 44% of the code")
            .unwrap();
        assert!(note < rustdesk.find("class=\"downloads\"").unwrap());
        let teamviewer = page("alternatives/teamviewer/");
        let (main, apart) = teamviewer.split_once("<h2>Partly written in Rust</h2>").unwrap();
        assert!(!main.contains("href=\"/apps/rustdesk/\""));
        assert!(apart.contains("href=\"/apps/rustdesk/\"") && apart.contains("Partly Rust · 44%</span>"));
        assert!(page("alternatives/").contains("RustDesk (partly Rust)"));
    }

    #[test]
    fn words() {
        assert_eq!(listed(&["a", "b", "c"]), "a, b and c");
        assert_eq!(listed(&["a"]), "a");
        assert_eq!(month("2026-04-06T19:24:18Z").as_deref(), Some("April 2026"));
        assert_eq!(month("soon"), None);
        assert_eq!(plain("✨ Fast  thing 🦀"), "Fast thing.");
    }

    fn section(html: &str) -> &str {
        let start = html
            .find("<section class=\"block sources\"")
            .expect("a sources section");
        let len = html[start..].find("</section>").unwrap();
        &html[start..start + len]
    }

    fn file(name: &str, digest: bool) -> assets::Asset {
        assets::Asset {
            name: name.into(),
            url: format!("https://github.com/o/r/releases/download/v1.0.0/{name}"),
            size: 1,
            digest: digest.then(|| format!("sha256:{}", "a".repeat(64))),
        }
    }

    #[test]
    fn app_pages_name_the_file_rustyard_installs_on_each_computer() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.app("rustdesk").unwrap();
        let html = app_page(&index, app);
        let sources = section(&html);
        assert!(sources.contains("<h2>Where the download comes from</h2>"));
        let direct = Config {
            use_package_managers: false,
            ..Config::default()
        };
        for p in Platform::TARGETS {
            let plan = install::plan(app, &Host::with_managers(p, Vec::new()), &direct, &[]).unwrap();
            let Action::Download { file_name, .. } = &plan.action else {
                panic!("RustDesk on {p} is a download");
            };
            let row = format!("<strong>{}</strong>", esc(computer_name(p)));
            assert!(sources.contains(&row), "{row}");
            assert!(sources.contains(&format!("<code>{}</code>", esc(file_name))), "{p}");
            assert!(
                sources.contains(verdict(plan.verification).2),
                "{p}: the key explains the check"
            );
        }
    }

    fn ripgrep_page(files: Vec<assets::Asset>) -> String {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "ripgrep").unwrap();
        app.manifest.install.clear();
        app.meta.latest_version = Some("v1.0.0".into());
        app.meta.attested = vec!["a".repeat(64)];
        app.meta.assets = files;
        section(&app_page(&index, index.app("ripgrep").unwrap())).to_string()
    }

    #[test]
    fn a_publisher_checksum_names_its_file_with_any_signature_and_attestation() {
        let sources = ripgrep_page(vec![
            file("rg-x86_64-pc-windows-msvc.zip", true),
            file("rg-x86_64-pc-windows-msvc.zip.sha256", false),
            file("rg-x86_64-pc-windows-msvc.zip.sig", false),
        ]);
        assert!(sources.contains("from release 1.0.0"), "{sources}");
        assert!(sources.contains(r#"<span class="check ok">Publisher checksum</span>"#));
        assert!(sources.contains("Checked with <code>rg-x86_64-pc-windows-msvc.zip.sha256</code>."));
        assert!(sources.contains("Rustyard does not check signatures yet"));
        assert!(sources.contains("GitHub has a build attestation"));
        assert!(
            sources.contains("(runs under emulation)"),
            "Windows on ARM gets the x86-64 zip"
        );
        assert!(sources.contains(verdict(Verification::PublisherChecksum).2));
    }

    #[test]
    fn the_key_explains_only_the_checks_on_the_page() {
        let sources = ripgrep_page(vec![
            file("rg-aarch64-apple-darwin.tar.gz", true),
            file("rg-x86_64-unknown-linux-gnu.tar.gz", false),
        ]);
        assert!(sources.contains(r#"<span class="check digest">GitHub upload digest</span>"#));
        assert!(sources.contains(r#"<span class="check none">Not verified</span>"#));
        assert!(sources.contains(verdict(Verification::GithubDigest).2));
        assert!(sources.contains(verdict(Verification::Unverified).2));
        assert!(!sources.contains("Publisher checksum") && !sources.contains("Registry checksum"));
    }

    #[test]
    fn linux_with_dpkg_or_rpm_gets_its_own_row_when_the_file_differs() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "ripgrep").unwrap();
        app.manifest.install.clear();
        app.meta.latest_version = Some("v1.0.0".into());
        app.manifest.packages.clear();
        app.meta.assets = vec![file("rg_1.0.0_amd64.deb", true)];
        let html = app_page(&index, index.app("ripgrep").unwrap());
        let sources = section(&html);
        assert!(sources.contains("<strong>Linux (Debian, Ubuntu)</strong>"), "{sources}");
        assert!(sources.contains("<code>rg_1.0.0_amd64.deb</code>"));
        assert!(
            !sources.contains("Fedora"),
            "no .rpm, so rpm hosts get what other Linux computers get"
        );
    }

    #[test]
    fn package_managers_and_missing_downloads_are_said_plainly() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "ripgrep").unwrap();
        app.manifest.install.clear();
        app.manifest.install.insert(
            Os::Macos,
            serde_json::from_value(json!({"type": "homebrew", "package": "rg-<x>"})).unwrap(),
        );
        app.meta.latest_version = Some("v1.0.0".into());
        app.meta.assets = vec![file("rg-x86_64-pc-windows-msvc.zip", true)];
        let html = app_page(&index, index.app("ripgrep").unwrap());
        let sources = section(&html);
        assert!(
            sources.contains("Installed with Homebrew (<code>rg-&lt;x&gt;</code>)."),
            "{sources}"
        );
        assert!(sources.contains(verdict(Verification::PackageManager).2));
        assert!(sources.contains("<strong>Linux on ARM</strong>"));
        assert!(!sources.contains("<script") && !sources.contains("rg-<x>"));
    }

    #[test]
    fn libraries_have_no_download_section() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let app = index.apps.iter_mut().find(|a| a.id() == "ripgrep").unwrap();
        app.manifest.kind = Kind::Library;
        let html = app_page(&index, index.app("ripgrep").unwrap());
        assert!(!html.contains("class=\"block sources\""));
    }

    #[test]
    fn app_pages_link_to_the_project_s_own_donation_pages() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        let id = index.apps[0].id().to_string();
        let page = |index: &Index| {
            pages(index, &[])
                .into_iter()
                .find(|(p, _)| *p == format!("apps/{id}/"))
                .unwrap()
                .1
        };
        index.apps[0].meta.funding.clear();
        assert!(!page(&index).contains("class=\"panel donate\""));

        index.apps[0].meta.funding =
            rustyard_core::funding::parse("github: maker\nliberapay: maker\ncustom: [\"https://paypal.me/maker\"]\n");
        index.apps[0].meta.funding.push(rustyard_core::funding::Link {
            label: "Sneaky".into(),
            url: "javascript:alert(1)".into(),
        });
        let html = page(&index);
        let name = esc(&index.apps[0].manifest.name);
        assert!(html.contains(&format!("<h2>Support {name}</h2>")), "{html}");
        assert!(html.contains("Donations go to the project, not to Rustyard."));
        assert!(html.contains(r#"<a class="button quiet" href="https://github.com/sponsors/maker" rel="noopener">"#));
        assert!(html.contains("</svg>Donate on GitHub Sponsors</a>"));
        assert!(html.contains(
            r#"Also on <a href="https://liberapay.com/maker" rel="noopener">Liberapay</a> · <a href="https://paypal.me/maker" rel="noopener">PayPal</a>"#
        ));
        assert!(!html.contains("Sneaky") && !html.contains("javascript:"));
        // Not on the catalogue cards.
        let (_, home) = pages(&index, &[]).into_iter().find(|(p, _)| p.is_empty()).unwrap();
        assert!(!home.contains("sponsors/maker"));
    }

    #[test]
    fn text_from_repositories_cannot_become_markup() {
        let mut index = Index::parse(bundled().as_bytes()).unwrap();
        index.apps[0].manifest.description = Some("<script>alert(1)</script> \"x' & y".into());
        index.apps[0].meta.homepage = Some("javascript:alert(1)".into());
        for (path, html) in pages(&index, &[]) {
            assert!(
                !html.contains("<script>alert") && !html.contains("javascript:"),
                "{path}"
            );
        }
        assert_eq!(esc("<a b=\"c'&\">"), "&lt;a b=&quot;c&#39;&amp;&quot;&gt;");
    }

    #[test]
    fn llms_txt_describes_rustyard_itself() {
        let index = Index::parse(bundled().as_bytes()).unwrap();
        let text = llms(&index);
        assert!(text.contains(&format!("Latest version: {}", rustyard_version(&index))));
        assert!(text.contains(REPLACES));
        for m in INSTALL {
            let line = text
                .lines()
                .find(|l| l.contains(m.how))
                .unwrap_or_else(|| panic!("{}", m.how));
            assert_eq!(line.contains("yet"), !m.ready, "{line}");
        }
    }

    #[test]
    fn readme_and_llms_agree_on_which_install_commands_work() {
        let readme = include_str!("../../../../README.md");
        for m in INSTALL.iter().filter(|m| m.how.starts_with('`')) {
            let line = readme
                .lines()
                .find(|l| l.starts_with('|') && l.replace("\\|", "|").contains(m.how))
                .unwrap_or_else(|| panic!("README's install table has no {}", m.how));
            assert_eq!(line.contains("yet"), !m.ready, "{line}");
        }
        assert!(readme.contains(REPLACES));
    }

    #[test]
    fn rustyard_structured_data_names_its_version_and_download() {
        let app = rustyard_ld("1.2.3")
            .into_iter()
            .find(|v| v["@type"] == "SoftwareApplication")
            .unwrap();
        assert_eq!(app["softwareVersion"], "1.2.3");
        assert_eq!(app["downloadUrl"], format!("{SITE}/get/"));
        assert!(app["description"].as_str().unwrap().contains(REPLACES));
    }

    #[test]
    fn github_times_round_trip_through_days() {
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2026-12-17T09:30:05Z"), Some(1_797_499_805));
        assert_eq!(
            unix_time("2024-02-29T12:00:00Z").map(|t| civil_from_days(t / 86_400)),
            Some((2024, 2, 29))
        );
        assert_eq!(unix_time("not a time"), None);
    }

    #[test]
    fn star_chart_counts_up_to_the_last_star() {
        assert_eq!(star_chart(&[], 0), "");
        let first = unix_time("2026-12-17T09:00:00Z").unwrap();
        let times: Vec<i64> = (0..329).map(|i| first + i * 300).collect();
        let html = star_chart(&times, first + 30 * 3600);
        assert!(html.contains(r#"src="/stars-light.svg?v="#) && html.contains(r#"src="/stars-dark.svg?v="#));
        assert!(html.contains("GitHub stars for Rustyard: 329 by Dec 18, 15:00"));
        assert!(html.contains("<title>329 stars by Dec 18, 15:00 UTC</title>"));
        assert_eq!(chart_scale(405), (150, 3));
        assert_eq!(chart_scale(329), (100, 4));
        assert_eq!(chart_scale(2), (1, 3));
        assert_eq!(chart_scale(12_000), (2500, 5));
    }

    #[test]
    fn star_chart_files_stand_alone_in_both_themes() {
        assert!(star_chart_files(&[], 0).is_empty());
        let first = unix_time("2026-12-17T09:00:00Z").unwrap();
        let files = star_chart_files(&[first, first + 60], first + 3600);
        let names: Vec<_> = files.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, ["stars-light.svg", "stars-dark.svg"]);
        for (_, svg) in &files {
            assert!(svg.starts_with(
                r#"<svg xmlns="http://www.w3.org/2000/svg" width="720" height="300" viewBox="0 0 720 300""#
            ));
            assert!(svg.contains(r#"<svg y="48" width="720" height="252" viewBox="0 0 1600 560">"#));
            assert!(svg.contains(">+2 in the last day</text>"));
            assert!(!svg.replace("http://www.w3.org/2000/svg", "").contains("http"));
            assert!(svg.trim_end().ends_with("</svg>"));
        }
        assert!(files[0].1.contains("#fffaf3") && files[1].1.contains("#1d191c"));
        assert_eq!(grouped(12_345), "12,345");
        assert_eq!(stencil_path("1,0", 0, 0, 2).1, 2 * (5 + 1 + 2 + 1 + 5));
        assert_eq!(files[0].1, star_chart_files(&[first, first + 60], first + 3600)[0].1);
    }
}
