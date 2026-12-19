# Contributing

Rustyard grows through the people who add apps to it. Thank you for helping.

| I want to | Go to |
| --- | --- |
| Add an app | [Add an app](#add-an-app) |
| Suggest an app without writing a file | [Open an app suggestion](https://github.com/rustyardorg/rustyard/issues/new?template=app-suggestion.yml) |
| Look up a manifest field | [Manifest reference](#manifest-reference) |
| Change Rustyard's code | [Work on Rustyard](#work-on-rustyard) |
| Pull a bad release (maintainers) | [Maintainers](#maintainers) |

## Add an app

Any open-source app where Rust is the main language, or the second largest, can be listed. Yours or one you like.

1. **Create `registry/apps/<id>.toml`.** The file name is the app's id: lowercase letters, digits, `-`, `_` or `.`.

   ```toml
   name = "ripgrep"
   repository = "https://github.com/BurntSushi/ripgrep"
   alternatives_to = ["grep", "ag", "ack"]
   category = "terminal"
   ```

   That is all most apps need. Description, license, stars, releases and download files come from GitHub.

2. **Open a pull request.** CI [checks the app](#how-a-new-app-is-checked) and comments with what Rustyard installs on each platform and what each check found. Read it: that is what people will get.

When every check passes and CI is green, the pull request merges on its own. When a check cannot decide, a maintainer looks. Once merged, the app is on [rustyard.store](https://rustyard.store) and in the app, with a **★ Star on GitHub** button on its page. The page also has a **Listed on Rustyard** badge to copy into the app's README.

If the repository has a [funding file](https://docs.github.com/en/repositories/managing-your-repositorys-settings-and-features/customizing-your-repository/displaying-a-sponsor-button-in-your-repository) (`.github/FUNDING.yml`, `FUNDING.yml` or `docs/FUNDING.yml`, else the one in the owner's `.github` repository), the app's page also gets a **Support** box linking to those pages. The money goes straight to the project; Rustyard never handles it. The links come only from that file, which the project's makers control, so a manifest cannot add or change them. Custom links must be https.

To run CI's check yourself first:

```
GITHUB_TOKEN=... cargo run -p rustyard-core --bin rustyard-registry -- check registry <id>
```

### What CI rejects

- Unknown fields. A manifest is data only, with no way to run scripts or commands.
- A repository with no license. A license GitHub does not recognise is checked by the reviewer.
- Rust under 30% of the code, or not the largest or second-largest language.
- An app that is already listed, under the same repository or a name that differs only in case.
- More than one release file that could match a platform. Fix it with an [`asset_pattern`](#platform-overrides).
- No way to install it on any platform.

### New projects

A repository is **established** when it has 1,000+ stars, or 100+ stars and is at least 6 months old. Every other app is a **New project**:

- CI scans its files on VirusTotal when it is submitted, so you don't have to. We don't list a file Microsoft Defender flags, even as a likely false positive, until it is cleared or signed. Later releases are not scanned.
- Each later release is compared with the one before: if its files were made less verifiably (a person uploaded them where GitHub Actions did before, or GitHub stopped attesting them), Rustyard keeps offering the previous release until a maintainer accepts it.
- Rustyard labels it New project. Before installing, it shows people its stars, age, publisher, when the release came out if that was this week, and a link to the file on VirusTotal.
- The label goes away once the repository is established.

Tip: attest your release files with [`actions/attest-build-provenance`](https://github.com/actions/attest-build-provenance). Rustyard then tells people the file was built by GitHub Actions in your repository, and the provenance check passes for it.

### How a new app is checked

A pull request that adds an app, or points one at another repository, gets these checks. Each one passes (✅), waits (⏳), needs a maintainer (👀) or fails (❌).

| Check | What it looks at | Passes when |
| --- | --- | --- |
| Provenance | Where each release file came from | GitHub attests the build, or GitHub Actions uploaded the file from a tag on the default branch |
| Publisher | The account that owns the repository (new projects) | The account is at least 90 days old and has a track record: 10+ followers, or another repository of its own (not a fork) at least 90 days old |
| VirusTotal | Each file (new projects) | No engine flags it |
| Dependencies | `cargo-deny` on the source at the release tag | No known vulnerability or yanked crate, and every crate is from crates.io |
| Red flags | Fixed rules over the source: credential stores named in code that sends data out, request catchers (webhook.site and the like), build scripts or macros that reach the network or start a shell, scripts that run what they decode, long base64 or hex blobs | None of them matches |
| Build match | The crate paths compiled into each downloaded program, read without running it | Every crate is in the source's `Cargo.lock`, so the programs were built from what the other checks read |
| Source review | Once every check above passes, Claude reads the source at the release tag: build scripts, macros, install scripts, release workflows and code that uses the network, other programs or files | Nothing needs a maintainer |
| Sandbox run | The Linux x86-64 programs, run with `--help`, `--version` and no arguments, with no network and fake credentials (SSH keys, cloud and browser logins, wallets) in the home folder | No network, no other programs, no startup files, and the fake credentials stay untouched |

The checks read the source and download the files; none of them builds your code, and only the sandbox runs it. A pull request that only adds apps and passes every check merges once CI passes. One that changes a listed app always waits for a maintainer.

### Releases

Rustyard offers your latest stable release, the one GitHub marks as Latest, within a day of publishing it. Pre-releases and drafts are never offered.

## Manifest reference

### Optional fields

```toml
id = "jj"                    # when it should differ from the file name
description = "..."          # replaces the GitHub description
icon = "https://raw.githubusercontent.com/<owner>/<repo>/HEAD/logo.png"
                             # square PNG or JPEG; only personal repos need it,
                             # organisations get their avatar automatically
binaries = ["rg"]            # programs to put on PATH (detected when left out)
gui = true                   # a windowed app
kind = "application"         # or "library" / "framework": searchable, never installed
unofficial = "Instagram"     # an unofficial client of this service
keywords = ["slides", "pptx"]  # up to 12 words people search for that the name
                             # and description don't contain

[packages]                   # package names, for people who use a package manager
homebrew = "ripgrep"
homebrew-cask = "zed"
winget = "BurntSushi.ripgrep.MSVC"
scoop = "ripgrep"
flatpak = "org.wezfurlong.wezterm"
apt = "ripgrep"
dnf = "ripgrep"
pacman = "ripgrep"
cargo = "ripgrep"            # crate name; without it, Cargo is never used
cargo-binstall = "ripgrep"
```

List a package only after finding it in that manager's own source (winget-pkgs, formulae.brew.sh, Flathub, crates.io and so on) and checking that it points to the app's repository. The same name is not enough: `rage` on Arch Linux is a video player, not the encryption tool.

### Alternatives

`alternatives_to` names programs from [`registry/incumbents.toml`](registry/incumbents.toml). Add a program there if it is missing, with the command names (and for windowed programs the app menu names) that show it is installed. Give it a `maker` when the company's name isn't part of the program's (`maker = "JetBrains"` for IntelliJ IDEA), so searching for the company finds what replaces it.

A plain name means a full replacement. When it replaces only part of a program, mark it `partial` and fill in the same three things every time, so "partial" means the same on every app:

```toml
alternatives_to = [
  "httpie",
  { name = "curl", relation = "partial",
    notes = "Covers HTTP requests. Missing: FTP, SMTP and the other protocols curl speaks. Keep curl if you script those.",
    compared_on = "linux",
    checked = "2026-12-18" },
]
```

| Field | What to write |
| --- | --- |
| `notes` | What is missing compared with the program it replaces, and when people should keep that program. |
| `compared_on` | The system you compared them on: `windows`, `macos` or `linux`. |
| `checked` | The day you last checked the comparison, as `YYYY-MM-DD`. Update it when you check again. |

CI requires all three on every partial alternative a pull request adds or changes. Older entries without them are left as they are until someone edits them. Rustyard shows "Compared on Linux, checked 2026-12-18." after the notes.

Be honest. Don't claim an app is better because it is written in Rust, and say when people should keep what they have.

An unofficial client of someone else's service must set `unofficial` to the service's name. Rustyard labels it and says it is not made or approved by that service. Say in its notes what users risk, such as their account being restricted.

### Partly Rust

When Rust is the second-largest language, the app is labelled **Partly Rust** with its share of Rust. Oxidize names it but never suggests it as a replacement. The registry reads this from GitHub; a manifest can't set it.

### Platform overrides

For apps whose release files Rustyard can't match on its own, add `[install.windows]`, `[install.macos]` or `[install.linux]`:

| `type` | Means |
|---|---|
| `github-release` | Pick from the latest release; narrow it with `asset_pattern` |
| `zip`, `tar.gz`, `tar.xz`, `binary`, `appimage`, `dmg`, `pkg`, `msi`, `exe`, `deb`, `rpm` | The same, but the file must be this format (`exe` is a setup program) |
| `url`, or a format above with `url` | Download a fixed HTTPS URL; add `sha256` to pin it |
| `homebrew`, `homebrew-cask`, `winget`, `scoop`, `flatpak`, `apt`, `dnf`, `pacman`, `cargo`, `cargo-binstall` | Use that package manager, with `package` |

```toml
[install.windows]
type = "binary"
asset_pattern = "Alacritty-*-portable.exe"   # wildcards * and ?, any case
arches = ["x86_64"]                          # when the file names don't say

[install.macos]
type = "homebrew"
package = "gitui"
```

Without `arches`, a pattern counts for every CPU of that system, which is right for universal macOS builds.

## Work on Rustyard

```
cargo build --release                                     # app and CLI
cargo build --release -p rustyard --no-default-features   # CLI only
cargo fmt --all
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Linux needs `libxkbcommon-dev` and `libwayland-dev` to build the app. CI runs the checks on Windows, macOS and Linux.

- **Keep it small.** A new dependency, module or abstraction needs a reason a reviewer can check. Say it in the pull request.
- **No AI decides installs.** Discovery and installation follow fixed rules.
- **Adding an app never needs Rust code.** Teach the file matcher a general naming rule instead, with a test in `crates/core/src/assets.rs`.
- **Be honest in the UI.** If Rustyard can't verify, automate or undo something, it says so.
- **Don't break the API.** The JSON in `crates/core/src/api.rs` only gains fields. Update `site/openapi.json` in the same change.

Crates, dependencies, the macOS app bundle and signing: [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md). How it all fits together: [docs/HOW-IT-WORKS.md](docs/HOW-IT-WORKS.md).

### Pull request titles

Pull requests are squash-merged, and the title decides the release:

| Title | Release |
| --- | --- |
| `feat: …` | minor (0.3.5 → 0.4.0) |
| `fix: …`, `perf: …`, `feat(registry): …` | patch (0.3.5 → 0.3.6) |
| `docs:`, `ci:`, `chore:`, `refactor:`, `test:`, the `site` scope | none |
| `BREAKING CHANGE:` in the body | major |

Releases are automatic: the version, tag, signed binaries and every package channel ([packaging/README.md](packaging/README.md)). Don't change the version by hand.

## Maintainers

A pull request that only adds apps merges itself once every [New app check](#how-a-new-app-is-checked) and CI pass. To stop that, add the `hold` label. A check that waits runs again on its own (the New app recheck workflow, hourly). The source review needs the `ANTHROPIC_API_KEY` secret and VirusTotal the `VIRUSTOTAL_API_KEY` secret; without them those checks ask for a maintainer. The source review runs at most 5 times a day for one contributor without write access and 100 times a day in all; past that it asks for a maintainer, and a maintainer's re-run is not counted.

[`registry/security.toml`](registry/security.toml) pulls releases and accepts upstream changes. A merge publishes a new index within minutes.

```toml
[[block]]                    # never offer this
app = "example"
versions = ["v1.4.0"]        # leave out versions and sha256 to pull the whole app
sha256 = ["<64 hex digits>"] # optional: one exact file, if it was swapped
reason = "v1.4.0 was uploaded from a compromised account."   # shown to people who have it
date = "2026-12-17"

[[accept]]                   # a repository move or re-creation you have checked
app = "example"
repo_id = 123456789          # and/or owner_id, or version, from the alert issue
```

When an app's repository is re-created, changes owner, has a release file replaced, or a new project's release was made less verifiably than the one before, the registry keeps offering the previous release and opens a `Registry alert: <id>` issue. Check what changed, add an `[[accept]]` or a `[[block]]`, and close the issue.
