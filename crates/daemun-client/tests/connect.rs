//! Host key checks and logins (docs/DESIGN.md §27.2).

mod common;

use std::sync::Arc;

use common::{PASSWORD, options, server};
use daemun_client::HostKeyPolicy::{AcceptNew, Strict};
use daemun_client::{Error, connect};
use ring::hmac;
use russh::keys::ssh_encoding::base64::{Base64, Encoding};
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, EcdsaCurve, PrivateKey, PublicKey};
use russh::server::{self, Auth, Response, VerifiedPublicKey};
use russh::{MethodKind, MethodSet, Preferred, kex};

#[tokio::test(flavor = "multi_thread")]
async fn a_new_server_is_refused_until_its_key_is_remembered() {
    let server = server(false).await;
    let refused = connect(&server.options(Strict, PASSWORD)).await.err();
    assert!(
        matches!(refused, Some(Error::HostKeyUnknown { .. })),
        "{refused:?}"
    );
    assert!(!server.known_hosts().exists());

    connect(&server.options(AcceptNew, PASSWORD)).await.unwrap();
    connect(&server.options(Strict, PASSWORD)).await.unwrap();
    let recorded = std::fs::read_to_string(server.known_hosts()).unwrap();
    assert_eq!(recorded.matches("ssh-ed25519").count(), 1, "{recorded}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_key_is_refused_by_every_policy() {
    let server = server(false).await;
    std::fs::create_dir(server.home.path().join(".ssh")).unwrap();
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let name = format!("[127.0.0.1]:{}", server.port);
    let records = [
        format!("{name} {}\n", other.public_key().to_openssh().unwrap()),
        // Of another type: the server's Ed25519 key is then no less of a change.
        format!("# a comment\n{name} {RSA}\n"),
        format!("{name} {ECDSA}\n"),
        // With OpenSSH's HashKnownHosts.
        format!("{} {RSA}\n", hashed(&name)),
    ];
    for record in records {
        for policy in [AcceptNew, Strict] {
            std::fs::write(server.known_hosts(), &record).unwrap();
            let refused = connect(&server.options(policy, PASSWORD)).await.err();
            assert!(
                matches!(refused, Some(Error::HostKeyChanged { .. })),
                "{record} {policy:?}: {refused:?}"
            );
            assert_eq!(
                std::fs::read_to_string(server.known_hosts()).unwrap(),
                record
            );
        }
    }
}

/// `|1|salt|HMAC-SHA1(salt, name)`.
fn hashed(name: &str) -> String {
    let salt = [7; 20];
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &salt);
    let hash = hmac::sign(&key, name.as_bytes());
    let base64 = Base64::encode_string;
    format!("|1|{}|{}", base64(&salt), base64(hash.as_ref()))
}

const RSA: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQC5K9D2bvrOFEHibQFQo9/XuXBxyPspDVC2x7rcA6o/9Vgi2oQfy6evE+iBc0GCtwISb9xwtlmzITeqCncNFCSSq8mFno7xUE+xfGNl6xEKqgU0JzPL4x/RH9Ca9Gem7n7gMMvPSnu+uxFlb2OL9z3wrPF5SidaCSmVBoIFgs3zvlZ15Rgwa1vUwt80ISPXvuOBmXcLO20tErey7p1ySjBdxdi/WA9M9kDAlvj0njejVCFXv7XN3Be+4UzrO5gd271kdIqKvqTV1c4RPf9T4tYbmh8CjyjFRa//u+zqHsx5qPCRR4gE5Zi0P7AZhG9WnG+PufI6ha2D6ObRfqd2ewP5";
const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBEmKSENjQEezOmxkZMy7opKgwFB9nkt5YRrYMjNuG5N87uRgg6CLrbo5wAdT/y6v0mKV0U2w0WZ2YB/++Tpockg=";

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_password_fails_the_login() {
    let server = server(false).await;
    let failed = connect(&server.options(AcceptNew, "wrong-horse"))
        .await
        .err();
    assert!(matches!(failed, Some(Error::Login { .. })), "{failed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_listening_is_a_connection_error() {
    let home = tempfile::tempdir().unwrap();
    let port = {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        free.local_addr().unwrap().port()
    };
    let failed = connect(&options(port, home.path(), AcceptNew, PASSWORD))
        .await
        .err();
    assert!(matches!(failed, Some(Error::Connect { .. })), "{failed:?}");
}

/// A server that is not Daemun: it takes one key, or asks for the password itself.
#[derive(Clone)]
struct Other {
    key: Option<PublicKey>,
}

impl server::Handler for Other {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        _: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(match &self.key {
            Some(k) if k.key_data() == key.public_key.key_data() => Auth::Accept,
            _ => Auth::reject(),
        })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        _: &str,
        _: &str,
        response: Option<Response<'a>>,
    ) -> Result<Auth, Self::Error> {
        Ok(match response {
            None => Auth::Partial {
                name: "".into(),
                instructions: "".into(),
                prompts: vec![("Password: ".into(), false)].into(),
            },
            Some(mut answers) => match answers.next().as_deref() {
                Some(answer) if answer == PASSWORD.as_bytes() => Auth::Accept,
                _ => Auth::reject(),
            },
        })
    }
}

/// Starts one with a fresh Ed25519 host key and russh's usual algorithms.
async fn other(method: MethodKind, key: Option<PublicKey>) -> u16 {
    other_with(Algorithm::Ed25519, Preferred::DEFAULT, method, key).await
}

async fn other_with(
    host_key: Algorithm,
    preferred: Preferred,
    method: MethodKind,
    key: Option<PublicKey>,
) -> u16 {
    let config = Arc::new(server::Config {
        methods: MethodSet::from(&[method][..]),
        auth_rejection_time: std::time::Duration::ZERO,
        keys: vec![PrivateKey::random(&mut rand::rng(), host_key).unwrap()],
        preferred,
        ..Default::default()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            let session = server::run_stream(config.clone(), tcp, Other { key: key.clone() });
            tokio::spawn(async move { session.await?.await });
        }
    });
    port
}

/// Servers without Curve25519 or an Ed25519 key, as older systems and devices are.
#[tokio::test(flavor = "multi_thread")]
async fn older_servers_are_reached_without_sha1() {
    let ecdsa = Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    };
    let key = PrivateKey::random(&mut rand::rng(), ecdsa.clone()).unwrap();
    let home = tempfile::tempdir().unwrap();
    let file = home.path().join("ecdsa");
    key.write_openssh_file(&file, LineEnding::LF).unwrap();
    let login = |kex: kex::Name| {
        let preferred = Preferred {
            kex: vec![kex].into(),
            ..Preferred::DEFAULT
        };
        let key = Some(key.public_key().clone());
        let server = other_with(ecdsa.clone(), preferred, MethodKind::PublicKey, key);
        let (home, file) = (home.path(), file.clone());
        async move {
            let mut opts = options(server.await, home, AcceptNew, PASSWORD);
            opts.keys = vec![file];
            connect(&opts).await.map(drop)
        }
    };
    for kex in [
        kex::ECDH_SHA2_NISTP256,
        kex::ECDH_SHA2_NISTP521,
        kex::DH_G14_SHA256,
        kex::DH_G16_SHA512,
        kex::DH_GEX_SHA256,
    ] {
        let end = login(kex).await;
        assert!(end.is_ok(), "{kex:?}: {end:?}");
    }
    let end = login(kex::DH_G14_SHA1).await;
    let no_common = |e: &Error| matches!(e, Error::Ssh(russh::Error::NoCommonAlgo { .. }));
    assert!(end.as_ref().is_err_and(no_common), "{end:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_key_logs_in_where_the_server_knows_it() {
    let home = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let port = other(MethodKind::PublicKey, Some(key.public_key().clone())).await;
    let mut opts = options(port, home.path(), AcceptNew, PASSWORD);
    let failed = connect(&opts).await.err();
    assert!(matches!(failed, Some(Error::Login { .. })), "{failed:?}");

    let file = home.path().join("my key");
    key.write_openssh_file(&file, LineEnding::LF).unwrap();
    opts.keys = vec![file.clone()];
    connect(&opts).await.unwrap();

    // The default place needs no option.
    std::fs::rename(file, opts.ssh_dir.join("id_ed25519")).unwrap();
    opts.keys = Vec::new();
    connect(&opts).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_asks_for_the_password_itself_gets_it() {
    let home = tempfile::tempdir().unwrap();
    let port = other(MethodKind::KeyboardInteractive, None).await;
    connect(&options(port, home.path(), AcceptNew, PASSWORD))
        .await
        .unwrap();
    let failed = connect(&options(port, home.path(), AcceptNew, "wrong-horse"))
        .await
        .err();
    assert!(matches!(failed, Some(Error::Login { .. })), "{failed:?}");
}
