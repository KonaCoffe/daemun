//! Control pipe client (docs/DESIGN.md §11).

use anyhow::bail;
use daemun_core::api::FirewallState;
use daemun_core::ipc::{Request, Response};

/// The running server's control address, from the data folder this CLI was given.
static ADDRESS: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Called once by `main` with the data folder, before any request.
pub fn set_data_dir(dir: &std::path::Path) {
    let _ = ADDRESS.set(daemun_core::ipc::control_address(dir));
}

/// Sends one request to the running server. `Ok(None)` means no server is running.
pub fn call(req: Request) -> anyhow::Result<Option<Response>> {
    let address = ADDRESS.get().cloned().unwrap_or_else(|| {
        daemun_core::ipc::control_address(daemun_core::config::DataDir::system_default().path())
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(daemun_server::control::call(&address, &req))
}

/// Like `call`, but a server-side error becomes this command's error.
pub fn call_ok(req: Request) -> anyhow::Result<Option<Response>> {
    match call(req)? {
        Some(Response::Error(e)) => bail!("{e}"),
        other => Ok(other),
    }
}

pub fn status() -> anyhow::Result<()> {
    let Some(Response::Status(s)) = call_ok(Request::Status)? else {
        bail!("no Daemun server is running");
    };
    let gate = if s.gate_open {
        "open"
    } else {
        "closed (no new connections)"
    };
    let firewall = match &s.firewall {
        FirewallState::Unmanaged => "not managed".to_string(),
        FirewallState::InSync { rule } => format!("in sync ({rule})"),
        FirewallState::OutOfSync { reason } => format!("OUT OF SYNC: {reason}"),
        FirewallState::OverriddenByPolicy => "ignored: group policy overrides local rules".into(),
        FirewallState::NoPermission => "no permission: run `daemun firewall sync` as admin".into(),
    };
    println!("Daemun {} ({:?})", s.version, s.run_mode);
    println!("  listening   {}:{}", s.listen_addr, s.port);
    println!("  gate        {gate}");
    println!("  sessions    {}", s.sessions);
    println!("  uptime      {}", human_duration(s.uptime_secs));
    println!("  host key    {}", s.host_key_fingerprint);
    println!("  firewall    {firewall}");
    if s.firewall != FirewallState::Unmanaged {
        let note = if daemun_core::config::remote_is_any(&s.firewall_remote) {
            " (every address; limit it with `daemun firewall set --remote private`)"
        } else {
            ""
        };
        println!("  lets in     {}{note}", s.firewall_remote);
    }
    if let Some(u) = &s.last_update {
        println!("  last update {u}");
    }
    Ok(())
}

pub fn human_duration(secs: u64) -> String {
    let (d, h, m) = (secs / 86400, secs / 3600 % 24, secs / 60 % 60);
    match (d, h) {
        (0, 0) => format!("{m}m"),
        (0, _) => format!("{h}h {m}m"),
        _ => format!("{d}d {h}h"),
    }
}

pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}
