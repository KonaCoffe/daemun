//! Embeds the version information and icon in release builds for Windows, as in
//! crates/daemun/build.rs.

use std::env;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let release = env::var("PROFILE").as_deref() == Ok("release");
    if release && env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let icon = "../../docs/brand/daemun.ico";
        println!("cargo:rerun-if-changed={icon}");
        winresource::WindowsResource::new()
            .set_icon(icon)
            .compile()
            .expect("embed the version information and icon");
    }
}
