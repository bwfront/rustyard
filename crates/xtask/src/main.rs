mod checksums;
mod e2e;
mod macos_app;
mod packages;
mod programs;
mod release_thanks;
mod set_version;
mod site_web;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "usage:
  cargo xtask set-version <version>   set the workspace version in Cargo.toml, Cargo.lock and server.json
  cargo xtask e2e <path-to-rustyard>  install, update and remove real applications
  cargo xtask packages <tag> <target> <rustyard> <out-dir>
                                      build the .deb and .rpm packages with nFPM
  cargo xtask macos-app <version> <aarch64-rustyard> <x86_64-rustyard> <out-dir>
                                      build, sign and zip the universal Rustyard.app
  cargo xtask site-web                build the website's browser code (Rust, as WebAssembly)
                                      into target/site-web, for rustyard-site
  cargo xtask release-thanks <range>  print release notes that thank the people outside the
                                      team whose merged pull requests are in a git range

e2e installs into your own folders unless RUSTYARD_HOME points elsewhere. With CI set
it also tests `replace`, which edits your shell profile, and on Windows `path --add`,
which edits your user PATH.

site-web needs the wasm32-unknown-unknown target. It installs the wasm-bindgen CLI
of the version Cargo.lock holds when that one is missing.

release-thanks asks GitHub with the gh CLI which pull request each commit came from, for
GITHUB_REPOSITORY or else rustyardorg/rustyard.

packages takes nfpm from PATH, or on Linux downloads the pinned version and checks it.

macos-app signs ad hoc unless MACOS_SIGN_IDENTITY names a Developer ID Application
identity (name or SHA-1 hash), looked up in MACOS_KEYCHAIN when that is set. With an
identity it also notarizes, using NOTARY_PROFILE (saved with `xcrun notarytool
store-credentials`) or an App Store Connect API key in NOTARY_KEY_PATH, NOTARY_KEY_ID
and NOTARY_ISSUER_ID; with neither the app is signed but not notarized.";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["set-version", version] => set_version::run(&workspace_root(), version),
        ["e2e", rustyard] => e2e::run(Path::new(rustyard)).map_err(|e| format!("FAILED: {e}")),
        ["packages", tag, target, rustyard, out] => {
            packages::run(&workspace_root(), tag, target, Path::new(rustyard), Path::new(out))
        }
        ["macos-app", version, arm, intel, out] => macos_app::run(
            &workspace_root(),
            version,
            Path::new(arm),
            Path::new(intel),
            Path::new(out),
        ),
        ["site-web"] => site_web::run(&workspace_root()),
        ["release-thanks", range] => release_thanks::run(range),
        _ => Err(USAGE.to_string()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
