//! Daemun and an agent in one process over loopback. The agent opens no port: everything
//! Daemun reaches on it goes through the tunnel it dialled out.
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daemun_agent::enroll::{EnrollOptions, enroll};
use daemun_agent::{Agent, AgentDir, ExportDir};
use daemun_core::agents::Token;
use daemun_core::config::Config;
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use daemun_server::State;
use daemun_server::fs::quota::QuotaRegistry;
use tokio::net::TcpListener;

pub struct Daemun {
    pub port: u16,
    pub state: Arc<State>,
    pub fingerprint: String,
    _data: tempfile::TempDir,
}

pub async fn daemun(users: UserDb, shares: ShareDb) -> Daemun {
    let data = tempfile::tempdir().unwrap();
    let key = daemun_server::load_or_create_host_key(&data.path().join("hostkey")).unwrap();
    let fingerprint = daemun_server::fingerprint(&key);
    let ssh = Arc::new(daemun_server::ssh_config(&Config::default(), key));
    let quota = QuotaRegistry::new(data.path().join("usage.toml"));
    let state = Arc::new(State::with_shares(users, shares, quota, 2));
    state.remotes.set_own_host_key(fingerprint.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(daemun_server::serve(
        listener,
        ssh,
        state.clone(),
        std::future::pending(),
    ));
    Daemun {
        port,
        state,
        fingerprint,
        _data: data,
    }
}

impl Daemun {
    pub fn token(&self, name: &str) -> String {
        let (secret, _) = self.state.agents.issue_token(name, false).unwrap();
        Token {
            name: name.into(),
            host: "127.0.0.1".into(),
            port: self.port,
            host_key: self.fingerprint.clone(),
            secret,
        }
        .encode()
    }

    pub async fn wait_online(&self, name: &str, want: bool) {
        for _ in 0..250 {
            if self.state.agents.is_online(name) == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("agent {name} never became online={want}");
    }
}

pub struct RunningAgent {
    pub dir: tempfile::TempDir,
    pub task: tokio::task::JoinHandle<()>,
}

impl Drop for RunningAgent {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Enrolls `name` with the given exports (`name=path:perm`) and starts its tunnel.
pub async fn agent(d: &Daemun, name: &str, exports: &[String], shell: bool) -> RunningAgent {
    agent_with(d, name, exports, shell, None).await
}

/// [`agent`] with its own way of applying updates.
pub async fn agent_with(
    d: &Daemun,
    name: &str,
    exports: &[String],
    shell: bool,
    updater: Option<Arc<dyn daemun_agent::Updater>>,
) -> RunningAgent {
    let dir = tempfile::tempdir().unwrap();
    let adir = AgentDir::new(dir.path());
    enroll(
        &adir,
        EnrollOptions {
            token: d.token(name),
            exports: exports
                .iter()
                .map(|e| ExportDir::parse(e).unwrap())
                .collect(),
            shell,
            server: None,
        },
    )
    .await
    .unwrap();
    let agent = match updater {
        Some(u) => Agent::load_with(adir, u).unwrap(),
        None => Agent::load(adir).unwrap(),
    };
    let task = tokio::spawn(agent.run(std::future::pending()));
    d.wait_online(name, true).await;
    RunningAgent { dir, task }
}

pub fn export(name: &str, path: &Path, perm: &str) -> String {
    format!("{name}={}:{perm}", path.display())
}
