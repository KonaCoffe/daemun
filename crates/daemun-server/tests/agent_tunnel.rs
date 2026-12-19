//! M14 part 3: Daemun's side of agent tunnels, with a hand-made agent client: enrollment
//! with the token, login with the identity key, the tunnel, newest connection wins, removal
//! cuts the tunnel, and what an agent connection may not do.

use std::sync::Arc;
use std::time::Duration;

use daemun_core::agents::{EnrollRequest, Export, FORWARD_ADDRESS, Grant, Hello};
use daemun_core::config::Config;
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use daemun_server::State;
use daemun_server::fs::quota::QuotaRegistry;
use russh::client;
use russh::keys::ssh_key::LineEnding;
use russh::keys::{Algorithm, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use russh::{ChannelMsg, client::Msg};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

/// The agent side: trusts any server key (the real agent pins it) and hands over every
/// tunnel channel Daemun opens, with its originator.
struct FakeAgent {
    channels: mpsc::UnboundedSender<(russh::Channel<Msg>, String, u32)>,
}

impl client::Handler for FakeAgent {
    type Error = anyhow::Error;
    async fn check_server_key(&mut self, _: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: russh::Channel<Msg>,
        _connected_address: &str,
        _connected_port: u32,
        originator_address: &str,
        originator_port: u32,
        reply: russh::client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        let _ = self
            .channels
            .send((channel, originator_address.into(), originator_port));
        Ok(())
    }
}

struct Env {
    port: u16,
    state: Arc<State>,
    _data: tempfile::TempDir,
}

async fn start() -> Env {
    let data = tempfile::tempdir().unwrap();
    let key = daemun_server::load_or_create_host_key(&data.path().join("hostkey")).unwrap();
    let ssh = Arc::new(daemun_server::ssh_config(&Config::default(), key));
    let quota = QuotaRegistry::new(data.path().join("usage.toml"));
    let state = Arc::new(State::with_shares(
        UserDb::default(),
        ShareDb::default(),
        quota,
        2,
    ));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(daemun_server::serve(
        listener,
        ssh,
        state.clone(),
        std::future::pending(),
    ));
    Env {
        port,
        state,
        _data: data,
    }
}

type Rx = mpsc::UnboundedReceiver<(russh::Channel<Msg>, String, u32)>;

async fn connect(port: u16) -> (client::Handle<FakeAgent>, Rx) {
    let (tx, rx) = mpsc::unbounded_channel();
    let h = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        FakeAgent { channels: tx },
    )
    .await
    .unwrap();
    (h, rx)
}

/// Runs `exec <command>` and returns (exit status, stderr).
async fn exec(h: &client::Handle<FakeAgent>, command: &str) -> (Option<u32>, String) {
    let mut ch = h.channel_open_session().await.unwrap();
    ch.exec(true, command).await.unwrap();
    let (mut code, mut err) = (None, Vec::new());
    while let Some(msg) = ch.wait().await {
        match msg {
            ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
            ChannelMsg::ExtendedData { data, .. } => err.extend_from_slice(&data),
            ChannelMsg::Failure => return (None, "channel failure".into()),
            _ => {}
        }
    }
    (code, String::from_utf8_lossy(&err).into_owned())
}

fn hello() -> Hello {
    Hello {
        version: "0.1.0".into(),
        exports: vec![Export {
            name: "data".into(),
            perm: "rw".parse().unwrap(),
        }],
        shell: false,
        direct_sftp: false,
    }
}

async fn login_key(h: &mut client::Handle<FakeAgent>, name: &str, key: &PrivateKey) -> bool {
    h.authenticate_publickey(
        format!("agent:{name}"),
        PrivateKeyWithHashAlg::new(Arc::new(key.clone()), None),
    )
    .await
    .unwrap()
    .success()
}

/// Enrolls `name` and returns its identity key.
async fn enroll(env: &Env, name: &str) -> PrivateKey {
    let (secret, _) = env.state.agents.issue_token(name, false).unwrap();
    let identity = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let host = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    let (mut h, _rx) = connect(env.port).await;
    assert!(
        h.authenticate_password(format!("agent:{name}"), secret.clone())
            .await
            .unwrap()
            .success()
    );
    let req = EnrollRequest {
        identity: identity.public_key().to_openssh().unwrap(),
        host_key: host.public_key().to_openssh().unwrap(),
        hello: hello(),
    };
    let (code, err) = exec(
        &h,
        &format!("enroll {}", serde_json::to_string(&req).unwrap()),
    )
    .await;
    assert_eq!(code, Some(0), "{err}");
    // The token is used up.
    let (mut again, _rx) = connect(env.port).await;
    assert!(
        !again
            .authenticate_password(format!("agent:{name}"), secret)
            .await
            .unwrap()
            .success()
    );
    let _ = identity.to_openssh(LineEnding::LF);
    identity
}

async fn online(env: &Env, name: &str, want: bool) {
    for _ in 0..100 {
        if env.state.agents.is_online(name) == want {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("agent {name} online={} never became {want}", !want);
}

#[tokio::test]
async fn enroll_tunnel_replace_and_remove() {
    let env = start().await;
    let identity = enroll(&env, "srv01").await;
    let info = &env.state.agents.list()[0];
    assert!(info.enrolled && !info.online);
    assert_eq!(info.exports[0].name, "data");
    assert!(info.host_key.as_deref().unwrap().starts_with("SHA256:"));

    // A wrong key does not log in.
    let (mut h, _rx) = connect(env.port).await;
    let other = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap();
    assert!(!login_key(&mut h, "srv01", &other).await);

    let (mut h, mut rx) = connect(env.port).await;
    assert!(login_key(&mut h, "srv01", &identity).await);
    let (code, err) = exec(
        &h,
        &format!("hello {}", serde_json::to_string(&hello()).unwrap()),
    )
    .await;
    assert_eq!(code, Some(0), "{err}");
    // Only hello: anything else is refused and never run.
    let (code, err) = exec(&h, "whoami").await;
    assert_eq!(code, Some(1));
    assert!(err.contains("not allowed"), "{err}");
    // No SFTP on an agent connection.
    let mut ch = h.channel_open_session().await.unwrap();
    ch.request_subsystem(true, "sftp").await.unwrap();
    assert!(matches!(ch.wait().await, Some(ChannelMsg::Failure)));
    // Forwarding only the agent address.
    assert!(h.tcpip_forward("0.0.0.0", 8080).await.is_err());
    h.tcpip_forward(FORWARD_ADDRESS, 0).await.unwrap();
    online(&env, "srv01", true).await;

    // A channel through the tunnel says who it is for.
    let grant = Grant {
        perm: "r".parse().unwrap(),
        shell: true,
        service: false,
    };
    let opened = env.state.agents.open("SRV01", "alice", grant);
    let (opened, got) = tokio::join!(opened, rx.recv());
    let ours = opened.unwrap();
    let (mut theirs, who, bits) = got.unwrap();
    assert_eq!((who.as_str(), Grant::from_bits(bits)), ("alice", grant));
    ours.data(&b"ping"[..]).await.unwrap();
    match theirs.wait().await {
        Some(ChannelMsg::Data { data }) => assert_eq!(&data[..], b"ping"),
        other => panic!("{other:?}"),
    }

    // A second connection of the same agent wins; the first is closed.
    let (mut h2, mut rx2) = connect(env.port).await;
    assert!(login_key(&mut h2, "srv01", &identity).await);
    h2.tcpip_forward(FORWARD_ADDRESS, 0).await.unwrap();
    for _ in 0..100 {
        if h.is_closed() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(h.is_closed(), "the older connection was not closed");
    online(&env, "srv01", true).await;
    let (opened, got) = tokio::join!(
        env.state.agents.open("srv01", "@daemun", Grant::service()),
        rx2.recv()
    );
    opened.unwrap();
    assert_eq!(got.unwrap().1, "@daemun");

    // Removing the agent cuts its tunnel at once, and its key no longer logs in.
    env.state.agents.remove("srv01").unwrap();
    for _ in 0..100 {
        if h2.is_closed() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(h2.is_closed(), "removal did not cut the tunnel");
    assert!(!env.state.agents.is_online("srv01"));
    assert!(
        env.state
            .agents
            .open("srv01", "alice", grant)
            .await
            .is_err()
    );
    let (mut h3, _rx) = connect(env.port).await;
    assert!(!login_key(&mut h3, "srv01", &identity).await);
}

#[tokio::test]
async fn tokens_expire_and_cannot_forward() {
    let env = start().await;
    let (secret, _) = env.state.agents.issue_token("srv02", false).unwrap();
    assert!(env.state.agents.issue_token("srv02", false).is_err());
    let (mut h, _rx) = connect(env.port).await;
    assert!(
        !h.authenticate_password("agent:srv02", "wrong")
            .await
            .unwrap()
            .success()
    );
    let (mut h, _rx) = connect(env.port).await;
    assert!(
        h.authenticate_password("agent:srv02", secret.clone())
            .await
            .unwrap()
            .success()
    );
    // A token login offers no tunnel and no report.
    assert!(h.tcpip_forward(FORWARD_ADDRESS, 0).await.is_err());
    let (code, _) = exec(
        &h,
        &format!("hello {}", serde_json::to_string(&hello()).unwrap()),
    )
    .await;
    assert_eq!(code, Some(1));
    // A new token replaces the old one.
    let (fresh, _) = env.state.agents.issue_token("srv02", true).unwrap();
    assert_ne!(fresh, secret);
    let (mut h, _rx) = connect(env.port).await;
    assert!(
        !h.authenticate_password("agent:srv02", secret)
            .await
            .unwrap()
            .success()
    );
}
