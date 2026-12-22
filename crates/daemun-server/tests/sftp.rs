//! Drives a real server over TCP with the russh + russh-sftp clients.

use std::path::Path;
use std::sync::Arc;

use daemun_core::config::Config;
use daemun_core::perm::Perm;
use daemun_core::users::UserDb;
use daemun_server::State;
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::SftpSession;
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
    _data: tempfile::TempDir,
}

async fn start(home: &Path, perm: Perm) -> Server {
    let data = tempfile::tempdir().unwrap();
    let mut users = UserDb::default();
    users
        .add("alice", "correct-horse", home.to_path_buf(), perm)
        .unwrap();
    let key = daemun_server::load_or_create_host_key(&data.path().join("hostkey")).unwrap();
    let ssh = Arc::new(daemun_server::ssh_config(&Config::default(), key));
    let state = Arc::new(State::new(users, 2));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(daemun_server::serve(
        listener,
        ssh,
        state,
        std::future::pending(),
    ));
    Server { port, _data: data }
}

async fn login(port: u16, password: &str) -> anyhow::Result<client::Handle<AcceptAny>> {
    let mut session = client::connect(
        Arc::new(client::Config::default()),
        ("127.0.0.1", port),
        AcceptAny,
    )
    .await?;
    if !session
        .authenticate_password("alice", password)
        .await?
        .success()
    {
        anyhow::bail!("auth rejected");
    }
    Ok(session)
}

async fn sftp(port: u16) -> SftpSession {
    let session = login(port, "correct-horse").await.unwrap();
    let channel = session.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    SftpSession::new(channel.into_stream()).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_password_is_rejected() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path(), Perm::ALL).await;
    assert!(login(server.port, "nope").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn shell_and_exec_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path(), Perm::ALL).await;
    let session = login(server.port, "correct-horse").await.unwrap();
    for exec in [false, true] {
        let mut ch = session.channel_open_session().await.unwrap();
        if exec {
            ch.exec(true, "whoami").await.unwrap();
        } else {
            ch.request_shell(true).await.unwrap();
        }
        let reply = tokio::time::timeout(std::time::Duration::from_secs(5), ch.wait())
            .await
            .unwrap();
        assert!(
            matches!(reply, Some(russh::ChannelMsg::Failure)),
            "exec={exec}: got {reply:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn upload_list_rename_download_delete() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path(), Perm::ALL).await;
    let sftp = sftp(server.port).await;

    assert_eq!(sftp.canonicalize(".").await.unwrap(), "/");
    sftp.create_dir("docs").await.unwrap();
    let payload: Vec<u8> = (0..1_000_000u32).map(|i| (i % 251) as u8).collect();
    sftp.write("/docs/a.bin", &payload).await.unwrap();
    assert_eq!(
        std::fs::read(home.path().join("docs").join("a.bin")).unwrap(),
        payload
    );

    let names: Vec<String> = sftp
        .read_dir("/docs")
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(names, ["a.bin"]);

    sftp.write("/docs/b.bin", b"other").await.unwrap();
    assert!(
        sftp.rename("/docs/a.bin", "/docs/b.bin").await.is_err(),
        "rename must not overwrite"
    );
    sftp.rename("/docs/a.bin", "/docs/c.bin").await.unwrap();
    assert_eq!(sftp.read("/docs/c.bin").await.unwrap(), payload);
    assert_eq!(
        sftp.metadata("/docs/c.bin").await.unwrap().len(),
        payload.len() as u64
    );

    sftp.remove_file("/docs/c.bin").await.unwrap();
    sftp.remove_file("/docs/b.bin").await.unwrap();
    sftp.remove_dir("/docs").await.unwrap();
    assert!(std::fs::read_dir(home.path()).unwrap().next().is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn cannot_leave_home() {
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path(), Perm::ALL).await;
    let sftp = sftp(server.port).await;

    // `..` is clamped at the root, so this lands inside home and does not exist.
    assert!(sftp.read("/../../secret.txt").await.is_err());
    assert_eq!(sftp.canonicalize("/../..").await.unwrap(), "/");
    for bad in [
        "/C:/Windows/win.ini",
        "/..\\..\\secret.txt",
        "/x.txt:stream",
        "/CON",
        "/nul.txt",
    ] {
        assert!(
            sftp.write(bad, b"x").await.is_err(),
            "{bad} should be refused"
        );
    }
    assert!(
        sftp.symlink("/link", outside.path().to_str().unwrap())
            .await
            .is_err()
    );

    #[cfg(windows)]
    {
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(home.path().join("j"))
            .arg(outside.path())
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok);
        assert!(sftp.read("/j/secret.txt").await.is_err());
        assert!(sftp.write("/j/new.txt", b"x").await.is_err());
        // Listed as a link, but it leads out of the user's folders, so it cannot be used.
        let j = sftp
            .read_dir("/")
            .await
            .unwrap()
            .find(|e| e.file_name() == "j")
            .expect("the junction is listed");
        assert!(j.file_type().is_symlink());
        assert!(sftp.metadata("/j").await.is_err());
        assert!(sftp.read_dir("/j").await.is_err());
        assert!(sftp.read_link("/j").await.is_err());
        // Removing the link removes the link only.
        sftp.remove_file("/j").await.unwrap();
        assert!(!home.path().join("j").exists());
        assert!(outside.path().join("secret.txt").exists());
        assert!(!outside.path().join("new.txt").exists());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn read_only_account_cannot_write() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("r.txt"), b"hello").unwrap();
    let server = start(home.path(), "r".parse().unwrap()).await;
    let sftp = sftp(server.port).await;

    assert_eq!(sftp.read("/r.txt").await.unwrap(), b"hello");
    assert!(sftp.write("/w.txt", b"x").await.is_err());
    assert!(sftp.create_dir("/d").await.is_err());
    assert!(sftp.remove_file("/r.txt").await.is_err());
    assert!(sftp.rename("/r.txt", "/s.txt").await.is_err());
}

/// OpenSSH's `scp` takes a missing exit status for a failed copy.
#[tokio::test(flavor = "multi_thread")]
async fn sftp_channel_ends_with_exit_status_zero() {
    let home = tempfile::tempdir().unwrap();
    let server = start(home.path(), Perm::ALL).await;
    let session = login(server.port, "correct-horse").await.unwrap();
    let mut channel = session.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    channel.eof().await.unwrap();

    let mut status = None;
    let ended = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while let Some(msg) = channel.wait().await {
            if let russh::ChannelMsg::ExitStatus { exit_status } = msg {
                status = Some(exit_status);
            }
        }
    });
    ended.await.expect("the channel closes after EOF");
    assert_eq!(status, Some(0));
}

/// Replies larger than the client's window (2 MiB) wait for it to grow, and the server has
/// to keep taking requests meanwhile (`sftp -B 65536`, `sftp -R 128`).
#[tokio::test(flavor = "multi_thread")]
async fn many_reads_in_flight_do_not_stall() {
    use russh_sftp::client::RawSftpSession;
    use russh_sftp::protocol::{FileAttributes, OpenFlags};
    const CHUNK: usize = 32 * 1024;
    const READS: usize = 1024;

    let home = tempfile::tempdir().unwrap();
    let payload: Vec<u8> = (0..CHUNK * READS).map(|i| (i / 7 % 251) as u8).collect();
    std::fs::write(home.path().join("big.bin"), &payload).unwrap();
    let server = start(home.path(), Perm::ALL).await;
    let session = login(server.port, "correct-horse").await.unwrap();
    let channel = session.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    let sftp = RawSftpSession::new(channel.into_stream());
    sftp.init().await.unwrap();
    let handle = sftp
        .open("/big.bin", OpenFlags::READ, FileAttributes::default())
        .await
        .unwrap()
        .handle;

    let sftp = Arc::new(sftp);
    let mut reads = tokio::task::JoinSet::new();
    for i in 0..READS {
        let (sftp, handle) = (sftp.clone(), handle.clone());
        reads.spawn(async move {
            let reply = sftp.read(handle, (i * CHUNK) as u64, CHUNK as u32).await;
            (i, reply)
        });
    }
    // The client gives up on a reply after 10 seconds.
    for (i, reply) in reads.join_all().await {
        let data = reply.expect("the download stalled").data;
        assert!(data[..] == payload[i * CHUNK..][..CHUNK], "chunk {i}");
    }
}
