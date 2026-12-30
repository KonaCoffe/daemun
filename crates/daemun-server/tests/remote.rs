//! M9: remote shares. An FTP server (libunftp, in process) and another Daemun server (as the
//! SFTP remote) are mounted into an account and used through a real SFTP client.

use std::sync::Arc;

use daemun_core::api::{AdminError, NewShare, NewUser, RunMode, ShareSecrets};
use daemun_core::config::{Config, DataDir};
use daemun_core::perm::Perm;
use daemun_core::remote::Opts;
use daemun_core::shares::ShareKind;
use daemun_core::users::Mount;
use daemun_server::admin::{AdminService, StartOptions};
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::SftpSession;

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
    port: u16,
    _data: tempfile::TempDir,
}

async fn start() -> Server {
    let data = tempfile::tempdir().unwrap();
    let dir = DataDir::new(data.path());
    let mut cfg = Config::default();
    cfg.server.listen_addr = "127.0.0.1".into();
    cfg.firewall.manage = false;
    cfg.web.enabled = false;
    cfg.save(&dir).unwrap();
    let admin = AdminService::start(StartOptions {
        dir,
        port: Some(0),
        run_mode: RunMode::Foreground,
    })
    .await
    .unwrap();
    let port = admin.status().port;
    Server {
        admin,
        port,
        _data: data,
    }
}

async fn add_user(s: &Server, name: &str, home: &std::path::Path, mounts: Vec<Mount>) {
    s.admin
        .add_user(NewUser {
            name: name.into(),
            password: "correct-horse".into(),
            home: home.to_path_buf(),
            perm: Perm::ALL,
            shell: false,
            quota: None,
            mounts,
            agents: Vec::new(),
            keys: Vec::new(),
            key_only: false,
        })
        .await
        .unwrap();
}

async fn sftp(port: u16, user: &str) -> (client::Handle<AcceptAny>, SftpSession) {
    let mut session = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    )
    .await
    .unwrap();
    assert!(
        session
            .authenticate_password(user, "correct-horse")
            .await
            .unwrap()
            .success()
    );
    let channel = session.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    let sftp = SftpSession::new(channel.into_stream()).await.unwrap();
    (session, sftp)
}

fn mount(path: &str, share: &str) -> Mount {
    Mount {
        path: path.into(),
        share: share.into(),
        sub: None,
        perm: Perm::ALL,
    }
}

fn opts<T: daemun_core::remote::Options>(pairs: &[(&str, toml::Value)]) -> Opts<T> {
    let table = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    Opts::from_table(table).unwrap()
}

/// Runs the same file operations through a remote mount at `/r`.
async fn exercise(sftp: &SftpSession, remote_root: &std::path::Path) {
    use tokio::io::AsyncWriteExt;

    // Bigger than one SFTP write, so the relay sees several in a row.
    let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let mut f = sftp.create("/r/data.bin").await.unwrap();
    f.write_all(&body).await.unwrap();
    f.shutdown().await.unwrap(); // close: the upload is confirmed here
    assert_eq!(std::fs::read(remote_root.join("data.bin")).unwrap(), body);
    assert_eq!(sftp.read("/r/data.bin").await.unwrap(), body);
    assert_eq!(
        sftp.metadata("/r/data.bin").await.unwrap().size,
        Some(body.len() as u64)
    );

    sftp.create_dir("/r/sub").await.unwrap();
    assert!(remote_root.join("sub").is_dir());
    sftp.rename("/r/data.bin", "/r/sub/moved.bin")
        .await
        .unwrap();
    assert!(remote_root.join("sub").join("moved.bin").is_file());

    let names: Vec<String> = sftp
        .read_dir("/r/sub")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["moved.bin"]);
    let root: Vec<String> = sftp
        .read_dir("/")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    assert!(root.contains(&"r".to_string()), "{root:?}");

    assert!(sftp.metadata("/r/nope").await.is_err());
    sftp.remove_file("/r/sub/moved.bin").await.unwrap();
    sftp.remove_dir("/r/sub").await.unwrap();
    assert!(!remote_root.join("sub").exists());

    // Moving between the remote share and the home is refused, not half done.
    sftp.write("/local.txt", b"x").await.unwrap();
    assert!(sftp.rename("/local.txt", "/r/local.txt").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn ftp_share_relays_files() {
    let ftp_root = tempfile::tempdir().unwrap();
    let root = ftp_root.path().to_path_buf();
    let server = libunftp::ServerBuilder::new(Box::new(move || {
        unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
    }))
    .passive_ports(50000..=50100)
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ftp_port = listener.local_addr().unwrap().port();
    tokio::spawn(server.listen_with_listener(listener));

    let s = start().await;
    let kind = ShareKind::Ftp(opts(&[
        ("host", "127.0.0.1".into()),
        ("port", i64::from(ftp_port).into()),
        ("tls", "none".into()),
    ]));
    s.admin
        .add_share(NewShare {
            name: "ftp".into(),
            kind,
            quota: None,
            allow_symlink_create: false,
            secrets: ShareSecrets {
                password: Some("anything".into()),
                ..Default::default()
            },
        })
        .await
        .unwrap();
    let report = s.admin.test_share("ftp").await.unwrap();
    assert!(report.ok, "{report:?}");

    // The password is saved sealed and never shown.
    let listed = s.admin.list_shares();
    assert!(listed[0].has_password);
    let ShareKind::Ftp(f) = &listed[0].kind else {
        panic!()
    };
    assert!(f.password.is_none());
    let shown = serde_json::to_string(&listed).unwrap();
    assert!(
        !shown.contains("anything") && !shown.contains("dpapi:"),
        "{shown}"
    );

    let home = tempfile::tempdir().unwrap();
    add_user(&s, "bob", home.path(), vec![mount("/r", "ftp")]).await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    exercise(&client, ftp_root.path()).await;

    // An open download survives an edit of another share (the mount table is rebuilt, the
    // remote mount and its pool are not).
    use tokio::io::AsyncReadExt;
    std::fs::write(ftp_root.path().join("long.bin"), vec![7u8; 200_000]).unwrap();
    let mut f = client.open("/r/long.bin").await.unwrap();
    let mut first = vec![0u8; 1000];
    f.read_exact(&mut first).await.unwrap();
    let other = tempfile::tempdir().unwrap();
    s.admin
        .add_share(NewShare {
            name: "other".into(),
            kind: ShareKind::Local {
                path: other.path().into(),
            },
            quota: None,
            allow_symlink_create: false,
            secrets: Default::default(),
        })
        .await
        .unwrap();
    let mut rest = Vec::new();
    f.read_to_end(&mut rest).await.unwrap();
    assert_eq!(first.len() + rest.len(), 200_000);

    follow_a_growing_log(&client, ftp_root.path()).await;
}

/// People following one log at once: a handle held open sees what is added (as
/// `tail -f` does), and everyone reads the same lines, whether or not their reads
/// were shared.
async fn follow_a_growing_log(client: &SftpSession, remote_root: &std::path::Path) {
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncSeekExt};

    let log = remote_root.join("equip.log");
    std::fs::write(&log, b"line 0\n").unwrap();
    let mut handles = Vec::new();
    for _ in 0..4 {
        let mut f = client.open("/r/equip.log").await.unwrap();
        let mut got = Vec::new();
        f.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"line 0\n");
        handles.push(f);
    }
    let mut expect = b"line 0\n".to_vec();
    for n in 1..=3 {
        let line = format!("line {n}\n");
        std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .unwrap()
            .write_all(line.as_bytes())
            .unwrap();
        expect.extend_from_slice(line.as_bytes());
        for f in &mut handles {
            // The client remembers end-of-file until a seek; on the wire every read
            // names its offset, as `tail -f` over SFTP sends it.
            f.seek(std::io::SeekFrom::Current(0)).await.unwrap();
            let mut more = Vec::new();
            f.read_to_end(&mut more).await.unwrap();
            assert_eq!(more, line.as_bytes());
        }
    }
    // Reading again from the start, and stat through the open handle, see it all.
    let f = &mut handles[0];
    f.seek(std::io::SeekFrom::Start(0)).await.unwrap();
    let mut all = Vec::new();
    f.read_to_end(&mut all).await.unwrap();
    assert_eq!(all, expect);
    assert_eq!(
        client.metadata("/r/equip.log").await.unwrap().size,
        Some(expect.len() as u64)
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn sftp_share_relays_after_trust() {
    // The remote: another Daemun server with an account whose home is the remote folder.
    let remote = start().await;
    let remote_home = tempfile::tempdir().unwrap();
    add_user(&remote, "carol", remote_home.path(), Vec::new()).await;
    let remote_key = remote.admin.status().host_key_fingerprint;

    let s = start().await;
    let kind = ShareKind::Sftp(opts(&[
        ("host", "127.0.0.1".into()),
        ("port", i64::from(remote.port).into()),
        ("user", "carol".into()),
    ]));
    s.admin
        .add_share(NewShare {
            name: "far".into(),
            kind,
            quota: None,
            allow_symlink_create: false,
            secrets: ShareSecrets {
                password: Some("correct-horse".into()),
                ..Default::default()
            },
        })
        .await
        .unwrap();

    // Not trusted yet: the test shows the key and sends nothing.
    let report = s.admin.test_share("far").await.unwrap();
    assert!(!report.ok);
    assert_eq!(report.host_key.as_deref(), Some(remote_key.as_str()));
    assert_eq!(report.steps[0].step, "host key");

    let home = tempfile::tempdir().unwrap();
    add_user(&s, "bob", home.path(), vec![mount("/r", "far")]).await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    assert!(client.read_dir("/r").await.is_err(), "untrusted remote");

    // A share can never trust this server's own key.
    let own = s.admin.status().host_key_fingerprint;
    assert!(matches!(
        s.admin.trust_share("far", &own).await,
        Err(AdminError::Invalid(_))
    ));
    // A wrong key is refused at connect time.
    s.admin
        .trust_share("far", "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA")
        .await
        .unwrap();
    let report = s.admin.test_share("far").await.unwrap();
    assert!(!report.ok);
    assert!(
        report.steps[0]
            .message
            .as_deref()
            .unwrap()
            .contains("changed")
    );

    s.admin.trust_share("far", &remote_key).await.unwrap();
    let report = s.admin.test_share("far").await.unwrap();
    assert!(report.ok, "{report:?}");
    exercise(&client, remote_home.path()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn ftps_share_needs_a_trusted_certificate() {
    let ftp_root = tempfile::tempdir().unwrap();
    let certs = tempfile::tempdir().unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert_file, key_file) = (certs.path().join("c.pem"), certs.path().join("k.pem"));
    std::fs::write(&cert_file, cert.cert.pem()).unwrap();
    std::fs::write(&key_file, cert.signing_key.serialize_pem()).unwrap();
    let pin = daemun_server::remote::tls::cert_fingerprint(cert.cert.der());

    let root = ftp_root.path().to_path_buf();
    let server = libunftp::ServerBuilder::new(Box::new(move || {
        unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
    }))
    .ftps(cert_file.clone(), key_file.clone())
    .passive_ports(50101..=50200)
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ftp_port = listener.local_addr().unwrap().port();
    tokio::spawn(server.listen_with_listener(listener));

    let s = start().await;
    let base = vec![
        ("host", toml::Value::from("127.0.0.1")),
        ("port", i64::from(ftp_port).into()),
        ("server_name", "localhost".into()),
    ];
    let add = |name: &str, extra: Option<(&'static str, toml::Value)>| {
        let mut pairs = base.clone();
        pairs.extend(extra);
        NewShare {
            name: name.into(),
            kind: ShareKind::Ftp(opts(&pairs)),
            quota: None,
            allow_symlink_create: false,
            secrets: Default::default(),
        }
    };
    // A self-signed certificate is not trusted by the system: the connection fails in TLS.
    s.admin.add_share(add("untrusted", None)).await.unwrap();
    let report = s.admin.test_share("untrusted").await.unwrap();
    assert!(!report.ok);
    let msg = report.steps[0].message.clone().unwrap();
    assert!(msg.contains("TLS"), "{msg}");
    // The test shows the certificate it refused; trusting it is enough.
    assert_eq!(report.steps[0].step, "certificate");
    assert_eq!(report.certificate.as_deref(), Some(pin.as_str()));
    s.admin.trust_share("untrusted", &pin).await.unwrap();
    let report = s.admin.test_share("untrusted").await.unwrap();
    assert!(report.ok && report.certificate.is_none(), "{report:?}");

    // Another pin, or a CA that did not sign it: refused, shown, and replaced by trust.
    let other = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let ca_file = certs.path().join("ca.pem");
    std::fs::write(&ca_file, other.cert.pem()).unwrap();
    let wrong_pin = daemun_server::remote::tls::cert_fingerprint(other.cert.der());
    let ca = ca_file.to_str().unwrap();
    for (name, extra) in [
        ("wrong-pin", ("pin_sha256", wrong_pin.into())),
        ("wrong-ca", ("ca", ca.into())),
    ] {
        s.admin.add_share(add(name, Some(extra))).await.unwrap();
        let report = s.admin.test_share(name).await.unwrap();
        assert!(!report.ok);
        assert_eq!(report.certificate.as_deref(), Some(pin.as_str()), "{name}");
        s.admin.trust_share(name, &pin).await.unwrap();
        let report = s.admin.test_share(name).await.unwrap();
        assert!(report.ok, "{name}: {report:?}");
    }
    assert!(s.admin.trust_share("wrong-ca", "SHA256:abc").await.is_err());
    assert!(s.admin.trust_share("wrong-ca", " ").await.is_err());

    // Pinned, it works, and the data connection is protected too.
    s.admin
        .add_share(add("pinned", Some(("pin_sha256", pin.into()))))
        .await
        .unwrap();
    let report = s.admin.test_share("pinned").await.unwrap();
    assert!(report.ok, "{report:?}");
    let home = tempfile::tempdir().unwrap();
    add_user(&s, "bob", home.path(), vec![mount("/r", "pinned")]).await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    exercise(&client, ftp_root.path()).await;

    // Several downloads at once take several connections; each data connection must
    // resume its own control connection's TLS session, which libunftp checks.
    for i in 0..6 {
        std::fs::write(
            ftp_root.path().join(format!("p{i}.bin")),
            vec![i as u8; 100_000],
        )
        .unwrap();
    }
    let client = std::sync::Arc::new(client);
    let reads: Vec<_> = (0..6)
        .map(|i| {
            let c = client.clone();
            tokio::spawn(async move { c.read(format!("/r/p{i}.bin")).await })
        })
        .collect();
    for (i, r) in reads.into_iter().enumerate() {
        assert_eq!(r.await.unwrap().unwrap(), vec![i as u8; 100_000]);
    }
    assert_eq!(client.read_dir("/r").await.unwrap().count(), 6);
}

/// An in-process FTP server on `port` (0 picks one), serving `root`.
async fn ftp_server(root: std::path::PathBuf, port: u16) -> (u16, tokio::task::JoinHandle<()>) {
    let server = libunftp::ServerBuilder::new(Box::new(move || {
        unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
    }))
    .passive_ports(50101..=50200)
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let _ = server.listen_with_listener(listener).await;
    });
    (port, task)
}

async fn wait_for_state(s: &Server, share: &str, want: daemun_core::api::HealthState) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        let health = s
            .admin
            .list_shares()
            .into_iter()
            .find(|i| i.name == share)
            .and_then(|i| i.health)
            .unwrap();
        if health.state == want {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "{share} stayed {health:?}, wanted {want:?}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_remote_fails_fast_and_comes_back() {
    use daemun_core::api::HealthState;

    let ftp_root = tempfile::tempdir().unwrap();
    std::fs::write(ftp_root.path().join("a.txt"), b"a").unwrap();
    let (ftp_port, ftp) = ftp_server(ftp_root.path().into(), 0).await;
    let s = start().await;
    for (name, reconnect) in [("auto", "auto"), ("man", "manual")] {
        let kind = ShareKind::Ftp(opts(&[
            ("host", "127.0.0.1".into()),
            ("port", i64::from(ftp_port).into()),
            ("tls", "none".into()),
            ("retries", 0.into()),
            ("retry_delay", "1s".into()),
            ("retry_max", "1s".into()),
            ("connect_timeout", "2s".into()),
            // Every operation connects anew, so a stopped server shows at once.
            ("idle_timeout", "0s".into()),
            ("list_cache", "0s".into()),
            ("reconnect", reconnect.into()),
        ]));
        s.admin
            .add_share(NewShare {
                name: name.into(),
                kind,
                quota: None,
                allow_symlink_create: false,
                secrets: Default::default(),
            })
            .await
            .unwrap();
    }
    let home = tempfile::tempdir().unwrap();
    add_user(
        &s,
        "bob",
        home.path(),
        vec![mount("/auto", "auto"), mount("/man", "man")],
    )
    .await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    let idle = s.admin.list_shares()[0].health.clone().unwrap();
    assert_eq!(idle.state, HealthState::Idle);
    for dir in ["/auto", "/man"] {
        assert_eq!(client.read_dir(dir).await.unwrap().count(), 1);
    }
    wait_for_state(&s, "auto", HealthState::Connected).await;

    ftp.abort();
    let _ = ftp.await;
    for dir in ["/auto", "/man"] {
        assert!(client.read_dir(dir).await.is_err());
    }
    wait_for_state(&s, "auto", HealthState::Failed).await;
    wait_for_state(&s, "man", HealthState::Disabled).await;
    // While it is down, operations fail at once instead of waiting on the network.
    let t = std::time::Instant::now();
    let err = client.read_dir("/man").await.err().unwrap().to_string();
    assert!(
        t.elapsed() < std::time::Duration::from_millis(500),
        "{:?}",
        t.elapsed()
    );
    assert!(err.contains("reconnect it from the console"), "{err}");
    // The mount point itself still answers.
    assert!(client.metadata("/man").await.unwrap().is_dir());

    // Back up: the automatic share recovers by itself, the manual one waits for an admin.
    let (_, ftp) = ftp_server(ftp_root.path().into(), ftp_port).await;
    wait_for_state(&s, "auto", HealthState::Connected).await;
    assert_eq!(client.read_dir("/auto").await.unwrap().count(), 1);
    tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
    wait_for_state(&s, "man", HealthState::Disabled).await;
    let after = s.admin.reconnect_share("man").await.unwrap();
    assert_eq!(after.state, HealthState::Connected, "{after:?}");
    assert_eq!(client.read_dir("/man").await.unwrap().count(), 1);
    assert!(matches!(
        s.admin.reconnect_share("nope").await,
        Err(AdminError::NotFound(_))
    ));
    ftp.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_accepts_and_says_nothing_does_not_hang_the_share() {
    use daemun_core::api::HealthState;

    let ftp_root = tempfile::tempdir().unwrap();
    let (ftp_port, ftp) = ftp_server(ftp_root.path().into(), 0).await;
    let s = start().await;
    let kind = ShareKind::Ftp(opts(&[
        ("host", "127.0.0.1".into()),
        ("port", i64::from(ftp_port).into()),
        ("tls", "none".into()),
        ("retries", 0.into()),
        ("retry_delay", "1s".into()),
        ("retry_max", "1s".into()),
        ("connect_timeout", "1s".into()),
        ("command_timeout", "1s".into()),
        ("idle_timeout", "0s".into()),
        ("list_cache", "0s".into()),
    ]));
    s.admin
        .add_share(NewShare {
            name: "ftp".into(),
            kind,
            quota: None,
            allow_symlink_create: false,
            secrets: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(
        s.admin.reconnect_share("ftp").await.unwrap().state,
        HealthState::Connected
    );

    // Something else now holds the port: it takes connections and never writes.
    ftp.abort();
    let _ = ftp.await;
    let silent = tokio::net::TcpListener::bind(("127.0.0.1", ftp_port))
        .await
        .unwrap();
    let hold = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((sock, _)) = silent.accept().await {
            held.push(sock);
        }
    });
    let home = tempfile::tempdir().unwrap();
    add_user(&s, "bob", home.path(), vec![mount("/r", "ftp")]).await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    let t = std::time::Instant::now();
    assert!(client.read_dir("/r").await.is_err());
    assert!(
        t.elapsed() < std::time::Duration::from_secs(10),
        "{:?}",
        t.elapsed()
    );
    wait_for_state(&s, "ftp", HealthState::Failed).await;
    // The background retries each end too: some cycles later it is failed again, not
    // stuck connecting.
    tokio::time::sleep(std::time::Duration::from_secs(9)).await;
    let mut states = Vec::new();
    for _ in 0..30 {
        states.push(s.admin.list_shares()[0].health.clone().unwrap().state);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert!(states.contains(&HealthState::Failed), "{states:?}");
    hold.abort();
}

/// libunftp speaks explicit TLS only. This puts implicit TLS in front of it: TLS from the first
/// byte towards the client, `AUTH TLS` towards libunftp. Data connections go straight to
/// libunftp, which protects them only after `PROT P`. Listings after `EPSV` get the 425 of
/// servers that answer `EPSV` but only honour `PASV`.
async fn implicit_front(backend: u16, cert: &rcgen::CertifiedKey<rcgen::KeyPair>) -> u16 {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio_rustls::rustls::pki_types::{PrivateKeyDer, ServerName};
    use tokio_rustls::rustls::{ClientConfig, RootCertStore, ServerConfig};

    let der = cert.cert.der().clone();
    let key = PrivateKeyDer::try_from(cert.signing_key.serialize_der()).unwrap();
    #[allow(deprecated)]
    let ring = Arc::new(tokio_rustls::rustls::crypto::ring::default_provider());
    let server = ServerConfig::builder_with_provider(ring.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![der.clone()], key)
        .unwrap();
    let mut roots = RootCertStore::empty();
    roots.add(der).unwrap();
    let client = ClientConfig::builder_with_provider(ring)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server));
    let connector = tokio_rustls::TlsConnector::from(Arc::new(client));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            let (acceptor, connector) = (acceptor.clone(), connector.clone());
            tokio::spawn(async move {
                let front = acceptor.accept(tcp).await?;
                let mut back =
                    BufReader::new(tokio::net::TcpStream::connect(("127.0.0.1", backend)).await?);
                let (mut welcome, mut line) = (String::new(), String::new());
                back.read_line(&mut welcome).await?;
                back.write_all(b"AUTH TLS\r\n").await?;
                back.read_line(&mut line).await?;
                assert!(line.starts_with("234"), "{line}");
                let name = ServerName::try_from("localhost").unwrap();
                let back = connector.connect(name, back.into_inner()).await?;
                let (from_client, mut to_client) = tokio::io::split(front);
                let (from_server, mut to_server) = tokio::io::split(back);
                let mut commands = BufReader::new(from_client).lines();
                let mut replies = BufReader::new(from_server).lines();
                to_client.write_all(welcome.as_bytes()).await?;
                let mut epsv = false;
                loop {
                    to_client.flush().await?;
                    to_server.flush().await?;
                    tokio::select! {
                        c = commands.next_line() => {
                            let Some(c) = c? else { break };
                            if epsv && (c.starts_with("MLSD") || c.starts_with("LIST")) {
                                let no = "425 Use PORT, PASV or EPSV first\r\n";
                                to_client.write_all(no.as_bytes()).await?;
                                continue;
                            }
                            epsv = c.starts_with("EPSV") || (epsv && !c.starts_with("PASV"));
                            to_server.write_all(format!("{c}\r\n").as_bytes()).await?;
                        }
                        r = replies.next_line() => {
                            let Some(r) = r? else { break };
                            to_client.write_all(format!("{r}\r\n").as_bytes()).await?;
                        }
                    }
                }
                std::io::Result::Ok(())
            });
        }
    });
    port
}

/// A certificate for `localhost` that began and ends this many days from now.
fn cert_for(from: i64, to: i64) -> (rcgen::Certificate, rcgen::KeyPair) {
    let day = |d: i64| {
        let span = std::time::Duration::from_secs(d.unsigned_abs() * 24 * 3600);
        let now = std::time::SystemTime::now();
        if d < 0 { now - span } else { now + span }
    };
    let mut params = rcgen::CertificateParams::new(vec!["localhost".into()]).unwrap();
    params.not_before = day(from).into();
    params.not_after = day(to).into();
    let key = rcgen::KeyPair::generate().unwrap();
    (params.self_signed(&key).unwrap(), key)
}

/// An FTPS server with that certificate; `port` 0 picks one.
async fn ftps_server(
    root: &std::path::Path,
    port: u16,
    (cert, key): &(rcgen::Certificate, rcgen::KeyPair),
) -> (u16, tokio::task::JoinHandle<()>) {
    let files = tempfile::tempdir().unwrap();
    let (c, k) = (files.path().join("c.pem"), files.path().join("k.pem"));
    std::fs::write(&c, cert.pem()).unwrap();
    std::fs::write(&k, key.serialize_pem()).unwrap();
    let root = root.to_path_buf();
    let server = libunftp::ServerBuilder::new(Box::new(move || {
        unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
    }))
    .ftps(c, k)
    .passive_ports(50401..=50500)
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port))
        .await
        .unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let _files = files;
        let _ = server.listen_with_listener(listener).await;
    });
    (port, task)
}

/// `pin_renew` follows the server to a new certificate, however long the pinned one had left;
/// without it, or before a first one is pinned, a certificate waits for an administrator.
#[tokio::test(flavor = "multi_thread")]
async fn a_pin_renews_itself_only_when_asked() {
    use daemun_server::remote::tls::cert_fingerprint;
    let ftp_root = tempfile::tempdir().unwrap();
    let s = start().await;
    let pin_of = |name: &str| {
        let list = s.admin.list_shares();
        let share = list.iter().find(|x| x.name == name).unwrap();
        match &share.kind {
            ShareKind::Ftp(f) => f.pin_sha256.clone().unwrap(),
            _ => unreachable!(),
        }
    };
    let ending = cert_for(-360, 5);
    let lasting = cert_for(-10, 300);
    let renewed = cert_for(-1, 400);
    let new = cert_fingerprint(renewed.0.der());

    for (name, old, renew, follows) in [
        ("ending", &ending, true, true),
        ("lasting", &lasting, true, true),
        ("not-asked", &ending, false, false),
    ] {
        let pin = cert_fingerprint(old.0.der());
        let (port, server) = ftps_server(ftp_root.path(), 0, old).await;
        s.admin
            .add_share(NewShare {
                name: name.into(),
                kind: ShareKind::Ftp(opts(&[
                    ("host", toml::Value::from("127.0.0.1")),
                    ("port", i64::from(port).into()),
                    ("pin_sha256", pin.clone().into()),
                    ("pin_renew", renew.into()),
                ])),
                quota: None,
                allow_symlink_create: false,
                secrets: Default::default(),
            })
            .await
            .unwrap();
        let report = s.admin.test_share(name).await.unwrap();
        assert!(report.ok, "{name}: {report:?}");
        server.abort();
        let _ = server.await;

        let (_, server) = ftps_server(ftp_root.path(), port, &renewed).await;
        let health = s.admin.reconnect_share(name).await.unwrap();
        if follows {
            use daemun_core::api::HealthState::Connected;
            assert_eq!(health.state, Connected, "{name}: {health:?}");
            assert_eq!(pin_of(name), new);
            // Nothing still trying the old pin reports the share down afterwards.
            let mut events = s.admin.subscribe();
            let late = tokio::time::timeout(std::time::Duration::from_secs(8), async {
                loop {
                    if let Ok(daemun_core::api::Event::ShareHealth { health, .. }) =
                        events.recv().await
                        && health.state != Connected
                    {
                        break health;
                    }
                }
            });
            assert!(late.await.is_err(), "{name}");
        } else {
            tokio::time::sleep(std::time::Duration::from_millis(2500)).await;
            assert_eq!(pin_of(name), pin, "{name}");
            let report = s.admin.test_share(name).await.unwrap();
            assert!(!report.ok);
            assert_eq!(report.certificate.as_deref(), Some(new.as_str()), "{name}");
        }
        server.abort();
        let _ = server.await;
    }

    // Nothing pinned yet: the first certificate is never trusted by itself.
    let (port, server) = ftps_server(ftp_root.path(), 0, &ending).await;
    s.admin
        .add_share(NewShare {
            name: "first".into(),
            kind: ShareKind::Ftp(opts(&[
                ("host", toml::Value::from("127.0.0.1")),
                ("port", i64::from(port).into()),
                ("pin_renew", true.into()),
                ("retries", 0.into()),
            ])),
            quota: None,
            allow_symlink_create: false,
            secrets: Default::default(),
        })
        .await
        .unwrap();
    assert!(!s.admin.test_share("first").await.unwrap().ok);
    server.abort();
    let _ = server.await;

    // Nobody asks: a user's request meets the new certificate, and the share follows by itself.
    let home = tempfile::tempdir().unwrap();
    add_user(&s, "u", home.path(), vec![mount("plant", "ending")]).await;
    let again = cert_for(-1, 500);
    let port = match &s
        .admin
        .list_shares()
        .iter()
        .find(|x| x.name == "ending")
        .unwrap()
        .kind
    {
        ShareKind::Ftp(f) => f.port(),
        _ => unreachable!(),
    };
    let (_, server) = ftps_server(ftp_root.path(), port, &again).await;
    let (_session, client) = sftp(s.port, "u").await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while client.read_dir("/plant").await.is_err() {
        assert!(std::time::Instant::now() < deadline, "never followed");
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    }
    assert_eq!(pin_of("ending"), cert_fingerprint(again.0.der()));
    server.abort();
    let _ = server.await;

    // `share test` follows too, and says so by passing.
    let (port, server) = ftps_server(ftp_root.path(), 0, &ending).await;
    s.admin
        .add_share(NewShare {
            name: "tested".into(),
            kind: ShareKind::Ftp(opts(&[
                ("host", toml::Value::from("127.0.0.1")),
                ("port", i64::from(port).into()),
                ("pin_sha256", cert_fingerprint(ending.0.der()).into()),
                ("pin_renew", true.into()),
                ("retries", 0.into()),
            ])),
            quota: None,
            allow_symlink_create: false,
            secrets: Default::default(),
        })
        .await
        .unwrap();
    assert!(s.admin.test_share("tested").await.unwrap().ok);
    server.abort();
    let _ = server.await;
    let (_, server) = ftps_server(ftp_root.path(), port, &renewed).await;
    let report = s.admin.test_share("tested").await.unwrap();
    assert!(report.ok, "{report:?}");
    assert_eq!(pin_of("tested"), new);
    server.abort();
}

/// The data connections of an implicit FTPS server are protected only once asked for, and
/// `EPSV` gives way to `PASV`.
#[tokio::test(flavor = "multi_thread")]
async fn implicit_ftps_share_lists_and_copies() {
    let ftp_root = tempfile::tempdir().unwrap();
    let certs = tempfile::tempdir().unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert_file, key_file) = (certs.path().join("c.pem"), certs.path().join("k.pem"));
    std::fs::write(&cert_file, cert.cert.pem()).unwrap();
    std::fs::write(&key_file, cert.signing_key.serialize_pem()).unwrap();
    let root = ftp_root.path().to_path_buf();
    let server = libunftp::ServerBuilder::new(Box::new(move || {
        unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
    }))
    .ftps(cert_file, key_file)
    // The front ends the client's TLS session, so there is none to resume.
    .ftps_session_reuse(libunftp::options::FtpsSessionReuse::Optional)
    .passive_ports(50301..=50400)
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let backend = listener.local_addr().unwrap().port();
    tokio::spawn(server.listen_with_listener(listener));
    let port = implicit_front(backend, &cert).await;

    let s = start().await;
    let pin = daemun_server::remote::tls::cert_fingerprint(cert.cert.der());
    s.admin
        .add_share(NewShare {
            name: "implicit".into(),
            kind: ShareKind::Ftp(opts(&[
                ("host", toml::Value::from("127.0.0.1")),
                ("port", i64::from(port).into()),
                ("tls", "implicit".into()),
                ("pin_sha256", pin.into()),
            ])),
            quota: None,
            allow_symlink_create: false,
            secrets: Default::default(),
        })
        .await
        .unwrap();
    let report = s.admin.test_share("implicit").await.unwrap();
    assert!(report.ok, "{report:?}");
    let home = tempfile::tempdir().unwrap();
    add_user(&s, "bob", home.path(), vec![mount("/r", "implicit")]).await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    exercise(&client, ftp_root.path()).await;
}

/// `tls = explicit_if_available` goes without TLS only where the server turns `AUTH TLS` down:
/// not over a certificate it does not trust, and not once the share trusts a certificate.
#[tokio::test(flavor = "multi_thread")]
async fn plain_ftp_only_from_a_server_without_tls() {
    let ftp_root = tempfile::tempdir().unwrap();
    let certs = tempfile::tempdir().unwrap();
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let (cert_file, key_file) = (certs.path().join("c.pem"), certs.path().join("k.pem"));
    std::fs::write(&cert_file, cert.cert.pem()).unwrap();
    std::fs::write(&key_file, cert.signing_key.serialize_pem()).unwrap();
    let pin = daemun_server::remote::tls::cert_fingerprint(cert.cert.der());
    let root = ftp_root.path().to_path_buf();
    let server = libunftp::ServerBuilder::new(Box::new(move || {
        unftp_sbe_fs::Filesystem::new(root.clone()).unwrap()
    }))
    .ftps(cert_file, key_file)
    .passive_ports(50401..=50500)
    .build()
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let with_tls = listener.local_addr().unwrap().port();
    tokio::spawn(server.listen_with_listener(listener));
    let (without_tls, _ftp) = ftp_server(ftp_root.path().into(), 0).await;

    let s = start().await;
    let test = async |name: &str, port: u16, tls: &str, pin: Option<&str>| {
        let mut pairs = vec![
            ("host", toml::Value::from("127.0.0.1")),
            ("port", i64::from(port).into()),
            ("tls", tls.into()),
        ];
        pairs.extend(pin.map(|p| ("pin_sha256", p.into())));
        s.admin
            .add_share(NewShare {
                name: name.into(),
                kind: ShareKind::Ftp(opts(&pairs)),
                quota: None,
                allow_symlink_create: false,
                secrets: Default::default(),
            })
            .await
            .unwrap();
        s.admin.test_share(name).await.unwrap()
    };
    let maybe = "explicit_if_available";
    let r = test("plain", without_tls, maybe, None).await;
    assert!(r.ok, "{r:?}");
    assert!(!test("required", without_tls, "explicit", None).await.ok);
    let r = test("secure", with_tls, maybe, Some(&pin)).await;
    assert!(r.ok, "{r:?}");

    let r = test("untrusted", with_tls, maybe, None).await;
    assert!(!r.ok);
    assert_eq!(r.certificate.as_deref(), Some(pin.as_str()));
    let r = test("stripped", without_tls, maybe, Some(&pin)).await;
    assert!(!r.ok);
    let msg = r.steps[0].message.clone().unwrap();
    assert!(msg.contains("no longer offers"), "{msg}");
}

/// A plain FTP server that answers a listing of `/empty` and `/locked` with 550, as some do for
/// a folder without files and for one they cannot read. `CWD` works for both.
async fn refusing_ftp() -> u16 {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (from, mut to) = tcp.split();
                let mut commands = BufReader::new(from).lines();
                to.write_all(b"220 ready\r\n").await?;
                let mut data: Option<tokio::net::TcpListener> = None;
                while let Some(line) = commands.next_line().await? {
                    let (verb, arg) = line.split_once(' ').unwrap_or((&line, ""));
                    let reply = match (verb, arg) {
                        ("USER", _) => "331 password".into(),
                        ("PASS", _) => "230 in".into(),
                        ("FEAT", _) => "211-Features:\r\n UTF8\r\n211 End".into(),
                        ("PASV", _) => {
                            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
                            let p = l.local_addr()?.port();
                            data = Some(l);
                            format!("227 ok (127,0,0,1,{},{})", p >> 8, p & 255)
                        }
                        ("LIST", "/") => {
                            to.write_all(b"150 here\r\n").await?;
                            let (mut d, _) = data.take().unwrap().accept().await?;
                            for name in ["empty", "locked"] {
                                let line = format!("drwxr-xr-x 2 a a 0 Dec 01 10:00 {name}\r\n");
                                d.write_all(line.as_bytes()).await?;
                            }
                            d.shutdown().await?;
                            "226 done".into()
                        }
                        ("LIST", "/empty") => "550 No files found".into(),
                        ("LIST", "/locked") => "550 Failed to open directory".into(),
                        ("LIST", _) => "550 No such file or directory".into(),
                        ("CWD", "/" | "/empty" | "/locked") => "250 ok".into(),
                        ("TYPE" | "NOOP" | "OPTS", _) => "200 ok".into(),
                        _ => "550 no".to_string(),
                    };
                    to.write_all(format!("{reply}\r\n").as_bytes()).await?;
                }
                std::io::Result::Ok(())
            });
        }
    });
    port
}

/// A folder the server calls empty with an error is empty, one it cannot read says why, and
/// only one that is not there is missing.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_ftp_listing_is_not_always_a_missing_folder() {
    let port = refusing_ftp().await;
    let s = start().await;
    let add = async |name: &str, root: &str| {
        s.admin
            .add_share(NewShare {
                name: name.into(),
                kind: ShareKind::Ftp(opts(&[
                    ("host", toml::Value::from("127.0.0.1")),
                    ("port", i64::from(port).into()),
                    ("tls", "none".into()),
                    ("passive_cmd", "pasv".into()),
                    ("root", root.into()),
                ])),
                quota: None,
                allow_symlink_create: false,
                secrets: Default::default(),
            })
            .await
            .unwrap();
    };
    add("picky", "/").await;
    let home = tempfile::tempdir().unwrap();
    add_user(&s, "bob", home.path(), vec![mount("/r", "picky")]).await;
    let (_ssh, client) = sftp(s.port, "bob").await;
    assert_eq!(client.read_dir("/r").await.unwrap().count(), 2);
    assert_eq!(client.read_dir("/r/empty").await.unwrap().count(), 0);
    let e = client.read_dir("/r/locked").await.err().unwrap();
    assert!(e.to_string().contains("Failed to open directory"), "{e}");
    let e = client.read_dir("/r/missing").await.err().unwrap();
    assert!(e.to_string().contains("no such file or folder"), "{e}");

    add("astray", "/nowhere").await;
    let r = s.admin.test_share("astray").await.unwrap();
    let list = r.steps.iter().find(|s| s.step == "list").unwrap();
    let msg = list.message.clone().unwrap();
    assert!(msg.contains("no folder '/nowhere'"), "{msg}");
}
