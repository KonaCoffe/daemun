//! Enrolled agents (`agents.toml`) and the enrollment token (docs/DESIGN.md §18.3).
//!
//! An agent logs in to Daemun as `agent:<name>`: once with the token's secret as password to
//! enroll its keys, then with its identity key. Only a SHA-256 of the secret is kept.

use std::path::Path;

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::fsutil::write_atomic;
use crate::perm::Perm;
use crate::secret::{base64_decode, base64_encode};

/// SSH user names of agents: `agent:srv01`. Accounts cannot contain `:`.
pub const USER_PREFIX: &str = "agent:";
/// Who Daemun itself is on a tunnel channel (mounts, updates). Not a valid account name, so
/// no account can be mistaken for it.
pub const SERVICE_IDENTITY: &str = "@daemun";
/// The address an agent asks Daemun to forward (`tcpip-forward`).
pub const FORWARD_ADDRESS: &str = "daemun-agent";
/// A tunnel channel's connected port: what the channel carries (§18.1).
pub mod carry {
    /// A whole SSH session with the agent's server (the only kind older agents know).
    pub const SSH: u32 = 0;
    /// SFTP itself, no SSH inside: only Daemun's own channels for shares, which the
    /// outer connection already encrypts and authenticates at both ends.
    pub const SFTP: u32 = 1;
}
/// How long a token is good for unless said otherwise.
pub const TOKEN_TTL_SECS: u64 = 24 * 3600;
/// Where Daemun puts a new daemun-agent.exe on the agent, as the service identity only.
/// Export names cannot start with `.`, so it never meets an export.
pub const UPDATE_MOUNT: &str = "/.daemun-update";
pub const UPDATE_SHARE: &str = ".daemun-update";
pub const UPDATE_FILE: &str = "daemun-agent.new.exe";
const TOKEN_PREFIX: &str = "dmn1_";

/// Permission bits in a tunnel channel's originator port (§18.4).
pub mod bits {
    pub const READ: u32 = 1;
    pub const WRITE: u32 = 2;
    pub const DELETE: u32 = 4;
    pub const MKDIR: u32 = 8;
    pub const SHELL: u32 = 16;
    /// Daemun itself: may upload and apply an update.
    pub const SERVICE: u32 = 256;
}

/// What the side that opens a tunnel channel says about who it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Grant {
    pub perm: Perm,
    pub shell: bool,
    pub service: bool,
}

impl Grant {
    pub fn to_bits(self) -> u32 {
        let p = self.perm;
        let mut b = 0;
        for (on, bit) in [
            (p.read, bits::READ),
            (p.write, bits::WRITE),
            (p.delete, bits::DELETE),
            (p.mkdir, bits::MKDIR),
            (self.shell, bits::SHELL),
            (self.service, bits::SERVICE),
        ] {
            if on {
                b |= bit;
            }
        }
        b
    }

    pub fn from_bits(b: u32) -> Self {
        Grant {
            perm: Perm {
                read: b & bits::READ != 0,
                write: b & bits::WRITE != 0,
                delete: b & bits::DELETE != 0,
                mkdir: b & bits::MKDIR != 0,
            },
            shell: b & bits::SHELL != 0,
            service: b & bits::SERVICE != 0,
        }
    }

    /// Daemun's own channels: every permission (mounts narrow it on Daemun's side).
    pub fn service() -> Self {
        Grant {
            perm: Perm::ALL,
            shell: false,
            service: true,
        }
    }
}

/// A folder an agent offers, as its administrator set it (`--export data=D:\data:rw`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Export {
    pub name: String,
    pub perm: Perm,
}

/// The agent's answer to `exec update <sha256> [--allow-downgrade]` from Daemun: the
/// checks passed and its service restarts now into `to`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateStarted {
    pub from: String,
    pub to: String,
}

/// What an agent reports on each connection (`exec hello <json>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Hello {
    pub version: String,
    #[serde(default)]
    pub exports: Vec<Export>,
    #[serde(default)]
    pub shell: bool,
    /// Serves SFTP directly on a channel (`carry::SFTP`); older agents do not.
    #[serde(default)]
    pub direct_sftp: bool,
}

/// What an agent sends once, logged in with the token (`exec enroll <json>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollRequest {
    /// OpenSSH public key line of the key it will log in with.
    pub identity: String,
    /// OpenSSH public key line of its inner SSH server.
    pub host_key: String,
    pub hello: Hello,
}

/// An outstanding token: only its hash is kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    pub secret_sha256: String,
    pub expires_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agent {
    pub name: String,
    /// Set by enrollment; nothing logs in as the agent before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enroll: Option<Pending>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shell: bool,
    /// As its last report said: Daemun may open SFTP channels without inner SSH.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct_sftp: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "export")]
    pub exports: Vec<Export>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_unix: Option<u64>,
}

impl Agent {
    pub fn new(name: &str) -> Self {
        Agent {
            name: name.to_string(),
            identity: None,
            host_key: None,
            enroll: None,
            shell: false,
            direct_sftp: false,
            exports: Vec::new(),
            version: None,
            last_seen_unix: None,
        }
    }

    pub fn enrolled(&self) -> bool {
        self.identity.is_some()
    }

    /// Whether `secret` is the outstanding token's, and it has not expired.
    pub fn check_secret(&self, secret: &str, now_unix: u64) -> bool {
        let Some(p) = &self.enroll else {
            return false;
        };
        let given = sha256_hex(secret.as_bytes());
        // Equal length always (hex of SHA-256); compared without an early exit.
        let same = given.len() == p.secret_sha256.len()
            && given
                .bytes()
                .zip(p.secret_sha256.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0;
        same && now_unix < p.expires_unix
    }

    pub fn export(&self, name: &str) -> Option<&Export> {
        self.exports
            .iter()
            .find(|e| e.name.eq_ignore_ascii_case(name))
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AgentDb {
    #[serde(default, rename = "agent")]
    agents: Vec<Agent>,
}

impl AgentDb {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let db: Self =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
        for a in &db.agents {
            validate_name(&a.name)?;
        }
        Ok(db)
    }

    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        write_atomic(path, toml::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }

    pub fn agents(&self) -> &[Agent] {
        &self.agents
    }

    pub fn get(&self, name: &str) -> Option<&Agent> {
        self.agents
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn get_mut(&mut self, name: &str) -> Option<&mut Agent> {
        self.agents
            .iter_mut()
            .find(|a| a.name.eq_ignore_ascii_case(name))
    }

    pub fn add(&mut self, agent: Agent) -> anyhow::Result<()> {
        validate_name(&agent.name)?;
        if self.get(&agent.name).is_some() {
            bail!("agent '{}' already exists", agent.name);
        }
        self.agents.push(agent);
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.agents.len();
        self.agents.retain(|a| !a.name.eq_ignore_ascii_case(name));
        self.agents.len() != before
    }
}

/// Agent names are host names to `ssh -J`, so letters, digits, `-` and `_` only.
pub fn validate_name(name: &str) -> anyhow::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
        && !name.starts_with('-');
    if !ok {
        bail!("agent name must be 1-32 chars of a-z, 0-9, '_', '-', not starting with '-'");
    }
    Ok(())
}

/// An export name is also a folder name at the agent's `/`.
pub fn validate_export_name(name: &str) -> anyhow::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        && !name.starts_with('.');
    if !ok {
        bail!("export name must be 1-32 chars of a-z, 0-9, '_', '-', '.', not starting with '.'");
    }
    Ok(())
}

/// `srv01`, `web-*`, `*`: `*` matches any run of characters; case is ignored.
/// Runs in O(pattern × name) whatever the name: a client picks the name, and trying every
/// split for every `*` would let a long one hold a worker.
pub fn pattern_matches(pattern: &str, name: &str) -> bool {
    let (p, n) = (pattern.as_bytes(), name.as_bytes());
    let (mut pi, mut ni) = (0, 0);
    // The last `*` seen and the name position it is matched up to.
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == b'*' {
            star = Some((pi, ni));
            pi += 1;
        } else if pi < p.len() && p[pi].eq_ignore_ascii_case(&n[ni]) {
            pi += 1;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            // Let that `*` take one more character and try again from there.
            star = Some((sp, sn + 1));
            pi = sp + 1;
            ni = sn + 1;
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == b'*')
}

pub fn validate_pattern(pattern: &str) -> anyhow::Result<()> {
    let ok = !pattern.is_empty()
        && pattern.len() <= 32
        && pattern
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '*'));
    if !ok {
        bail!("agent pattern '{pattern}' may hold a-z, 0-9, '_', '-' and '*' only");
    }
    Ok(())
}

pub fn sha256_hex(data: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, data)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 32 random bytes as hex.
pub fn new_secret() -> anyhow::Result<String> {
    use ring::rand::SecureRandom;
    let mut b = [0u8; 32];
    ring::rand::SystemRandom::new()
        .fill(&mut b)
        .map_err(|_| anyhow::anyhow!("no random numbers from the system"))?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}

/// The one line an administrator copies to the target server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Token {
    #[serde(rename = "n")]
    pub name: String,
    #[serde(rename = "h")]
    pub host: String,
    #[serde(rename = "p")]
    pub port: u16,
    /// `SHA256:...` of Daemun's host key: the only key the agent will trust.
    #[serde(rename = "k")]
    pub host_key: String,
    #[serde(rename = "s")]
    pub secret: String,
}

impl Token {
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(self).expect("a token serializes");
        let b64: String = base64_encode(&json)
            .chars()
            .filter(|&c| c != '=')
            .map(|c| match c {
                '+' => '-',
                '/' => '_',
                c => c,
            })
            .collect();
        format!("{TOKEN_PREFIX}{b64}")
    }

    pub fn decode(text: &str) -> anyhow::Result<Self> {
        let body = text
            .trim()
            .strip_prefix(TOKEN_PREFIX)
            .context("not an enrollment token (it starts with dmn1_)")?;
        let std: String = body
            .chars()
            .map(|c| match c {
                '-' => '+',
                '_' => '/',
                c => c,
            })
            .collect();
        let json = base64_decode(&std).context("the token is damaged (not base64)")?;
        let t: Token = serde_json::from_slice(&json).context("the token is damaged")?;
        validate_name(&t.name)?;
        if !t.host_key.starts_with("SHA256:") || t.secret.is_empty() || t.host.is_empty() {
            bail!("the token is damaged");
        }
        Ok(t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_round_trips() {
        let t = Token {
            name: "srv01".into(),
            host: "daemun.example".into(),
            port: 2222,
            host_key: "SHA256:abc+/def".into(),
            secret: new_secret().unwrap(),
        };
        let line = t.encode();
        assert!(line.starts_with("dmn1_"));
        assert!(!line.contains(['+', '/', '=']), "{line}");
        assert_eq!(Token::decode(&format!("  {line}\n")).unwrap(), t);
        assert!(Token::decode("dmn2_xyz").is_err());
        assert!(Token::decode("dmn1_!!!").is_err());
    }

    #[test]
    fn secrets_expire_and_are_kept_hashed() {
        let mut a = Agent::new("srv01");
        assert!(!a.check_secret("", 0));
        let s = new_secret().unwrap();
        a.enroll = Some(Pending {
            secret_sha256: sha256_hex(s.as_bytes()),
            expires_unix: 100,
        });
        assert!(a.check_secret(&s, 99));
        assert!(!a.check_secret(&s, 100), "expired");
        assert!(!a.check_secret("other", 50));
        let text = toml::to_string(&AgentDb { agents: vec![a] }).unwrap();
        assert!(!text.contains(&s), "{text}");
    }

    #[test]
    fn grant_bits() {
        let g = Grant {
            perm: "rw".parse().unwrap(),
            shell: true,
            service: false,
        };
        assert_eq!(g.to_bits(), bits::READ | bits::WRITE | bits::SHELL);
        assert_eq!(Grant::from_bits(g.to_bits()), g);
        assert_eq!(
            Grant::from_bits(Grant::service().to_bits()),
            Grant::service()
        );
    }

    #[test]
    fn patterns() {
        assert!(pattern_matches("srv01", "SRV01"));
        assert!(pattern_matches("web-*", "web-a"));
        assert!(pattern_matches("web-*", "web-"));
        assert!(!pattern_matches("web-*", "db-a"));
        assert!(pattern_matches("*", "anything"));
        assert!(pattern_matches("a*b*c", "axxbyyc"));
        assert!(!pattern_matches("a*b", "ab-c"));
        assert!(pattern_matches("**a", "xa"));
        assert!(pattern_matches("a*", "a"));
        assert!(!pattern_matches("a", ""));
        assert!(pattern_matches("*", ""));
        // A long name against many stars answers at once instead of backtracking.
        let long = "a".repeat(100_000);
        let started = std::time::Instant::now();
        assert!(!pattern_matches("*a*a*a*a*a*a*a*b", &long));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(validate_pattern("web-*").is_ok());
        assert!(validate_pattern("web/*").is_err());
    }

    #[test]
    fn names_and_file() {
        assert!(validate_name("srv01").is_ok());
        for bad in ["", "-x", "a.b", "a:b", "a b"] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
        assert!(validate_export_name("data").is_ok());
        assert!(validate_export_name(".daemun-update").is_err());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("agents.toml");
        let mut db = AgentDb::default();
        let mut a = Agent::new("srv01");
        a.exports.push(Export {
            name: "data".into(),
            perm: "rw".parse().unwrap(),
        });
        db.add(a).unwrap();
        assert!(db.add(Agent::new("SRV01")).is_err());
        db.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[agent.export]]"), "{text}");
        let back = AgentDb::load(&path).unwrap();
        assert_eq!(back.agents(), db.agents());
        assert!(back.get("Srv01").unwrap().export("DATA").is_some());
    }
}
