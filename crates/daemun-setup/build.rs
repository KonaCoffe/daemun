//! A release build sets `DAEMUN_MSI` to the package to carry (docs/DESIGN.md §14.3); that
//! build also asks for administrator rights. Without it the screens run but cannot install.
//! Release builds carry the version information and icon, as in crates/daemun/build.rs.

use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo:rerun-if-env-changed=DAEMUN_MSI");
    let release = env::var("PROFILE").as_deref() == Ok("release");
    if release && env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let icon = "../../docs/brand/daemun.ico";
        println!("cargo:rerun-if-changed={icon}");
        winresource::WindowsResource::new()
            .set_icon(icon)
            .compile()
            .expect("embed the version information and icon");
    }
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("daemun.msi");
    let Some(msi) = env::var_os("DAEMUN_MSI").filter(|v| !v.is_empty()) else {
        fs::write(&out, b"").unwrap();
        return;
    };
    let msi = PathBuf::from(msi);
    println!("cargo:rerun-if-changed={}", msi.display());
    fs::copy(&msi, &out).expect("DAEMUN_MSI is not a readable file");
    if env::var_os("CARGO_CFG_WINDOWS").is_some() {
        use embed_manifest::{embed_manifest, manifest::ExecutionLevel, new_manifest};
        embed_manifest(
            new_manifest("Daemun.Setup")
                .requested_execution_level(ExecutionLevel::RequireAdministrator),
        )
        .expect("embed the manifest");
    }
}
