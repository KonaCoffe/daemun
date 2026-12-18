//! Picks what rust-embed puts in the binary: `web/dist` when the SPA was built, otherwise a
//! one-page placeholder that says how to build it. Release builds refuse the placeholder
//! unless DAEMUN_ALLOW_NO_WEB=1, so a shipped exe always carries the console.

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let dist = manifest.join("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!(
        "cargo:rerun-if-changed={}",
        dist.join("index.html").display()
    );
    println!("cargo:rerun-if-env-changed=DAEMUN_ALLOW_NO_WEB");

    let folder = if dist.join("index.html").is_file() {
        dist
    } else {
        let release = std::env::var("PROFILE").as_deref() == Ok("release");
        let allowed = std::env::var("DAEMUN_ALLOW_NO_WEB").as_deref() == Ok("1");
        if release && !allowed {
            panic!(
                "web/dist is missing: run `npm ci && npm run build` in web/ before \
                 `cargo build --release` (or set DAEMUN_ALLOW_NO_WEB=1 to ship without the console)"
            );
        }
        println!(
            "cargo:warning=web/dist is missing; embedding a placeholder page. \
             Run `npm ci && npm run build` in web/ for the real console."
        );
        manifest.join("placeholder")
    };
    let folder = folder.canonicalize().unwrap_or(folder);
    let folder = folder
        .to_string_lossy()
        .trim_start_matches(r"\\?\")
        .replace('\\', "/");
    println!("cargo:rustc-env=DAEMUN_WEB_DIST={folder}");
}
