//! Embeds the Windows application manifest.
//!
//! Release builds (what ships) ask for elevation, so starting daemun.exe shows the UAC
//! prompt: the server and most commands need Administrator rights (firewall rule, data
//! folder, service, control pipe). Debug builds run as invoker so `cargo test` and
//! `cargo run` work from a normal terminal; set DAEMUN_REQUIRE_ADMIN=1 to test the prompt.

use embed_manifest::manifest::ExecutionLevel;
use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    println!("cargo:rerun-if-env-changed=DAEMUN_REQUIRE_ADMIN");
    if std::env::var_os("CARGO_CFG_WINDOWS").is_none() {
        return;
    }
    let release = std::env::var("PROFILE").as_deref() == Ok("release");
    let forced = std::env::var_os("DAEMUN_REQUIRE_ADMIN").is_some_and(|v| v == "1");
    let level = if release || forced {
        ExecutionLevel::RequireAdministrator
    } else {
        ExecutionLevel::AsInvoker
    };
    embed_manifest(new_manifest("Daemun").requested_execution_level(level))
        .expect("embedding the Windows manifest");
}
