//! Updating the agent from Daemun (docs/DESIGN.md §18.7, §22).
//!
//! Daemun, as the service identity, puts the new exe in `/.daemun-update` over the inner
//! SFTP and runs `update <sha256> [--allow-downgrade]`. The agent checks it the way
//! `daemun service update` does, copies it next to its own exe and starts a detached helper
//! that swaps, restarts the service and waits for the tunnel to come back with the new
//! version; a version that does not come back within a minute is rolled back.

use std::path::PathBuf;

use anyhow::bail;
use daemun_core::agents::{UPDATE_FILE, UpdateStarted};

use crate::config::AgentDir;

/// A candidate Daemun has uploaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Staged {
    pub path: PathBuf,
    pub sha256: String,
    pub allow_downgrade: bool,
}

/// Starts an update from a staged exe. The Windows service's is [`default_updater`]; tests
/// put their own in.
pub trait Updater: Send + Sync {
    /// Checks the candidate and hands over to the helper; returns once the helper runs.
    fn start(&self, dir: &AgentDir, staged: &Staged) -> anyhow::Result<UpdateStarted>;
}

/// The folder `/.daemun-update` shows, and where the candidate lands.
pub fn upload_dir(dir: &AgentDir) -> PathBuf {
    dir.update_dir().join("upload")
}

/// `update <sha256> [--allow-downgrade]` → the staged candidate.
pub fn parse_command(dir: &AgentDir, command: &str) -> anyhow::Result<Staged> {
    let mut words = command.split_whitespace();
    if words.next() != Some("update") {
        bail!("unknown command (only `update` is accepted from Daemun)");
    }
    let Some(sha256) = words.next().map(str::to_ascii_lowercase) else {
        bail!("update needs the file's SHA-256");
    };
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("the SHA-256 must be 64 hex digits");
    }
    let mut allow_downgrade = false;
    for w in words {
        match w {
            "--allow-downgrade" => allow_downgrade = true,
            other => bail!("unknown update option {other:?}"),
        }
    }
    let path = upload_dir(dir).join(UPDATE_FILE);
    if !path.is_file() {
        bail!("nothing was uploaded to /.daemun-update/{UPDATE_FILE}");
    }
    Ok(Staged {
        path,
        sha256,
        allow_downgrade,
    })
}

/// How this build updates itself: the Windows service, or nothing elsewhere.
pub fn default_updater() -> std::sync::Arc<dyn Updater> {
    #[cfg(windows)]
    {
        std::sync::Arc::new(crate::service::win::ServiceUpdater)
    }
    #[cfg(not(windows))]
    {
        std::sync::Arc::new(Unsupported)
    }
}

#[cfg(not(windows))]
struct Unsupported;

#[cfg(not(windows))]
impl Updater for Unsupported {
    fn start(&self, _dir: &AgentDir, _staged: &Staged) -> anyhow::Result<UpdateStarted> {
        bail!("the agent updates itself only as the installed Windows service")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_parse_and_need_an_upload() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = AgentDir::new(tmp.path().to_path_buf());
        let sha = "ab".repeat(32);
        let err = parse_command(&dir, &format!("update {sha}")).unwrap_err();
        assert!(err.to_string().contains("nothing was uploaded"), "{err}");
        std::fs::create_dir_all(upload_dir(&dir)).unwrap();
        std::fs::write(upload_dir(&dir).join(UPDATE_FILE), b"MZ").unwrap();
        let s = parse_command(
            &dir,
            &format!("update {} --allow-downgrade", sha.to_uppercase()),
        )
        .unwrap();
        assert_eq!(s.sha256, sha);
        assert!(s.allow_downgrade);
        for bad in [
            "rm -rf /".to_string(),
            "update".into(),
            "update 1234".into(),
            format!("update {sha} --force"),
        ] {
            assert!(parse_command(&dir, &bad).is_err(), "{bad}");
        }
    }
}
