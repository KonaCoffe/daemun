//! Remote programs through `daemun-ssh` and [`daemun_client::Session::run`].

mod common;

use common::server;

const SSH: &str = env!("CARGO_BIN_EXE_daemun-ssh");
const NEW: &[&str] = &["--host-key", "accept-new"];

#[tokio::test(flavor = "multi_thread")]
async fn a_command_gives_its_output_and_exit_code() {
    let server = server(true).await;
    let command = if cfg!(windows) {
        "echo out& echo err 1>&2& exit 3"
    } else {
        "echo out; echo err 1>&2; exit 3"
    };
    let o = server.program(SSH, NEW, &[command], b"").await;
    let (out, err) = (
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr),
    );
    assert_eq!(out.trim(), "out");
    assert!(err.lines().any(|l| l.trim() == "err"), "{err}");
    assert_eq!(o.status.code(), Some(3));
}

/// Its own options end where the command begins.
#[tokio::test(flavor = "multi_thread")]
async fn the_command_keeps_its_options_and_reads_our_input() {
    let server = server(true).await;
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    let input = format!("apple{nl}pear{nl}");
    let sort = if cfg!(windows) {
        ["sort", "/R"]
    } else {
        ["sort", "-r"]
    };
    let o = server.program(SSH, NEW, &sort, input.as_bytes()).await;
    assert_eq!(
        String::from_utf8_lossy(&o.stdout),
        format!("pear{nl}apple{nl}")
    );
    assert_eq!(o.status.code(), Some(0));
}

/// More than the connection's windows hold, both ways at once.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn input_and_output_flow_at_the_same_time() {
    let server = server(true).await;
    let data: Vec<u8> = (0..16 << 20).map(|i: u32| (i ^ (i >> 9)) as u8).collect();
    let o = server.program(SSH, NEW, &["cat"], &data).await;
    assert!(o.stdout == data, "{} bytes came back", o.stdout.len());
}

/// `ask` is the default and needs a person: without a terminal it refuses.
#[tokio::test(flavor = "multi_thread")]
async fn asking_without_a_terminal_refuses() {
    let server = server(true).await;
    let o = server.program(SSH, &[], &["echo", "hi"], b"").await;
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(255), "{err}");
    assert!(err.contains("not trusted yet (SHA256:"), "{err}");
    assert!(o.stdout.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn failures_before_the_command_exit_with_255() {
    let server = server(false).await;
    let o = server.program(SSH, NEW, &["echo hi"], b"").await;
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(255));
    assert!(err.contains("refused"), "{err}");

    let mut wrong = std::process::Command::new(SSH);
    wrong.args([
        "-p",
        &server.port.to_string(),
        "--password-stdin",
        "alice@127.0.0.1",
        "echo hi",
    ]);
    let o = server.start(wrong, b"wrong-horse\n".to_vec()).await;
    let err = String::from_utf8_lossy(&o.stderr);
    assert_eq!(o.status.code(), Some(255));
    assert!(err.contains("login failed for alice@127.0.0.1"), "{err}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_command_it_is_a_shell() {
    let server = server(true).await;
    let nl = if cfg!(windows) { "\r\n" } else { "\n" };
    let typed = format!("echo from the shell{nl}exit 4{nl}");
    let o = server.program(SSH, NEW, &[], typed.as_bytes()).await;
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("from the shell"), "{out}");
    assert_eq!(o.status.code(), Some(4));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn the_remote_terminal_follows_our_size() {
    use std::sync::{Arc, Mutex};

    use common::PASSWORD;
    use daemun_client::HostKeyPolicy::AcceptNew;
    use daemun_client::term::Size;
    use daemun_client::{Io, Pty, connect};
    use tokio::sync::mpsc;

    #[derive(Clone, Default)]
    struct Screen(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Screen {
        fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().write(data)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let server = server(true).await;
    let session = connect(&server.options(AcceptNew, PASSWORD)).await.unwrap();
    let pty = Pty {
        term: "xterm".into(),
        size: Size { cols: 91, rows: 31 },
    };
    let (_keys, input) = mpsc::channel(1);
    let (resize, sizes) = mpsc::channel(1);
    let screen = Screen::default();
    let (mut out, mut err) = (screen.clone(), Vec::new());
    let io = Io {
        input,
        sizes,
        out: &mut out,
        err: &mut err,
    };
    let command = "stty size; until stty size | grep '41 121'; do sleep 0.1; done; exit 5";
    let shown = |text: &str| String::from_utf8_lossy(&screen.0.lock().unwrap()).contains(text);
    let resizing = async {
        while !shown("31 91") {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        resize
            .send(Size {
                cols: 121,
                rows: 41,
            })
            .await
            .unwrap();
    };
    let both = async { tokio::join!(session.run(Some(command), Some(&pty), io), resizing) };
    let (end, ()) = tokio::time::timeout(std::time::Duration::from_secs(30), both)
        .await
        .expect("the program never saw its size");
    assert_eq!(end.unwrap(), 5);
    assert!(shown("41 121"));
}
