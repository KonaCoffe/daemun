//! Shell and exec channels for an account with the `shell` right, over a russh client.
//! Commands are `cmd.exe` syntax on Windows and `sh` syntax elsewhere.

use std::sync::Arc;
use std::time::Duration;

use daemun_core::config::Config;
use daemun_core::perm::Perm;
use daemun_core::users::UserDb;
use daemun_server::State;
use russh::keys::PublicKeyOrCertificate;
use russh::{ChannelMsg, client};
use tokio::net::TcpListener;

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
    port: u16,
    state: Arc<State>,
    _data: tempfile::TempDir,
    home: tempfile::TempDir,
}

fn users(home: &std::path::Path, shell: bool) -> UserDb {
    let mut db = UserDb::default();
    db.add("alice", "correct-horse", home.to_path_buf(), Perm::ALL)
        .unwrap();
    db.set_shell("alice", shell).unwrap();
    db
}

async fn start(shell: bool) -> Server {
    let data = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let key = daemun_server::load_or_create_host_key(&data.path().join("hostkey")).unwrap();
    let ssh = Arc::new(daemun_server::ssh_config(&Config::default(), key));
    let state = Arc::new(State::new(users(home.path(), shell), 2));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(daemun_server::serve(
        listener,
        ssh,
        state.clone(),
        std::future::pending(),
    ));
    Server {
        port,
        state,
        _data: data,
        home,
    }
}

async fn login(port: u16) -> client::Handle<AcceptAny> {
    let mut session = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    )
    .await
    .unwrap();
    assert!(
        session
            .authenticate_password("alice", "correct-horse")
            .await
            .unwrap()
            .success()
    );
    session
}

#[derive(Default, Debug)]
struct Outcome {
    out: Vec<u8>,
    err: Vec<u8>,
    status: Option<u32>,
    refused: bool,
}

/// Reads the channel until it closes.
async fn collect(ch: &mut russh::Channel<client::Msg>) -> Outcome {
    let mut o = Outcome::default();
    let read = async {
        while let Some(msg) = ch.wait().await {
            match msg {
                ChannelMsg::Data { data } => o.out.extend_from_slice(&data),
                ChannelMsg::ExtendedData { data, ext: 1 } => o.err.extend_from_slice(&data),
                ChannelMsg::ExitStatus { exit_status } => o.status = Some(exit_status),
                ChannelMsg::Failure => {
                    o.refused = true;
                    break;
                }
                _ => {}
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .expect("channel did not close");
    o
}

async fn exec(port: u16, command: &str, input: Option<&[u8]>) -> Outcome {
    let session = login(port).await;
    let mut ch = session.channel_open_session().await.unwrap();
    ch.exec(true, command).await.unwrap();
    if let Some(input) = input {
        ch.data(input).await.unwrap();
    }
    // Clients send EOF as soon as their input ends, before any output comes back.
    ch.eof().await.unwrap();
    collect(&mut ch).await
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_returns_output_and_exit_code() {
    let server = start(true).await;
    let cmd = if cfg!(windows) {
        "echo hi& cd& exit 3"
    } else {
        "echo hi; pwd; exit 3"
    };
    let o = exec(server.port, cmd, None).await;
    let out = String::from_utf8_lossy(&o.out);
    assert!(!o.refused);
    assert!(out.starts_with("hi"), "{out:?}");
    // Commands start in the account's home. Its folder name, not the whole path: the
    // temp folder may come back as a short 8.3 name (RUNNER~1) on one side only.
    let home = server.home.path().file_name().unwrap().to_string_lossy();
    assert!(
        out.to_lowercase().contains(&home.to_lowercase()),
        "{out:?} vs {home}"
    );
    assert_eq!(o.status, Some(3));
}

#[tokio::test(flavor = "multi_thread")]
async fn exec_reads_input_until_eof_and_keeps_stderr_apart() {
    let server = start(true).await;
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    let input = format!("pear{nl}apple{nl}");
    let o = exec(server.port, "sort", Some(input.as_bytes())).await;
    assert_eq!(
        String::from_utf8_lossy(&o.out),
        format!("apple{nl}pear{nl}")
    );
    assert_eq!(o.status, Some(0));

    let cmd = if cfg!(windows) {
        "echo out& echo err 1>&2"
    } else {
        "echo out; echo err 1>&2"
    };
    let o = exec(server.port, cmd, None).await;
    assert_eq!(String::from_utf8_lossy(&o.out).trim(), "out");
    assert_eq!(String::from_utf8_lossy(&o.err).trim(), "err");
}

#[tokio::test(flavor = "multi_thread")]
async fn pty_shell_runs_typed_commands() {
    let server = start(true).await;
    let session = login(server.port).await;
    let mut ch = session.channel_open_session().await.unwrap();
    ch.request_pty(true, "xterm", 100, 30, 0, 0, &[])
        .await
        .unwrap();
    ch.request_shell(true).await.unwrap();
    ch.window_change(120, 40, 0, 0).await.unwrap();
    // The caret (quotes in sh) keeps the echoed input from matching: only the output has
    // "marker".
    let typed: &[u8] = if cfg!(windows) {
        b"echo mark^er\r"
    } else {
        b"echo mark\"\"er\r"
    };
    ch.data(typed).await.unwrap();
    ch.data(&b"exit 5\r"[..]).await.unwrap();
    let o = collect(&mut ch).await;
    assert!(
        String::from_utf8_lossy(&o.out).contains("marker"),
        "{:?}",
        String::from_utf8_lossy(&o.out)
    );
    assert_eq!(o.status, Some(5));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_right_or_after_it_is_taken_away_shells_are_refused() {
    let server = start(false).await;
    assert!(exec(server.port, "echo hi", None).await.refused);

    // Given, then taken away while logged in: the next channel is refused.
    server.state.replace_users(users(server.home.path(), true));
    let session = login(server.port).await;
    let mut ch = session.channel_open_session().await.unwrap();
    ch.exec(true, "echo hi").await.unwrap();
    assert!(!collect(&mut ch).await.refused);
    server.state.replace_users(users(server.home.path(), false));
    let mut ch = session.channel_open_session().await.unwrap();
    ch.exec(true, "echo hi").await.unwrap();
    assert!(collect(&mut ch).await.refused);
}
