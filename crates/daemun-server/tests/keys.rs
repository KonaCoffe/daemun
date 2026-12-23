//! Logging in with an account's SSH keys, the limit on wrong passwords, and what the audit
//! log says about both (docs/DESIGN.md §8.2, §13, §15.2).

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use daemun_core::api::{AuditEntry, AuditQuery, NewUser, RunMode, UserPatch};
use daemun_core::config::{Config, DataDir};
use daemun_core::perm::Perm;
use daemun_server::admin::{AdminService, StartOptions};
use daemun_server::audit::{AuditLayer, AuditLog, acting};
use russh::client;
use russh::keys::{Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use tracing_subscriber::layer::SubscriberExt;

const PASSWORD: &str = "correct-horse";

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

type Session = client::Handle<AcceptAny>;

async fn start(data: &Path) -> Arc<AdminService> {
    let dir = DataDir::new(data);
    let mut cfg = Config::default();
    cfg.server.listen_addr = "127.0.0.1".into();
    cfg.firewall.manage = false;
    cfg.web.enabled = false;
    // One address does all the guessing here; only the limit per connection is tested.
    cfg.auth.max_failures_per_ip = 1000;
    cfg.auth.max_attempts_per_conn = 3;
    cfg.save(&dir).unwrap();
    AdminService::start(StartOptions {
        dir,
        port: Some(0),
        run_mode: RunMode::Foreground,
    })
    .await
    .unwrap()
}

async fn connect(admin: &AdminService) -> Session {
    let port = admin.status().port;
    client::connect(Arc::default(), ("127.0.0.1", port), AcceptAny)
        .await
        .unwrap()
}

fn new_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

fn line(key: &PrivateKey) -> String {
    key.public_key().to_openssh().unwrap()
}

async fn with_key(s: &mut Session, key: &PrivateKey) -> bool {
    let key = PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None);
    s.authenticate_publickey("bob", key)
        .await
        .is_ok_and(|r| r.success())
}

async fn with_password(s: &mut Session, password: &str) -> bool {
    s.authenticate_password("bob", password)
        .await
        .is_ok_and(|r| r.success())
}

fn bob(home: &Path, keys: Vec<String>) -> NewUser {
    NewUser {
        name: "bob".into(),
        password: PASSWORD.into(),
        home: home.to_path_buf(),
        perm: Perm::ALL,
        shell: true,
        quota: None,
        mounts: Vec::new(),
        agents: Vec::new(),
        keys,
        key_only: false,
    }
}

async fn closes(s: &Session) {
    for _ in 0..250 {
        if s.is_closed() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the session was not ended");
}

#[tokio::test(flavor = "multi_thread")]
async fn keys_log_in_and_can_replace_the_password() {
    let (data, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let admin = start(data.path()).await;
    let key = new_key();
    admin
        .add_user(bob(home.path(), vec![line(&key)]))
        .await
        .unwrap();

    // A client offers every key it has: more unknown ones than wrong passwords are allowed.
    let mut s = connect(&admin).await;
    for _ in 0..6 {
        assert!(!with_key(&mut s, &new_key()).await);
    }
    assert!(with_key(&mut s, &key).await);
    assert!(with_password(&mut connect(&admin).await, PASSWORD).await);

    let patch = UserPatch {
        key_only: Some(true),
        ..Default::default()
    };
    admin.update_user("bob", patch).await.unwrap();
    assert!(!with_password(&mut connect(&admin).await, PASSWORD).await);
    let mut s = connect(&admin).await;
    assert!(with_key(&mut s, &key).await);

    // The last key cannot go while the password is refused.
    let patch = UserPatch {
        keys: Some(Vec::new()),
        ..Default::default()
    };
    assert!(admin.update_user("bob", patch).await.is_err());

    // Another key instead: the old one's session ends and it no longer logs in.
    let next = new_key();
    let patch = UserPatch {
        keys: Some(vec![line(&next)]),
        ..Default::default()
    };
    admin.update_user("bob", patch).await.unwrap();
    closes(&s).await;
    assert!(!with_key(&mut connect(&admin).await, &key).await);
    assert!(with_key(&mut connect(&admin).await, &next).await);

    let patch = UserPatch {
        enabled: Some(false),
        ..Default::default()
    };
    admin.update_user("bob", patch).await.unwrap();
    assert!(!with_key(&mut connect(&admin).await, &next).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_connection_gets_only_so_many_wrong_passwords() {
    let (data, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let admin = start(data.path()).await;
    admin.add_user(bob(home.path(), Vec::new())).await.unwrap();

    let mut s = connect(&admin).await;
    for _ in 0..2 {
        assert!(!with_password(&mut s, "wrong-horse").await);
    }
    assert!(with_password(&mut s, PASSWORD).await, "two are allowed");

    let mut s = connect(&admin).await;
    for _ in 0..3 {
        assert!(!with_password(&mut s, "wrong-horse").await);
    }
    assert!(!with_password(&mut s, PASSWORD).await, "too late");
    closes(&s).await;
}

/// The one test that installs a global subscriber; it reads only its own data folder, and
/// tells its events from the other tests' by account name and key.
#[tokio::test(flavor = "multi_thread")]
async fn the_audit_log_names_the_key_the_command_and_who_changed_what() {
    let (data, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let admin = start(data.path()).await;
    let dir = DataDir::new(data.path());
    let layer = AuditLayer::new(&dir).unwrap();
    tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer)).unwrap();

    let key = new_key();
    let mut carol = bob(home.path(), vec![line(&key)]);
    carol.name = "carol".into();
    acting("root".into(), admin.add_user(carol)).await.unwrap();

    let s = {
        let mut s = connect(&admin).await;
        let with = PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None);
        let r = s.authenticate_publickey("carol", with).await.unwrap();
        assert!(r.success());
        s
    };
    let mut ch = s.channel_open_session().await.unwrap();
    ch.exec(true, "exit 3").await.unwrap();
    while ch.wait().await.is_some() {}

    let log = AuditLog::open(&dir).unwrap();
    let find = |action: &str, needle: &str| -> Option<AuditEntry> {
        let q = AuditQuery {
            action: Some(action.into()),
            ..Default::default()
        };
        log.query(&q).unwrap().into_iter().find(|e| {
            let text = format!("{:?} {:?} {:?}", e.user, e.target, e.detail);
            text.contains(needle)
        })
    };
    let print = key.public_key().fingerprint(HashAlg::Sha256).to_string();
    assert!(find("login", &format!("key {print}")).is_some());
    let mut end = None;
    for _ in 0..100 {
        end = find("shell-end", "carol");
        if end.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let end = end.expect("no shell-end");
    assert!(end.target.unwrap().ends_with("exit 3"));
    let added = find("user-add", "carol").expect("no user-add");
    assert!(added.detail.unwrap().starts_with("by root"));
}
