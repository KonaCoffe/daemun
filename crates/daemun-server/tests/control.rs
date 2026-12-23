//! M3: the CLI's control pipe (a Unix socket off Windows) against a real AdminService and a
//! real SFTP client.

use std::sync::Arc;
use std::time::Duration;

use daemun_core::api::{
    AdminError, MountImport, NewShare, NewUser, RunMode, SharePatch, UserPatch,
};
use daemun_core::config::{Config, DataDir};
use daemun_core::ipc::{Request, Response};
use daemun_core::mountcsv::ImportMode;
use daemun_core::perm::Perm;
use daemun_core::shares::{ShareDb, ShareKind};
use daemun_core::size::ByteSize;
use daemun_core::users::{Mount, UserDb};
use daemun_server::admin::{AdminService, StartOptions};
use daemun_server::control;
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::SftpSession;
use tokio_util::sync::CancellationToken;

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

struct Harness {
    admin: Arc<AdminService>,
    pipe: String,
    port: u16,
    cancel: CancellationToken,
    _data: tempfile::TempDir,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

async fn start() -> Harness {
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
    #[cfg(windows)]
    let pipe = format!(r"\\.\pipe\daemun-test-{}-{port}", std::process::id());
    #[cfg(unix)]
    let pipe = daemun_core::ipc::control_address(data.path());
    let cancel = CancellationToken::new();
    tokio::spawn(control::serve_on(
        admin.clone(),
        pipe.clone(),
        cancel.clone(),
    ));
    Harness {
        admin,
        pipe,
        port,
        cancel,
        _data: data,
    }
}

async fn call(h: &Harness, req: Request) -> Response {
    for _ in 0..50 {
        if let Some(resp) = control::call(&h.pipe, &req).await.unwrap() {
            return resp;
        }
        tokio::time::sleep(Duration::from_millis(20)).await; // pipe not created yet
    }
    panic!("control pipe never came up");
}

async fn sftp(
    port: u16,
    user: &str,
    pw: &str,
) -> anyhow::Result<(client::Handle<AcceptAny>, SftpSession)> {
    let mut session = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    )
    .await?;
    if !session.authenticate_password(user, pw).await?.success() {
        anyhow::bail!("auth rejected");
    }
    let channel = session.channel_open_session().await?;
    channel.request_subsystem(true, "sftp").await?;
    let sftp = SftpSession::new(channel.into_stream()).await?;
    Ok((session, sftp))
}

fn bob(home: &std::path::Path) -> NewUser {
    NewUser {
        name: "bob".into(),
        password: "correct-horse".into(),
        home: home.to_path_buf(),
        perm: Perm::ALL,
        shell: false,
        quota: None,
        mounts: Vec::new(),
        agents: Vec::new(),
        keys: Vec::new(),
        key_only: false,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn user_added_over_the_pipe_can_log_in_at_once() {
    let h = start().await;
    let home = tempfile::tempdir().unwrap();

    assert!(matches!(
        call(
            &h,
            Request::UserAdd {
                user: bob(home.path())
            }
        )
        .await,
        Response::Ok
    ));
    let Response::Users(users) = call(&h, Request::UserList).await else {
        panic!()
    };
    assert_eq!(users.len(), 1);
    assert!(
        h.admin.data_dir().users_file().exists(),
        "saved to users.toml"
    );

    let (_ssh, sftp) = sftp(h.port, "bob", "correct-horse").await.unwrap();
    sftp.create("hello.txt").await.unwrap();
    assert!(home.path().join("hello.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn errors_come_back_typed() {
    let h = start().await;
    let home = tempfile::tempdir().unwrap();
    call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;

    let again = call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;
    assert!(
        matches!(again, Response::Error(AdminError::Conflict(_))),
        "{again:?}"
    );
    let short = NewUser {
        name: "eve".into(),
        password: "short".into(),
        ..bob(home.path())
    };
    assert!(matches!(
        call(&h, Request::UserAdd { user: short }).await,
        Response::Error(AdminError::Invalid(_))
    ));
    let missing = call(
        &h,
        Request::UserDel {
            name: "nobody".into(),
        },
    )
    .await;
    assert!(matches!(missing, Response::Error(AdminError::NotFound(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_are_listed_counted_and_kicked() {
    let h = start().await;
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("data.bin"), vec![7u8; 100_000]).unwrap();
    call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;
    let mut events = h.admin.subscribe();

    let (ssh, sftp) = sftp(h.port, "bob", "correct-horse").await.unwrap();
    let got = sftp.read("data.bin").await.unwrap();
    assert_eq!(got.len(), 100_000);

    let Response::Sessions(live) = call(&h, Request::SessionList).await else {
        panic!()
    };
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].user, "bob");
    assert_eq!(live[0].bytes_sent, 100_000);
    let Response::Status(status) = call(&h, Request::Status).await else {
        panic!()
    };
    assert_eq!(status.sessions, 1);

    assert!(matches!(
        call(&h, Request::SessionKick { id: live[0].id }).await,
        Response::Ok
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ssh.is_closed() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("kicked session closes");
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.admin.list_sessions().len() == 1 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("kicked session leaves the list");

    let mut seen = Vec::new();
    while let Ok(e) = events.try_recv() {
        seen.push(
            serde_json::to_value(&e).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    assert!(
        seen.contains(&"session_opened".into()) && seen.contains(&"session_closed".into()),
        "{seen:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn disabling_an_account_ends_its_sessions_and_logins() {
    let h = start().await;
    let home = tempfile::tempdir().unwrap();
    call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;
    let (ssh, _sftp) = sftp(h.port, "bob", "correct-horse").await.unwrap();

    let patch = UserPatch {
        enabled: Some(false),
        ..Default::default()
    };
    assert!(matches!(
        call(
            &h,
            Request::UserUpdate {
                name: "bob".into(),
                patch
            }
        )
        .await,
        Response::Ok
    ));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ssh.is_closed() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("disabled account is disconnected");
    assert!(sftp(h.port, "bob", "correct-horse").await.is_err());

    let patch = UserPatch {
        enabled: Some(true),
        password: Some("new-password-1".into()),
        ..Default::default()
    };
    call(
        &h,
        Request::UserUpdate {
            name: "bob".into(),
            patch,
        },
    )
    .await;
    assert!(sftp(h.port, "bob", "correct-horse").await.is_err());
    assert!(sftp(h.port, "bob", "new-password-1").await.is_ok());
}

#[tokio::test(flavor = "multi_thread")]
async fn only_taking_shell_away_ends_sessions() {
    let h = start().await;
    let home = tempfile::tempdir().unwrap();
    call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;
    let (ssh, _sftp) = sftp(h.port, "bob", "correct-horse").await.unwrap();
    let update = |shell| Request::UserUpdate {
        name: "bob".into(),
        patch: UserPatch {
            shell: Some(shell),
            ..Default::default()
        },
    };

    // Forms send `shell: false` on every save; when nothing changes, nobody is cut off.
    assert!(matches!(call(&h, update(false)).await, Response::Ok));
    assert!(matches!(call(&h, update(true)).await, Response::Ok));
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!ssh.is_closed());

    assert!(matches!(call(&h, update(false)).await, Response::Ok));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !ssh.is_closed() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("taking shell away disconnects");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_server_means_none() {
    #[cfg(windows)]
    let nobody = r"\\.\pipe\daemun-test-nobody-here".to_string();
    #[cfg(unix)]
    let nobody = std::env::temp_dir()
        .join(format!("daemun-test-nobody-{}.sock", std::process::id()))
        .to_string_lossy()
        .into_owned();
    let resp = control::call(&nobody, &Request::Status).await.unwrap();
    assert!(resp.is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_json_gets_an_error_not_a_hangup() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let h = start().await;
    call(&h, Request::Status).await; // wait for the pipe
    #[cfg(windows)]
    let pipe = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(&h.pipe)
        .unwrap();
    #[cfg(unix)]
    let pipe = tokio::net::UnixStream::connect(&h.pipe).await.unwrap();
    let (r, mut w) = tokio::io::split(pipe);
    w.write_all(b"{\"op\":\"launch_missiles\"}\n")
        .await
        .unwrap();
    let line = BufReader::new(r)
        .lines()
        .next_line()
        .await
        .unwrap()
        .unwrap();
    let resp: Response = serde_json::from_str(&line).unwrap();
    assert!(matches!(resp, Response::Error(AdminError::Invalid(_))));
}

#[tokio::test(flavor = "multi_thread")]
async fn shares_are_managed_and_mounted_live() {
    let h = start().await;
    let (home, pub_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(pub_dir.path().join("notice.txt"), b"shared").unwrap();
    call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;
    let (_ssh, sftp) = sftp(h.port, "bob", "correct-horse").await.unwrap();

    let share = NewShare {
        name: "pub".into(),
        kind: ShareKind::Local {
            path: pub_dir.path().into(),
        },
        quota: Some(ByteSize(1 << 30)),
        allow_symlink_create: false,
        secrets: Default::default(),
    };
    assert!(matches!(
        call(
            &h,
            Request::ShareAdd {
                share: share.clone()
            }
        )
        .await,
        Response::Ok
    ));
    assert!(matches!(
        call(&h, Request::ShareAdd { share }).await,
        Response::Error(AdminError::Conflict(_))
    ));
    let mount = |path: &str, share: &str| Mount {
        path: path.into(),
        share: share.into(),
        sub: None,
        perm: "r".parse().unwrap(),
    };
    // Mounting a share that does not exist is refused.
    assert!(matches!(
        call(
            &h,
            Request::UserMounts {
                name: "bob".into(),
                mounts: vec![mount("/x", "nope")]
            }
        )
        .await,
        Response::Error(AdminError::Invalid(_))
    ));
    assert!(matches!(
        call(
            &h,
            Request::UserMounts {
                name: "bob".into(),
                mounts: vec![mount("/공용", "pub")]
            }
        )
        .await,
        Response::Ok
    ));
    // The connected session sees the new mount on its next request.
    assert_eq!(sftp.read("/공용/notice.txt").await.unwrap(), b"shared");

    let Response::Shares(list) = call(&h, Request::ShareList).await else {
        panic!()
    };
    assert_eq!(list[0].mounted_by, ["bob"]);
    assert!(list[0].used.is_some(), "limited shares are counted");
    let Response::ShareTest(report) = call(&h, Request::ShareTest { name: "pub".into() }).await
    else {
        panic!()
    };
    assert!(report.ok, "{report:?}");

    let patch = SharePatch {
        quota: Some(ByteSize(0)),
        ..Default::default()
    };
    assert!(matches!(
        call(
            &h,
            Request::ShareUpdate {
                name: "pub".into(),
                patch
            }
        )
        .await,
        Response::Ok
    ));
    let dir = h.admin.data_dir();
    assert_eq!(
        ShareDb::load(&dir.shares_file())
            .unwrap()
            .get("pub")
            .unwrap()
            .quota,
        None
    );

    // In use: refused without force; with force the mount goes too.
    assert!(matches!(
        call(
            &h,
            Request::ShareDel {
                name: "pub".into(),
                force: false
            }
        )
        .await,
        Response::Error(AdminError::Conflict(_))
    ));
    assert!(matches!(
        call(
            &h,
            Request::ShareDel {
                name: "pub".into(),
                force: true
            }
        )
        .await,
        Response::Ok
    ));
    assert!(
        UserDb::load(&dir.users_file())
            .unwrap()
            .get("bob")
            .unwrap()
            .mounts
            .is_empty()
    );
    assert!(sftp.read("/공용/notice.txt").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn mounts_import_from_csv_all_or_nothing() {
    let h = start().await;
    let (home, pub_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(pub_dir.path().join("notice.txt"), b"shared").unwrap();
    call(
        &h,
        Request::UserAdd {
            user: bob(home.path()),
        },
    )
    .await;
    let share = NewShare {
        name: "pub".into(),
        kind: ShareKind::Local {
            path: pub_dir.path().into(),
        },
        quota: None,
        allow_symlink_create: false,
        secrets: Default::default(),
    };
    call(&h, Request::ShareAdd { share }).await;
    let (_ssh, sftp) = sftp(h.port, "bob", "correct-horse").await.unwrap();
    let import = |csv: &str, dry_run| Request::MountImport {
        import: MountImport {
            csv: csv.into(),
            encoding: "UTF-8".into(),
            mode: ImportMode::Merge,
            dry_run,
        },
    };
    let good = "user,path,share,sub,perm\nBOB,/공용,PUB,,r\n";

    // A bad row anywhere means nothing changes.
    let Response::MountImport(r) =
        call(&h, import(&format!("{good}bob,/b,nope,,r\n"), false)).await
    else {
        panic!()
    };
    assert_eq!((r.errors.len(), r.errors[0].line, r.applied), (1, 3, false));
    // A dry run reports and changes nothing.
    let Response::MountImport(r) = call(&h, import(good, true)).await else {
        panic!()
    };
    assert_eq!((r.changes.len(), r.applied), (1, false));
    assert!(sftp.read("/공용/notice.txt").await.is_err());

    let Response::MountImport(r) = call(&h, import(good, false)).await else {
        panic!()
    };
    assert!(r.applied, "{r:?}");
    // The connected session sees it at once, with the names as the server spells them.
    assert_eq!(sftp.read("/공용/notice.txt").await.unwrap(), b"shared");
    let Response::Text(csv) = call(&h, Request::MountExport { user: None }).await else {
        panic!()
    };
    assert!(csv.ends_with("bob,/공용,pub,,r\r\n"), "{csv}");
    assert!(matches!(
        call(
            &h,
            Request::MountExport {
                user: Some("carol".into())
            }
        )
        .await,
        Response::Error(AdminError::NotFound(_))
    ));
}

#[tokio::test]
async fn retention_changes_at_run_time_and_cleans_up_at_once() {
    let h = start().await;
    let dir = h.admin.data_dir().clone();
    // Three old days of server log, 1 MB each, and today's file.
    let logs = dir.log_dir();
    std::fs::create_dir_all(&logs).unwrap();
    let today = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs()
        / 86_400;
    let name = |back: u64| format!("daemun.{}.log", ymd(today - back));
    for back in [3, 2, 1] {
        std::fs::write(logs.join(name(back)), vec![b'x'; 1 << 20]).unwrap();
    }
    let Response::Retention(before) = call(&h, Request::Retention { set: None }).await else {
        panic!("no retention");
    };
    assert_eq!(before, daemun_core::config::RetentionConfig::default());

    // A file larger than the whole is refused, and nothing changes.
    let mut bad = before.clone();
    bad.log_max_mb = 10;
    bad.log_file_max_mb = 20;
    let r = call(&h, Request::Retention { set: Some(bad) }).await;
    assert!(
        matches!(r, Response::Error(AdminError::Invalid(_))),
        "{r:?}"
    );

    // Keep days forever but at most 2 MB: the oldest days go now, not in an hour.
    let mut next = before.clone();
    next.log_days = 0;
    next.log_max_mb = 2;
    next.log_file_max_mb = 1;
    let Response::Retention(saved) = call(
        &h,
        Request::Retention {
            set: Some(next.clone()),
        },
    )
    .await
    else {
        panic!("not saved");
    };
    assert_eq!(saved, next);
    assert!(!logs.join(name(3)).exists());
    assert!(logs.join(name(2)).exists() && logs.join(name(1)).exists());
    // Saved for the next start.
    assert_eq!(Config::load(&dir).unwrap().retention, next);
    assert_eq!(h.admin.retention(), next);
}

/// `YYYY-MM-DD` of a day since the epoch (UTC).
fn ymd(z: u64) -> String {
    let z = z as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    format!("{:04}-{m:02}-{d:02}", yoe + era * 400 + i64::from(m <= 2))
}

#[tokio::test(flavor = "multi_thread")]
async fn administrators_the_firewall_and_the_web_terminal_over_the_pipe() {
    use daemun_core::api::{AdminPatch, FirewallPatch, NewAdmin};
    let h = start().await;
    let admin = |name: &str| NewAdmin {
        name: name.into(),
        password: "long-enough-pw".into(),
        server: false,
        terminal: false,
    };
    let add = Request::AdminAdd {
        admin: admin("root"),
    };
    assert!(matches!(call(&h, add).await, Response::Ok));
    let again = Request::AdminAdd {
        admin: admin("ROOT"),
    };
    assert!(matches!(call(&h, again).await, Response::Error { .. }));
    let patch = AdminPatch {
        terminal: Some(true),
        ..Default::default()
    };
    let req = Request::AdminUpdate {
        name: "root".into(),
        patch,
    };
    assert!(matches!(call(&h, req).await, Response::Ok));
    let Response::Admins(list) = call(&h, Request::AdminList).await else {
        panic!("no list");
    };
    assert_eq!(list.len(), 1);
    assert!(list[0].server && list[0].terminal, "one includes the other");
    let req = Request::AdminDel {
        name: "root".into(),
    };
    assert!(matches!(call(&h, req).await, Response::Ok));

    let get = Request::WebTerminal { set: None };
    assert!(matches!(call(&h, get).await, Response::WebTerminal(false)));
    let on = Request::WebTerminal { set: Some(true) };
    assert!(matches!(call(&h, on).await, Response::WebTerminal(true)));
    assert!(h.admin.config().web.terminal);

    // `manage` stays off: tests must not touch this computer's firewall.
    let set = |remote: &str| Request::FirewallSet {
        patch: FirewallPatch {
            manage: None,
            remote: Some(remote.into()),
        },
    };
    assert!(matches!(
        call(&h, set("nonsense")).await,
        Response::Error { .. }
    ));
    assert!(!matches!(
        call(&h, set("10.0.0.0/8")).await,
        Response::Error { .. }
    ));
    assert_eq!(h.admin.config().firewall.remote, "10.0.0.0/8");
}
