//! M14 part 5: an agent's export mounted into an account (§19). The agent listens on no
//! port (as behind NAT); alice uploads and downloads through Daemun's SFTP; removing the
//! agent makes the mount fail at once.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use daemun_core::api::HealthState;
use daemun_core::perm::Perm;
use daemun_core::shares::ShareDb;
use daemun_core::users::{Mount, UserDb};
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::SftpSession;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

struct AcceptAny;

impl client::Handler for AcceptAny {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

async fn alice(port: u16) -> SftpSession {
    let mut ssh = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    )
    .await
    .unwrap();
    assert!(
        ssh.authenticate_password("alice", "correct-horse")
            .await
            .unwrap()
            .success()
    );
    let ch = ssh.channel_open_session().await.unwrap();
    ch.request_subsystem(true, "sftp").await.unwrap();
    let s = SftpSession::new(ch.into_stream()).await.unwrap();
    std::mem::forget(ssh);
    s
}

fn setup(home: &std::path::Path) -> (UserDb, ShareDb) {
    let mut users = UserDb::default();
    users
        .add("alice", "correct-horse", home.into(), Perm::ALL)
        .unwrap();
    let rw = |p: &str, s: &str, perm: &str| Mount {
        path: p.into(),
        share: s.into(),
        sub: None,
        perm: perm.parse().unwrap(),
    };
    users
        .set_mounts(
            "alice",
            &[
                rw("/srv01", "srv01-data", "rwdm"),
                rw("/logs", "srv01-logs", "rwdm"),
            ],
        )
        .unwrap();
    let shares: ShareDb = toml::from_str(
        r#"
[[share]]
name = "srv01-data"
kind = "agent"
agent = "srv01"
export = "data"
root = "/sub"
retry_delay = "1s"

[[share]]
name = "srv01-logs"
kind = "agent"
agent = "srv01"
export = "logs"
"#,
    )
    .unwrap();
    (users, shares)
}

#[tokio::test]
async fn mount_upload_download_and_revoke() {
    let (home, data, logs) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    std::fs::create_dir(data.path().join("sub")).unwrap();
    std::fs::write(data.path().join("outside-root.txt"), b"x").unwrap();
    std::fs::write(logs.path().join("app.log"), b"log line").unwrap();
    let (users, shares) = setup(home.path());
    let d = daemun(users, shares).await;
    let _agent = agent(
        &d,
        "srv01",
        &[
            export("data", data.path(), "rwdm"),
            export("logs", logs.path(), "r"),
        ],
        false,
    )
    .await;

    let s = alice(d.port).await;
    // Upload through Daemun and the tunnel; it lands in the export's sub folder.
    let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let mut f = s.create("/srv01/big.bin").await.unwrap();
    f.write_all(&body).await.unwrap();
    f.shutdown().await.unwrap();
    drop(f);
    assert_eq!(
        std::fs::read(data.path().join("sub/big.bin")).unwrap(),
        body
    );
    // Download it back.
    let mut back = Vec::new();
    s.open("/srv01/big.bin")
        .await
        .unwrap()
        .read_to_end(&mut back)
        .await
        .unwrap();
    assert_eq!(back, body);
    s.create_dir("/srv01/dir").await.unwrap();
    s.rename("/srv01/big.bin", "/srv01/dir/big.bin")
        .await
        .unwrap();
    assert!(data.path().join("sub/dir/big.bin").is_file());
    // `root = /sub` is the top: the export's other files are not reachable.
    assert!(s.read("/srv01/../srv01/outside-root.txt").await.is_err());
    // The agent's read-only export stays read-only though the mount says rwdm.
    assert_eq!(s.read("/logs/app.log").await.unwrap(), b"log line");
    assert!(s.create("/logs/new.txt").await.is_err());
    assert!(s.remove_file("/logs/app.log").await.is_err());
    assert!(logs.path().join("app.log").is_file());
    let health = d.state.remotes.health("srv01-data");
    assert_eq!(health.state, HealthState::Connected);

    // Removing the agent cuts the tunnel: the mount fails at once, without waiting on
    // timeouts, and stays down.
    d.state.agents.remove("srv01").unwrap();
    d.wait_online("srv01", false).await;
    let started = Instant::now();
    assert!(s.read_dir("/srv01").await.is_err());
    assert!(s.read("/srv01/dir/big.bin").await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
    assert_eq!(
        d.state.remotes.health("srv01-data").state,
        HealthState::Failed
    );
    // The mount point itself is still listed (§20.4).
    let names: Vec<String> = s
        .read_dir("/")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    assert!(names.contains(&"srv01".to_string()), "{names:?}");
}

#[tokio::test]
async fn offline_agent_fails_fast_and_recovers() {
    let (home, data, logs) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    std::fs::create_dir(data.path().join("sub")).unwrap();
    std::fs::write(data.path().join("sub/a.txt"), b"a").unwrap();
    let (users, shares) = setup(home.path());
    let d = daemun(users, shares).await;
    let a = agent(
        &d,
        "srv01",
        &[
            export("data", data.path(), "rw"),
            export("logs", logs.path(), "r"),
        ],
        false,
    )
    .await;
    let s = alice(d.port).await;
    assert_eq!(s.read("/srv01/a.txt").await.unwrap(), b"a");

    // The agent goes away (its service stops): operations fail at once.
    let dir = a.dir.path().to_path_buf();
    a.task.abort();
    d.state.agents.disconnect("srv01", "test");
    d.wait_online("srv01", false).await;
    let started = Instant::now();
    assert!(s.read("/srv01/a.txt").await.is_err());
    assert!(started.elapsed() < Duration::from_secs(5));

    // It comes back: the mount recovers by itself.
    let agent = daemun_agent::Agent::load(daemun_agent::AgentDir::new(&dir)).unwrap();
    let task = tokio::spawn(agent.run(std::future::pending()));
    d.wait_online("srv01", true).await;
    let mut ok = false;
    for _ in 0..50 {
        if s.read("/srv01/a.txt").await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    task.abort();
    std::mem::forget(a);
    assert!(ok, "the mount did not come back");
}

/// Shares reach the agent's SFTP straight on the tunnel channel (no SSH inside it); an
/// agent that does not say it can is reached through its inner SSH server as before.
#[tokio::test]
async fn shares_use_sftp_on_the_channel_and_fall_back_for_older_agents() {
    let (home, data, logs) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    std::fs::create_dir(data.path().join("sub")).unwrap();
    std::fs::write(logs.path().join("app.log"), b"line 1\n").unwrap();
    let (users, shares) = setup(home.path());
    let d = daemun(users, shares).await;
    let _agent = agent(
        &d,
        "srv01",
        &[
            export("data", data.path(), "rw"),
            export("logs", logs.path(), "r"),
        ],
        false,
    )
    .await;
    let hello = d.state.agents.db().get("srv01").unwrap().clone();
    assert!(hello.direct_sftp, "this agent serves SFTP on the channel");

    let s = alice(d.port).await;
    assert_eq!(s.read("/logs/app.log").await.unwrap(), b"line 1\n");
    // Read-only on the agent stays read-only on this path too.
    assert!(s.create("/logs/new.txt").await.is_err());
    // A log followed through a handle held open sees what is added.
    let mut f = s.open("/logs/app.log").await.unwrap();
    let mut got = Vec::new();
    f.read_to_end(&mut got).await.unwrap();
    std::fs::write(logs.path().join("app.log"), b"line 1\nline 2\n").unwrap();
    use tokio::io::AsyncSeekExt;
    f.seek(std::io::SeekFrom::Current(0)).await.unwrap();
    let mut more = Vec::new();
    f.read_to_end(&mut more).await.unwrap();
    assert_eq!(more, b"line 2\n");

    // As an older agent: Daemun goes through the inner SSH server, and it still works.
    d.state
        .agents
        .hello(
            "srv01",
            &daemun_core::agents::Hello {
                version: "0.1.0".into(),
                exports: hello.exports.clone(),
                shell: false,
                direct_sftp: false,
            },
        )
        .unwrap();
    let shares = d.state.shares();
    let kind = &shares.get("srv01-logs").unwrap().kind;
    let health = d
        .state
        .remotes
        .reconnect("srv01-logs", kind, &d.fingerprint)
        .await;
    assert_eq!(health.state, HealthState::Connected, "{health:?}");
    assert_eq!(s.read("/logs/app.log").await.unwrap(), b"line 1\nline 2\n");
}
