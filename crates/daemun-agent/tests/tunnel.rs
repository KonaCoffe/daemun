//! M14 part 4: enrollment, the tunnel, and the agent's own server as Daemun reaches it.

mod common;

use common::*;
use daemun_core::agents::{Grant, SERVICE_IDENTITY};
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use russh_sftp::client::SftpSession;

async fn sftp(d: &Daemun, agent: &str, identity: &str, grant: Grant) -> SftpSession {
    let ssh = d
        .state
        .agents
        .connect_inner(agent, identity, grant)
        .await
        .unwrap();
    let ch = ssh.channel_open_session().await.unwrap();
    ch.request_subsystem(true, "sftp").await.unwrap();
    let s = SftpSession::new(ch.into_stream()).await.unwrap();
    // The SSH session must outlive the SFTP one.
    std::mem::forget(ssh);
    s
}

#[tokio::test]
async fn exports_through_the_tunnel() {
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let (data, logs, outside) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    std::fs::write(logs.path().join("app.log"), b"line").unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"no").unwrap();
    let _a = agent(
        &d,
        "srv01",
        &[
            export("data", data.path(), "rwdm"),
            export("logs", logs.path(), "r"),
        ],
        false,
    )
    .await;
    let info = &d.state.agents.list()[0];
    assert!(info.online);
    assert_eq!(info.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(info.exports.len(), 2);

    let s = sftp(&d, "srv01", SERVICE_IDENTITY, Grant::service()).await;
    let mut names: Vec<String> = s
        .read_dir("/")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    names.sort();
    // Daemun itself also sees where updates go (§18.7).
    assert_eq!(names, [".daemun-update", "data", "logs"]);
    assert_eq!(s.read("/logs/app.log").await.unwrap(), b"line");
    let mut f = s.create("/data/new.txt").await.unwrap();
    use tokio::io::AsyncWriteExt;
    f.write_all(b"through the tunnel").await.unwrap();
    f.shutdown().await.unwrap();
    drop(f);
    assert_eq!(
        std::fs::read(data.path().join("new.txt")).unwrap(),
        b"through the tunnel"
    );
    // The export's rights are the limit: read-only stays read-only, and nothing outside.
    assert!(s.create("/logs/x.txt").await.is_err());
    assert!(s.create("/root.txt").await.is_err());
    assert!(s.read("/logs/../../secret.txt").await.is_err());
    let escape = format!("/data/{}", outside.path().join("secret.txt").display());
    assert!(s.read(&escape).await.is_err());

    // A grant narrows it further: read-only for this identity.
    let ro = Grant {
        perm: "r".parse().unwrap(),
        shell: false,
        service: false,
    };
    let s = sftp(&d, "srv01", "alice", ro).await;
    assert!(s.create("/data/alice.txt").await.is_err());
    assert_eq!(
        s.read("/data/new.txt").await.unwrap(),
        b"through the tunnel"
    );
}

#[tokio::test]
async fn inner_login_is_only_the_named_identity() {
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let data = tempfile::tempdir().unwrap();
    let _a = agent(&d, "srv02", &[export("data", data.path(), "r")], false).await;
    // The channel says "alice", so "bob" cannot log in on it; "alice" can.
    let expected = d
        .state
        .agents
        .db()
        .get("srv02")
        .unwrap()
        .host_key
        .clone()
        .unwrap();
    let key = daemun_server::agents::parse_key(&expected).unwrap();
    struct Pin(russh::keys::PublicKey);
    impl russh::client::Handler for Pin {
        type Error = russh::Error;
        async fn check_server_key(
            &mut self,
            k: &russh::keys::PublicKeyOrCertificate,
        ) -> Result<bool, Self::Error> {
            Ok(
                matches!(k, russh::keys::PublicKeyOrCertificate::PublicKey { key, .. } if key.key_data() == self.0.key_data()),
            )
        }
    }
    for (who, ok) in [("bob", false), ("alice", true)] {
        let ch = d
            .state
            .agents
            .open("srv02", "alice", Grant::default())
            .await
            .unwrap();
        let mut ssh = russh::client::connect_stream(
            std::sync::Arc::new(russh::client::Config::default()),
            ch.into_stream(),
            Pin(key.clone()),
        )
        .await
        .unwrap();
        let got = ssh.authenticate_none(who).await.is_ok_and(|r| r.success());
        assert_eq!(got, ok, "{who}");
    }

    // Nobody but Daemun's own channels may say they are Daemun.
    let fake = Grant {
        service: true,
        ..Grant::default()
    };
    assert!(d.state.agents.open("srv02", "alice", fake).await.is_err());
}

#[tokio::test]
async fn reconnects_after_daemun_drops_it() {
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let data = tempfile::tempdir().unwrap();
    let _a = agent(&d, "srv03", &[export("data", data.path(), "r")], false).await;
    // Cut it as a restart would (without removing it): the agent dials again.
    d.state.agents.disconnect("srv03", "test");
    d.wait_online("srv03", false).await;
    d.wait_online("srv03", true).await;
}

/// SFTP straight on a channel is for Daemun's own share connections only: a channel of
/// that kind for anyone else is refused, so a `-J` client or a terminal keeps its
/// end-to-end SSH.
#[tokio::test]
async fn sftp_on_the_channel_is_for_daemun_only() {
    use daemun_core::agents::carry;
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("a.txt"), b"a").unwrap();
    let _a = agent(&d, "srv01", &[export("data", data.path(), "r")], false).await;

    let hub = &d.state.agents;
    let (_, ch) = hub.open_sftp("srv01").await.unwrap();
    let s = SftpSession::new(ch.into_stream()).await.unwrap();
    assert_eq!(s.read("/data/a.txt").await.unwrap(), b"a");
    assert!(s.create("/data/b.txt").await.is_err());

    let refused = hub
        .open_kind("srv01", carry::SFTP, "alice", Grant::default())
        .await;
    assert!(
        refused.is_err(),
        "a direct SFTP channel for an account must be refused"
    );
    let unknown = hub
        .open_kind("srv01", 7, SERVICE_IDENTITY, Grant::service())
        .await;
    assert!(unknown.is_err(), "an unknown channel kind must be refused");
}
