//! M14 part 6: `ssh -J ops@daemun ops@srv01` (§18.5). The first hop logs in to Daemun; the
//! direct-tcpip channel goes through only to an enrolled agent the account may reach; the
//! inner login is `none` for the same name. Anything else is refused.

mod common;

use std::sync::Arc;

use common::*;
use daemun_core::perm::Perm;
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use russh::keys::{PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, client};
use russh_sftp::client::SftpSession;

struct AcceptAny;

impl client::Handler for AcceptAny {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

/// A client's known_hosts entry for the agent: the key pinned at enrollment.
struct Known(PublicKey);

impl client::Handler for Known {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, k: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(
            matches!(k, PublicKeyOrCertificate::PublicKey { key, .. } if key.key_data() == self.0.key_data()),
        )
    }
}

async fn first_hop(port: u16, user: &str) -> client::Handle<AcceptAny> {
    let mut ssh = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    )
    .await
    .unwrap();
    assert!(
        ssh.authenticate_password(user, "correct-horse")
            .await
            .unwrap()
            .success()
    );
    ssh
}

async fn second_hop(
    d: &Daemun,
    hop: &client::Handle<AcceptAny>,
    agent: &str,
    user: &str,
) -> anyhow::Result<client::Handle<Known>> {
    let ch = hop
        .channel_open_direct_tcpip(agent, 22, "127.0.0.1", 50000)
        .await?;
    let line = d
        .state
        .agents
        .db()
        .get(agent)
        .unwrap()
        .host_key
        .clone()
        .unwrap();
    let key = daemun_server::agents::parse_key(&line)?;
    let mut ssh = client::connect_stream(
        Arc::new(client::Config::default()),
        ch.into_stream(),
        Known(key),
    )
    .await?;
    if !ssh.authenticate_none(user).await?.success() {
        anyhow::bail!("inner login refused");
    }
    Ok(ssh)
}

/// Runs a command; `None` if the channel request was refused.
async fn exec<H: client::Handler>(ssh: &client::Handle<H>, cmd: &str) -> Option<(u32, String)> {
    let mut ch = ssh.channel_open_session().await.unwrap();
    ch.exec(true, cmd).await.unwrap();
    let (mut code, mut err) = (None, Vec::new());
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::Failure => return None,
            ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
            ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
            _ => {}
        }
    }
    code.map(|c| (c, String::from_utf8_lossy(&err).into_owned()))
}

fn users(home: &std::path::Path) -> UserDb {
    let mut users = UserDb::default();
    for name in ["ops", "viewer", "nobody"] {
        users
            .add(name, "correct-horse", home.into(), Perm::ALL)
            .unwrap();
    }
    users.set_shell("ops", true).unwrap();
    users.set_agents("ops", &["srv*".into()]).unwrap();
    users.set_perm("viewer", "r".parse().unwrap()).unwrap();
    users.set_agents("viewer", &["srv01".into()]).unwrap();
    users
}

#[tokio::test]
async fn jump_to_agents_only() {
    let (home, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(data.path().join("a.txt"), b"on srv01").unwrap();
    let d = daemun(users(home.path()), ShareDb::default()).await;
    let _shell = agent(&d, "srv01", &[export("data", data.path(), "rw")], true).await;
    let _plain = agent(&d, "srv02", &[export("data", data.path(), "rw")], false).await;
    let _other = agent(&d, "web01", &[export("data", data.path(), "rw")], false).await;

    let ops = first_hop(d.port, "ops").await;
    // SFTP on the second hop.
    let inner = second_hop(&d, &ops, "srv01", "ops").await.unwrap();
    let ch = inner.channel_open_session().await.unwrap();
    ch.request_subsystem(true, "sftp").await.unwrap();
    let s = SftpSession::new(ch.into_stream()).await.unwrap();
    assert_eq!(s.read("/data/a.txt").await.unwrap(), b"on srv01");
    s.write("/data/a.txt", b"changed").await.unwrap();
    assert_eq!(
        std::fs::read(data.path().join("a.txt")).unwrap(),
        b"changed"
    );
    // A command reaches the agent: shells run on Windows only, so here it gets as far as
    // starting it (127); a refusal would be a channel failure instead.
    let (code, err) = exec(&inner, "hostname")
        .await
        .expect("the agent refused the shell");
    if cfg!(windows) {
        assert_eq!(code, 0, "{err}");
    } else {
        assert_eq!(code, 127, "{err}");
    }

    // The agent did not allow shells (no --shell): refused there, whatever ops may do.
    let inner2 = second_hop(&d, &ops, "srv02", "ops").await.unwrap();
    assert!(exec(&inner2, "hostname").await.is_none());

    // The inner login must be the account that made the first hop.
    assert!(second_hop(&d, &ops, "srv01", "viewer").await.is_err());

    // Not agents, wrong ports, agents not in the account's list: all refused.
    for (host, port) in [
        ("127.0.0.1", 22),
        ("localhost", d.port as u32),
        ("srv01", 80),
        ("web01", 22),
        ("nosuch", 22),
    ] {
        assert!(
            ops.channel_open_direct_tcpip(host, port, "127.0.0.1", 50000)
                .await
                .is_err(),
            "{host}:{port} was let through"
        );
    }

    // viewer: srv01 only, read-only, no shell right.
    let viewer = first_hop(d.port, "viewer").await;
    assert!(second_hop(&d, &viewer, "srv02", "viewer").await.is_err());
    let inner = second_hop(&d, &viewer, "srv01", "viewer").await.unwrap();
    assert!(
        exec(&inner, "hostname").await.is_none(),
        "viewer has no shell right"
    );
    let ch = inner.channel_open_session().await.unwrap();
    ch.request_subsystem(true, "sftp").await.unwrap();
    let s = SftpSession::new(ch.into_stream()).await.unwrap();
    assert_eq!(s.read("/data/a.txt").await.unwrap(), b"changed");
    assert!(
        s.write("/data/a.txt", b"no").await.is_err(),
        "viewer is read-only"
    );

    // An account with no agents in its list gets nowhere.
    let nobody = first_hop(d.port, "nobody").await;
    assert!(second_hop(&d, &nobody, "srv01", "nobody").await.is_err());
}
