//! `daemun-agent enroll <token>` (docs/DESIGN.md §18.3): makes the keys, logs in once with
//! the token's secret to register them, and writes `agent.toml`.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use daemun_core::agents::{EnrollRequest, Token, USER_PREFIX};
use russh::keys::{HashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, client};

use crate::config::{AgentConfig, AgentDir, ExportDir};

pub struct EnrollOptions {
    pub token: String,
    pub exports: Vec<ExportDir>,
    pub shell: bool,
    /// Daemun's address as seen from here, when the token's is not reachable (NAT).
    pub server: Option<(String, u16)>,
}

/// Runs `exec <command>` on an agent connection and fails unless it exits 0.
pub async fn exec<H: client::Handler>(
    ssh: &client::Handle<H>,
    command: &str,
) -> anyhow::Result<()> {
    let mut ch = ssh.channel_open_session().await?;
    ch.exec(true, command).await?;
    let (mut code, mut err) = (None, Vec::new());
    let wait = async {
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
                ChannelMsg::Failure => return Err(anyhow!("refused")),
                _ => {}
            }
        }
        Ok(())
    };
    tokio::time::timeout(Duration::from_secs(30), wait)
        .await
        .map_err(|_| anyhow!("no answer in time"))??;
    match code {
        Some(0) => Ok(()),
        _ => bail!("{}", String::from_utf8_lossy(&err).trim()),
    }
}

/// Trusts exactly the fingerprint from the token.
struct Pinned(String);

impl client::Handler for Pinned {
    type Error = anyhow::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256),
            PublicKeyOrCertificate::Certificate(_) => return Ok(false),
        }
        .to_string();
        if fp != self.0 {
            tracing::error!(expected = %self.0, offered = %fp, "the server's host key is not the one in the token");
        }
        Ok(fp == self.0)
    }
}

pub async fn enroll(dir: &AgentDir, opts: EnrollOptions) -> anyhow::Result<AgentConfig> {
    let token = Token::decode(&opts.token)?;
    let (server, port) = opts
        .server
        .clone()
        .unwrap_or((token.host.clone(), token.port));
    let cfg = AgentConfig {
        name: token.name.clone(),
        server,
        port,
        server_key: token.host_key.clone(),
        shell: opts.shell,
        exports: opts.exports,
    };
    cfg.check()?;
    for e in &cfg.exports {
        e.check()?;
    }
    std::fs::create_dir_all(dir.path())
        .with_context(|| format!("creating {}", dir.path().display()))?;
    daemun_core::acl::secure_data_dir(dir.path())?;
    // Kept across a re-enrollment (rekey), so `ssh -J` clients keep seeing the same key.
    let identity = daemun_server::load_or_create_host_key(&dir.identity_key())?;
    let host_key = daemun_server::load_or_create_host_key(&dir.host_key())?;

    let connect = client::connect(
        Arc::new(client::Config {
            preferred: daemun_server::ALGORITHMS,
            ..Default::default()
        }),
        (cfg.server.as_str(), cfg.port),
        Pinned(token.host_key.clone()),
    );
    let mut ssh = tokio::time::timeout(Duration::from_secs(15), connect)
        .await
        .map_err(|_| anyhow!("{}:{}: no answer", cfg.server, cfg.port))?
        .with_context(|| format!("connecting to {}:{}", cfg.server, cfg.port))?;
    let ok = ssh
        .authenticate_password(format!("{USER_PREFIX}{}", token.name), token.secret.clone())
        .await?
        .success();
    if !ok {
        bail!(
            "Daemun refused the token (used, expired or replaced: ask for a new one with `daemun agent rekey {}`)",
            token.name
        );
    }
    let req = EnrollRequest {
        identity: identity.public_key().to_openssh()?,
        host_key: host_key.public_key().to_openssh()?,
        hello: cfg.hello(),
    };
    exec(&ssh, &format!("enroll {}", serde_json::to_string(&req)?))
        .await
        .context("enrolling")?;
    let _ = ssh
        .disconnect(russh::Disconnect::ByApplication, "", "")
        .await;
    cfg.save(dir)?;
    Ok(cfg)
}
