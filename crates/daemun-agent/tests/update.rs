//! Daemun hands an agent a new build (§18.7, §22). The swap itself is
//! the M13 engine on the Windows service; here a stand-in updater takes the candidate, and
//! the agent "restarts" by reconnecting. Checked: the bytes and hash arrive, Daemun waits
//! for the tunnel to come back, a refusal comes back with its reason, and nobody but Daemun
//! sees the upload folder or reaches the update command.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::*;
use daemun_agent::{AgentDir, Staged, Updater};
use daemun_core::agents::{Grant, UPDATE_MOUNT, UpdateStarted, sha256_hex};
use daemun_core::perm::Perm;
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use russh::ChannelMsg;
use russh_sftp::client::SftpSession;

#[derive(Default)]
struct Fake {
    /// What it was given: the candidate's bytes, hash and downgrade flag.
    got: Mutex<Vec<(Vec<u8>, String, bool)>>,
    refuse: Mutex<Option<String>>,
}

impl Updater for Fake {
    fn start(&self, _dir: &AgentDir, staged: &Staged) -> anyhow::Result<UpdateStarted> {
        let bytes = std::fs::read(&staged.path)?;
        self.got
            .lock()
            .unwrap()
            .push((bytes, staged.sha256.clone(), staged.allow_downgrade));
        if let Some(why) = self.refuse.lock().unwrap().clone() {
            anyhow::bail!(why);
        }
        let v = env!("CARGO_PKG_VERSION").to_string();
        Ok(UpdateStarted {
            from: v.clone(),
            to: v,
        })
    }
}

#[tokio::test]
async fn update_reaches_the_agent_and_waits_for_it() {
    let data = tempfile::tempdir().unwrap();
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let fake = Arc::new(Fake::default());
    let a = agent_with(
        &d,
        "srv01",
        &[export("data", data.path(), "rw")],
        true,
        Some(fake.clone()),
    )
    .await;
    let hub = d.state.agents.clone();
    let exe: Vec<u8> = b"MZ"
        .iter()
        .copied()
        .chain((0..200_000u32).map(|i| (i % 251) as u8))
        .collect();
    let sha = sha256_hex(&exe);

    // The agent takes it; the "new version" comes back once the tunnel reconnects.
    let task = {
        let (hub, exe, sha) = (hub.clone(), exe.clone(), sha.clone());
        tokio::spawn(async move {
            hub.update("srv01", &exe, &sha, true, Duration::from_secs(20))
                .await
        })
    };
    for _ in 0..250 {
        if !fake.got.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    {
        let got = fake.got.lock().unwrap();
        assert_eq!(got.len(), 1, "the agent was not asked");
        assert!(got[0].0 == exe, "the bytes changed on the way");
        assert_eq!(got[0].1, sha);
        assert!(got[0].2, "--allow-downgrade was lost");
    }
    // Not done while the old tunnel is still the one up.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!task.is_finished());
    hub.disconnect("srv01", "restarting");
    let r = task.await.unwrap();
    assert!(r.ok, "{r:?}");
    assert_eq!(r.version.as_deref(), Some(env!("CARGO_PKG_VERSION")));
    let upload = AgentDir::new(a.dir.path()).update_dir().join("upload");
    assert_eq!(
        std::fs::read_dir(&upload).unwrap().count(),
        0,
        "the upload was left behind"
    );

    // A refusal comes back at once, with the agent's reason.
    *fake.refuse.lock().unwrap() = Some("version 0.0.1 is older than 0.1.0".into());
    let r = hub
        .update("srv01", &exe, &sha, false, Duration::from_secs(20))
        .await;
    assert!(!r.ok);
    assert!(r.message.contains("older than"), "{r:?}");
    assert_eq!(std::fs::read_dir(&upload).unwrap().count(), 0);
}

#[tokio::test]
async fn only_daemun_reaches_the_update() {
    let data = tempfile::tempdir().unwrap();
    let d = daemun(UserDb::default(), ShareDb::default()).await;
    let fake = Arc::new(Fake::default());
    let _a = agent_with(
        &d,
        "srv01",
        &[export("data", data.path(), "rw")],
        true,
        Some(fake.clone()),
    )
    .await;
    let grant = Grant {
        perm: Perm::ALL,
        shell: true,
        service: false,
    };
    let ssh = d
        .state
        .agents
        .connect_inner("srv01", "ops", grant)
        .await
        .unwrap();
    let ch = ssh.channel_open_session().await.unwrap();
    ch.request_subsystem(true, "sftp").await.unwrap();
    let s = SftpSession::new(ch.into_stream()).await.unwrap();
    let names: Vec<String> = s
        .read_dir("/")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["data"]);
    assert!(s.metadata(UPDATE_MOUNT).await.is_err());
    assert!(s.create(&format!("{UPDATE_MOUNT}/x.exe")).await.is_err());

    // `update` from an account is an ordinary command (a shell, here 127 on macOS), never
    // the agent's update.
    let mut ch = ssh.channel_open_session().await.unwrap();
    ch.exec(true, format!("update {}", "ab".repeat(32)))
        .await
        .unwrap();
    while let Some(msg) = ch.wait().await {
        if let ChannelMsg::Data { data } = msg {
            assert!(!String::from_utf8_lossy(&data).contains("\"to\""));
        }
    }
    assert!(fake.got.lock().unwrap().is_empty());

    // An agent that is not the service refuses: the default updater on this platform.
    #[cfg(not(windows))]
    {
        let _b = agent(&d, "srv02", &[export("data", data.path(), "r")], false).await;
        let r = d
            .state
            .agents
            .update(
                "srv02",
                b"MZ",
                &sha256_hex(b"MZ"),
                false,
                Duration::from_secs(5),
            )
            .await;
        assert!(!r.ok);
        assert!(r.message.contains("Windows service"), "{r:?}");
    }
}
