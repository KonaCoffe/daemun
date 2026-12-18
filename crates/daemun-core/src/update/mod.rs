//! Self-update record shared by the CLI, the detached helper and the service
//! (docs/DESIGN.md §22). The helper writes `update\state.json` after every step, so a
//! helper that dies part-way leaves behind how far it got; the service reads it to audit
//! the outcome and to show it in `status`.

use std::cmp::Ordering;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::config::DataDir;
use crate::fsutil::write_atomic;

pub mod check;
pub mod swap;

/// A program that updates itself with the same engine: its exe name and service name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Program {
    /// `daemun` for `daemun.exe`; `--version` prints `<stem> X.Y.Z`.
    pub stem: &'static str,
    /// The Windows service name.
    pub service: &'static str,
}

pub const DAEMUN: Program = Program {
    stem: "daemun",
    service: "Daemun",
};

pub const AGENT: Program = Program {
    stem: "daemun-agent",
    service: "DaemunAgent",
};

/// The settings files copied to `backup\<time>\` before a swap and put back on rollback.
pub const CONFIG_FILES: [&str; 4] = ["config.toml", "users.toml", "shares.toml", "agents.toml"];

/// `X.Y.Z` with an optional `-pre` part, as `daemun --version` prints it. A pre-release
/// sorts below the release of the same number; pre-release labels compare as text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) if !p.is_empty() => (c, Some(p.to_string())),
            Some(_) => return None,
            None => (s, None),
        };
        // Build metadata (`+...`) does not take part in ordering.
        let core = core.split('+').next()?;
        let mut parts = core.split('.');
        let mut num = || -> Option<u64> {
            let p = parts.next()?;
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            p.parse().ok()
        };
        let v = Self {
            major: num()?,
            minor: num()?,
            patch: num()?,
            pre,
        };
        parts.next().is_none().then_some(v)
    }

    /// This build's version.
    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("the package version is X.Y.Z")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// `daemun service update <exe>`
    Update,
    /// `daemun service update --rollback`: `daemun.old.exe` swapped back in.
    Rollback,
}

/// How far the helper got: `prepared → stopped → swapped → started → verified`, or
/// `rolled-back`, or `failed` when putting the old version back did not work either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Phase {
    Prepared,
    Stopped,
    Swapped,
    Started,
    Verified,
    RolledBack,
    Failed,
}

impl Phase {
    pub fn is_finished(self) -> bool {
        matches!(self, Phase::Verified | Phase::RolledBack | Phase::Failed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    /// Also names the backup folder.
    pub id: String,
    pub kind: Kind,
    pub from: String,
    pub to: String,
    pub sha256: String,
    pub install_dir: PathBuf,
    pub backup_dir: PathBuf,
    pub phase: Phase,
    /// What went wrong, for `rolled-back` and `failed`.
    #[serde(default)]
    pub error: Option<String>,
    pub started_unix: u64,
    #[serde(default)]
    pub finished_unix: Option<u64>,
    /// The service has written the outcome to the audit log.
    #[serde(default)]
    pub reported: bool,
}

impl UpdateState {
    pub fn path(dir: &DataDir) -> PathBuf {
        dir.path().join("update").join("state.json")
    }

    /// `Ok(None)` when no update was ever run.
    pub fn load(path: &Path) -> anyhow::Result<Option<Self>> {
        match std::fs::read(path) {
            Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let mut text = serde_json::to_vec_pretty(self).expect("the state serializes");
        text.push(b'\n');
        write_atomic(path, &text)
    }

    pub fn summary(&self) -> UpdateSummary {
        UpdateSummary {
            kind: self.kind,
            from: self.from.clone(),
            to: self.to.clone(),
            phase: self.phase,
            error: self.error.clone(),
            finished_unix: self.finished_unix,
        }
    }
}

/// The last update, as `status` shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSummary {
    pub kind: Kind,
    pub from: String,
    pub to: String,
    pub phase: Phase,
    pub error: Option<String>,
    pub finished_unix: Option<u64>,
}

impl fmt::Display for UpdateSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.kind {
            Kind::Update => "update",
            Kind::Rollback => "rollback",
        };
        let how = match self.phase {
            Phase::Verified => "done",
            Phase::RolledBack => "rolled back",
            Phase::Failed => "FAILED, needs manual recovery",
            _ => "in progress",
        };
        write!(f, "{what} {} -> {}: {how}", self.from, self.to)?;
        if let Some(e) = &self.error {
            write!(f, " ({e})")?;
        }
        Ok(())
    }
}

pub fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `20261217-093015` (UTC), for update ids and backup folder names.
pub fn stamp(unix: u64) -> String {
    let (days, secs) = ((unix / 86_400) as i64, unix % 86_400);
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}{m:02}{d:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_order() {
        let v = |s| Version::parse(s).unwrap();
        assert_eq!(v("1.2.3").to_string(), "1.2.3");
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("1.0.0") > v("1.0.0-rc.1"));
        assert!(v("1.0.0-rc.2") > v("1.0.0-rc.1"));
        assert_eq!(v("1.0.0+build.5"), v("1.0.0"));
        for bad in ["", "1.2", "1.2.3.4", "1.x.3", "1.2.3-", " .1.2", "v1.2.3"] {
            assert!(Version::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn stamps_are_utc_calendar_times() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
        assert_eq!(stamp(1_797_500_000), "20261217-093320");
    }

    #[test]
    fn state_round_trips_and_tolerates_missing_optional_fields() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("update").join("state.json");
        assert!(UpdateState::load(&path).unwrap().is_none());
        let s = UpdateState {
            id: "20261217-075320".into(),
            kind: Kind::Update,
            from: "0.1.0".into(),
            to: "0.2.0".into(),
            sha256: "ab".into(),
            install_dir: "C:\\Program Files\\Daemun".into(),
            backup_dir: "C:\\ProgramData\\Daemun\\backup\\20261217-075320".into(),
            phase: Phase::Swapped,
            error: None,
            started_unix: 1,
            finished_unix: None,
            reported: false,
        };
        s.save(&path).unwrap();
        assert_eq!(UpdateState::load(&path).unwrap().unwrap(), s);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(r#""phase": "swapped""#), "{text}");
    }
}
