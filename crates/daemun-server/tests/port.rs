//! Port change and gate through `AdminService`, with real SSH/SFTP clients.
//! The firewall is not managed here, so no admin rights are needed.

use std::sync::Arc;
use std::time::Duration;

use daemun_core::api::{AdminError, Event, PortStep, RunMode};
use daemun_core::config::{Config, DataDir};
use daemun_core::perm::Perm;
use daemun_core::users::UserDb;
use daemun_server::admin::{AdminService, StartOptions};
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::SftpSession;
use tokio::io::AsyncReadExt;

struct AcceptAny;

impl client::Handler for AcceptAny {
    type Error = anyhow::Error;
    async fn check_server_key(
        &mut self,
        _key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

struct Server {
    admin: Arc<AdminService>,
    data: tempfile::TempDir,
    _home: tempfile::TempDir,
}

impl Server {
    fn port(&self) -> u16 {
        self.admin.status().port
    }
    fn saved_port(&self) -> u16 {
        Config::load_or_init(&DataDir::new(self.data.path()))
            .unwrap()
            .server
            .port
    }
}

async fn start() -> Server {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let dir = DataDir::new(data.path());
    let mut cfg = Config::default();
    cfg.server.listen_addr = "127.0.0.1".into();
    cfg.server.port = 0;
    cfg.firewall.manage = false;
    cfg.save(&dir).unwrap();
    let mut users = UserDb::default();
    users
        .add(
            "alice",
            "correct-horse",
            home.path().to_path_buf(),
            Perm::ALL,
        )
        .unwrap();
    users.save(&dir.users_file()).unwrap();
    let admin = AdminService::start(StartOptions {
        dir,
        port: None,
        run_mode: RunMode::Foreground,
    })
    .await
    .unwrap();
    Server {
        admin,
        data,
        _home: home,
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

async fn login(port: u16) -> anyhow::Result<client::Handle<AcceptAny>> {
    let connect = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    );
    let mut session = tokio::time::timeout(Duration::from_secs(5), connect).await??;
    if !session
        .authenticate_password("alice", "correct-horse")
        .await?
        .success()
    {
        anyhow::bail!("auth rejected");
    }
    Ok(session)
}

async fn sftp(port: u16) -> SftpSession {
    let session = login(port).await.unwrap();
    let channel = session.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    SftpSession::new(channel.into_stream()).await.unwrap()
}

async fn roundtrip(sftp: &SftpSession, name: &str) {
    let body = format!("hello {name}");
    sftp.write(name, body.as_bytes()).await.unwrap();
    assert_eq!(sftp.read(name).await.unwrap(), body.as_bytes());
}

/// What the server sends right after accepting a TCP connection.
async fn banner(port: u16) -> std::io::Result<Vec<u8>> {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
    let mut buf = vec![0u8; 8];
    let mut got = 0;
    let read = async {
        while got < buf.len() {
            match s.read(&mut buf[got..]).await {
                Ok(0) | Err(_) => break,
                Ok(n) => got += n,
            }
        }
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), read).await;
    buf.truncate(got);
    Ok(buf)
}

#[tokio::test(flavor = "multi_thread")]
async fn port_change_keeps_sessions_and_moves_the_listener() {
    let server = start().await;
    let old = server.port();
    let mut events = server.admin.subscribe();
    let before = sftp(old).await;
    roundtrip(&before, "before.txt").await;

    let new = free_port();
    server.admin.change_port(new, true).await.unwrap();

    // The session opened on the old port keeps working.
    roundtrip(&before, "after.txt").await;
    // The old port is closed, the new one serves.
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", old))
            .await
            .is_err()
    );
    let after = sftp(new).await;
    roundtrip(&after, "new.txt").await;
    assert_eq!(server.port(), new);
    assert_eq!(server.saved_port(), new);

    let mut steps = Vec::new();
    loop {
        match events.try_recv().unwrap() {
            Event::PortStep { step, ok, port, .. } => {
                assert!(ok, "{step:?} failed");
                assert_eq!(port, new);
                steps.push(step);
            }
            Event::PortChanged { port } => {
                assert_eq!(port, new);
                break;
            }
            _ => {}
        }
    }
    use PortStep::*;
    assert_eq!(
        steps,
        [BindNew, FirewallBoth, SelfCheck, StopOld, FirewallNew]
    );

    // Same port again: nothing to do.
    server.admin.change_port(new, true).await.unwrap();
    assert_eq!(server.port(), new);
}

#[tokio::test(flavor = "multi_thread")]
async fn port_in_use_or_invalid_changes_nothing() {
    let server = start().await;
    let old = server.port();
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken_port = taken.local_addr().unwrap().port();

    let err = server
        .admin
        .change_port(taken_port, true)
        .await
        .unwrap_err();
    assert!(matches!(err, AdminError::Conflict(_)), "{err:?}");
    let err = server.admin.change_port(0, true).await.unwrap_err();
    assert!(matches!(err, AdminError::Invalid(_)), "{err:?}");

    assert_eq!(server.port(), old);
    assert_eq!(server.saved_port(), 0);
    roundtrip(&sftp(old).await, "still.txt").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn gate_closes_and_opens_without_touching_sessions() {
    let server = start().await;
    let port = server.port();
    let open = sftp(port).await;

    server.admin.set_gate(false).await.unwrap();
    assert!(!server.admin.status().gate_open);
    // New connections are dropped before the SSH banner; the running session goes on.
    assert!(login(port).await.is_err());
    assert_eq!(banner(port).await.unwrap(), b"");
    roundtrip(&open, "during.txt").await;

    // A port change works with the gate closed, and the gate stays closed.
    let new = free_port();
    server.admin.change_port(new, false).await.unwrap();
    assert!(login(new).await.is_err());
    assert!(!server.admin.status().gate_open);

    server.admin.set_gate(true).await.unwrap();
    assert!(server.admin.status().gate_open);
    assert_eq!(&banner(new).await.unwrap(), b"SSH-2.0-");
    roundtrip(&sftp(new).await, "reopened.txt").await;
    roundtrip(&open, "still.txt").await;
}
