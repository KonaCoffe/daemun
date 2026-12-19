//! M15: the web console terminal on an agent (§24). Daemun opens the shell through the
//! agent's tunnel; the agent still needs `--shell`, and a target goes away with its tunnel.

mod common;

use std::time::Duration;

use tokio::sync::mpsc::Receiver;

use common::*;
use daemun_core::api::AdminError;
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use daemun_server::terminal::{
    LocalTerminals, PtySize, Target, TermInput, TermIo, TermOutput, Terminals,
};

const SIZE: PtySize = PtySize { cols: 80, rows: 24 };

/// Everything the terminal writes until it exits, and its exit code.
async fn drain(mut output: Receiver<TermOutput>) -> (String, Option<u32>) {
    let mut text = Vec::new();
    loop {
        let msg = tokio::time::timeout(Duration::from_secs(20), output.recv())
            .await
            .expect("the terminal never ended");
        match msg {
            Some(TermOutput::Data(d)) => text.extend(d),
            Some(TermOutput::Exit(code)) => return (String::from_utf8_lossy(&text).into(), code),
            None => panic!("the terminal ended without an exit"),
        }
    }
}

#[tokio::test]
async fn shell_on_an_agent() {
    let data = tempfile::tempdir().unwrap();
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let shell = agent(&d, "srv01", &[export("data", data.path(), "rw")], true).await;
    let _plain = agent(&d, "srv02", &[export("data", data.path(), "rw")], false).await;
    let t = LocalTerminals::new(data.path().into(), d.state.agents.clone());

    // Only connected agents that allow shells are offered.
    let ids: Vec<_> = t.targets().into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["server", "agent:srv01"]);

    let target = Target::parse("agent:srv01").unwrap();
    let io = t
        .open(&target, SIZE, "root")
        .await
        .expect("no shell on srv01");
    if cfg!(windows) {
        io.input
            .send(TermInput::Resize(PtySize {
                cols: 100,
                rows: 30,
            }))
            .await
            .unwrap();
        io.input
            .send(TermInput::Data(
                b"echo on-%COMPUTERNAME%& exit 3\r\n".to_vec(),
            ))
            .await
            .unwrap();
        let (text, code) = drain(io.output).await;
        assert!(text.contains("on-"), "{text}");
        assert_eq!(code, Some(3), "{text}");
    } else {
        io.input
            .send(TermInput::Resize(PtySize {
                cols: 100,
                rows: 30,
            }))
            .await
            .unwrap();
        io.input
            .send(TermInput::Data(b"echo on-$((40+2)); exit 3\n".to_vec()))
            .await
            .unwrap();
        let (text, code) = drain(io.output).await;
        assert!(text.contains("on-42"), "{text}");
        assert_eq!(code, Some(3), "{text}");
    }

    // Not enrolled with --shell: refused before a channel is opened.
    let r = t
        .open(&Target::parse("agent:srv02").unwrap(), SIZE, "root")
        .await;
    assert!(matches!(r, Err(AdminError::Forbidden(_))), "{:?}", r.err());
    let r = t
        .open(&Target::parse("agent:nosuch").unwrap(), SIZE, "root")
        .await;
    assert!(matches!(r, Err(AdminError::NotFound(_))), "{:?}", r.err());

    // The tunnel goes down: no longer offered, and refused.
    drop(shell);
    d.wait_online("srv01", false).await;
    let ids: Vec<_> = t.targets().into_iter().map(|t| t.id).collect();
    assert_eq!(ids, ["server"]);
    let r = t.open(&target, SIZE, "root").await;
    assert!(matches!(r, Err(AdminError::Conflict(_))), "{:?}", r.err());
}

/// Closing the browser side ends the shell's channel and the Exit still comes.
#[tokio::test]
async fn closed_input_ends_the_agent_shell() {
    let data = tempfile::tempdir().unwrap();
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let _shell = agent(&d, "srv01", &[export("data", data.path(), "rw")], true).await;
    let t = LocalTerminals::new(data.path().into(), d.state.agents.clone());
    let TermIo { input, output } = t
        .open(&Target::Agent("srv01".into()), SIZE, "root")
        .await
        .unwrap();
    drop(input);
    let (_, code) = drain(output).await;
    assert_eq!(code, None);
    // The agent is still connected and serves the next terminal.
    assert!(d.state.agents.is_online("srv01"));
    assert!(
        t.open(&Target::Agent("srv01".into()), SIZE, "root")
            .await
            .is_ok()
    );
}
