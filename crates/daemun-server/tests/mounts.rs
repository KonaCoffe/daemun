//! Shared folders, links and quotas over real SFTP (docs/DESIGN.md §16).

use std::path::Path;
use std::sync::Arc;

use daemun_core::config::Config;
use daemun_core::perm::Perm;
use daemun_core::shares::{Share, ShareDb, ShareKind};
use daemun_core::size::ByteSize;
use daemun_core::users::{Mount, UserDb};
use daemun_server::State;
use daemun_server::fs::quota::QuotaRegistry;
use russh::client;
use russh::keys::PublicKeyOrCertificate;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::OpenFlags;
use tokio::io::AsyncWriteExt;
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

struct Env {
    port: u16,
    state: Arc<State>,
    home: tempfile::TempDir,
    pub_dir: tempfile::TempDir,
    outside: tempfile::TempDir,
    _data: tempfile::TempDir,
}

fn share(name: &str, path: &Path, quota: Option<u64>) -> Share {
    Share {
        name: name.into(),
        kind: ShareKind::Local { path: path.into() },
        quota: quota.map(ByteSize),
        allow_symlink_create: false,
    }
}

fn mount(path: &str, share: &str, perm: &str) -> Mount {
    Mount {
        path: path.into(),
        share: share.into(),
        sub: None,
        perm: perm.parse().unwrap(),
    }
}

/// alice: home rwdm, `/공용` = share `pub` read-only, `/a/b` = share `pub` read-write.
async fn start() -> Env {
    let (home, pub_dir, outside, data) = (
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
        tempfile::tempdir().unwrap(),
    );
    std::fs::write(pub_dir.path().join("notice.txt"), b"shared").unwrap();
    std::fs::write(outside.path().join("secret.txt"), b"secret").unwrap();
    let mut shares = ShareDb::default();
    shares.add(share("pub", pub_dir.path(), None)).unwrap();
    let mut users = UserDb::default();
    users
        .add("alice", "correct-horse", home.path().into(), Perm::ALL)
        .unwrap();
    users
        .set_mounts(
            "alice",
            &[mount("/공용", "pub", "r"), mount("/a/b", "pub", "rwdm")],
        )
        .unwrap();
    let key = daemun_server::load_or_create_host_key(&data.path().join("hostkey")).unwrap();
    let ssh = Arc::new(daemun_server::ssh_config(&Config::default(), key));
    let quota = QuotaRegistry::new(data.path().join("usage.toml"));
    let state = Arc::new(State::with_shares(users, shares, quota, 2));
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
        home,
        pub_dir,
        outside,
        _data: data,
    }
}

async fn sftp(port: u16) -> SftpSession {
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
    let channel = session.channel_open_session().await.unwrap();
    channel.request_subsystem(true, "sftp").await.unwrap();
    SftpSession::new(channel.into_stream()).await.unwrap()
}

async fn names(sftp: &SftpSession, dir: &str) -> Vec<String> {
    let mut v: Vec<String> = sftp
        .read_dir(dir)
        .await
        .unwrap()
        .map(|e| e.file_name())
        .collect();
    v.sort();
    v
}

#[cfg(windows)]
fn junction(link: &Path, target: &Path) {
    let ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .output()
        .unwrap()
        .status
        .success();
    assert!(ok, "mklink /J failed");
}

/// Makes a real Windows shortcut through the shell's own COM object, as Explorer would.
#[cfg(windows)]
fn shortcut(lnk: &Path, target: &Path) {
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        CoUninitialize, IPersistFile,
    };
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface};

    let (lnk, target) = (
        HSTRING::from(lnk.as_os_str()),
        HSTRING::from(target.as_os_str()),
    );
    // A thread of its own for the single-threaded apartment the shell objects want.
    std::thread::spawn(move || {
        // SAFETY: COM is set up and torn down on this thread, around these calls only.
        unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap();
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .expect("creating the shortcut object");
            link.SetPath(&target)
                .expect("setting the shortcut's target");
            let file: IPersistFile = link.cast().unwrap();
            file.Save(&lnk, true).expect("saving the shortcut");
            drop(file);
            drop(link);
            CoUninitialize();
        }
    })
    .join()
    .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn mounts_appear_with_their_own_permissions() {
    let env = start().await;
    let sftp = sftp(env.port).await;

    assert_eq!(names(&sftp, "/").await, ["a", "공용"]);
    assert_eq!(names(&sftp, "/a").await, ["b"]);
    assert_eq!(sftp.read("/공용/notice.txt").await.unwrap(), b"shared");
    assert_eq!(sftp.read("/a/b/notice.txt").await.unwrap(), b"shared");
    assert!(sftp.metadata("/a").await.unwrap().is_dir());

    // `/공용` is read-only, the same share at `/a/b` is not.
    assert!(sftp.write("/공용/x.txt", b"x").await.is_err());
    sftp.write("/a/b/x.txt", b"x").await.unwrap();
    assert!(env.pub_dir.path().join("x.txt").exists());

    // Component boundaries: `/공용x` is an ordinary folder in the home.
    sftp.create_dir("/공용x").await.unwrap();
    assert!(env.home.path().join("공용x").is_dir());

    // Mount points and the folders above them cannot be changed by clients.
    assert!(sftp.remove_dir("/공용").await.is_err());
    assert!(sftp.remove_dir("/a").await.is_err());
    assert!(sftp.rename("/a", "/z").await.is_err());
    assert!(sftp.create_dir("/a").await.is_err());

    // Moving between folders is refused; inside one folder it works.
    sftp.write("/h.txt", b"h").await.unwrap();
    assert!(sftp.rename("/h.txt", "/a/b/h.txt").await.is_err());
    sftp.rename("/a/b/x.txt", "/a/b/y.txt").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn mount_changes_reach_connected_sessions() {
    let env = start().await;
    let sftp = sftp(env.port).await;
    let mut file = sftp
        .open_with_flags(
            "/a/b/open.txt",
            OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE,
        )
        .await
        .unwrap();
    file.write_all(b"one").await.unwrap();
    file.flush().await.unwrap();

    // The administrator moves `/a/b` to `/새위치` and drops `/공용`.
    let mut users = (*env.state.users()).clone();
    users
        .set_mounts("alice", &[mount("/새위치", "pub", "rw")])
        .unwrap();
    env.state.replace_users(users);

    assert_eq!(names(&sftp, "/").await, ["새위치"]);
    assert_eq!(sftp.read("/새위치/notice.txt").await.unwrap(), b"shared");
    assert!(sftp.read("/공용/notice.txt").await.is_err());
    // The mount the open file was in is gone, so the handle is too.
    file.write_all(b"two").await.unwrap_or(());
    assert!(file.flush().await.is_err() || file.shutdown().await.is_err());
}

/// The Unix side of `links_lead_to_the_users_folders_only`: symbolic links in place of
/// junctions (Unix has no shortcuts).
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread")]
async fn symlinks_lead_to_the_users_folders_only() {
    use std::os::unix::fs::symlink;
    let env = start().await;
    let sftp = sftp(env.port).await;
    symlink(env.pub_dir.path(), env.home.path().join("to-pub")).unwrap();
    symlink(env.outside.path(), env.home.path().join("to-out")).unwrap();
    symlink(
        env.outside.path().join("secret.txt"),
        env.home.path().join("out.txt"),
    )
    .unwrap();
    // Relative, climbing out of the home.
    symlink("../../../../../../../../../etc", env.home.path().join("up")).unwrap();

    // A link into the share works, with the share's (read-only) permissions.
    assert_eq!(sftp.read("/to-pub/notice.txt").await.unwrap(), b"shared");
    assert!(sftp.write("/to-pub/new.txt", b"x").await.is_err());
    assert!(!env.pub_dir.path().join("new.txt").exists());
    assert_eq!(sftp.canonicalize("/to-pub").await.unwrap(), "/공용");

    // Links out of the user's folders do not.
    assert!(sftp.read("/to-out/secret.txt").await.is_err());
    assert!(sftp.read("/out.txt").await.is_err());
    assert!(sftp.read_dir("/up").await.is_err());
    assert!(sftp.read("/up/passwd").await.is_err());
    assert!(sftp.write("/to-out/new.txt", b"x").await.is_err());
    assert!(!env.outside.path().join("new.txt").exists());

    // A link whose target is gone leads nowhere, not to wherever it pointed.
    let gone = env.outside.path().join("gone");
    std::fs::create_dir(&gone).unwrap();
    symlink(&gone, env.home.path().join("dangling")).unwrap();
    std::fs::remove_dir(&gone).unwrap();
    assert!(sftp.write("/dangling/x.txt", b"x").await.is_err());
    assert!(sftp.create_dir("/dangling/d").await.is_err());
    assert!(sftp.write("/dangling", b"x").await.is_err());
    assert!(!gone.exists());

    // Deleting a link leaves the target alone.
    sftp.remove_file("/to-out").await.unwrap();
    sftp.remove_file("/out.txt").await.unwrap();
    assert!(env.outside.path().join("secret.txt").exists());
    sftp.remove_file("/to-pub").await.unwrap();
    assert!(env.pub_dir.path().join("notice.txt").exists());
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn links_lead_to_the_users_folders_only() {
    let env = start().await;
    let sftp = sftp(env.port).await;
    // In the home: a junction to the read-only share, one to a folder outside, and
    // shortcuts to a shared file and to the outside.
    junction(&env.home.path().join("to-pub"), env.pub_dir.path());
    junction(&env.home.path().join("to-out"), env.outside.path());
    shortcut(
        &env.home.path().join("공지.lnk"),
        &env.pub_dir.path().join("notice.txt"),
    );
    shortcut(
        &env.home.path().join("out.lnk"),
        &env.outside.path().join("secret.txt"),
    );
    shortcut(&env.home.path().join("dir.lnk"), env.pub_dir.path());

    let listed: Vec<_> = sftp.read_dir("/").await.unwrap().collect();
    for name in ["to-pub", "to-out", "공지.lnk", "out.lnk"] {
        let e = listed.iter().find(|e| e.file_name() == name).unwrap();
        assert!(e.file_type().is_symlink(), "{name} is shown as a link");
    }

    // A link into the share works, with the share's (read-only) permissions.
    assert_eq!(sftp.read("/to-pub/notice.txt").await.unwrap(), b"shared");
    assert!(sftp.write("/to-pub/new.txt", b"x").await.is_err());
    assert!(!env.pub_dir.path().join("new.txt").exists());
    assert_eq!(sftp.read_link("/to-pub").await.unwrap(), "/공용");
    assert_eq!(sftp.canonicalize("/to-pub").await.unwrap(), "/공용");

    // Shortcuts open their target.
    assert_eq!(sftp.read("/공지.lnk").await.unwrap(), b"shared");
    assert_eq!(
        sftp.read_link("/공지.lnk").await.unwrap(),
        "/공용/notice.txt"
    );
    assert!(sftp.metadata("/dir.lnk").await.unwrap().is_dir());
    assert_eq!(names(&sftp, "/dir.lnk").await, ["notice.txt"]);
    assert_eq!(sftp.read("/dir.lnk/notice.txt").await.unwrap(), b"shared");

    // Links out of the user's folders do not.
    assert!(sftp.read("/to-out/secret.txt").await.is_err());
    assert!(sftp.read("/out.lnk").await.is_err());
    assert!(sftp.read_link("/out.lnk").await.is_err());

    // A junction whose target is gone leads nowhere, not to wherever it pointed.
    let gone = env.outside.path().join("gone");
    std::fs::create_dir(&gone).unwrap();
    junction(&env.home.path().join("dangling"), &gone);
    std::fs::remove_dir(&gone).unwrap();
    assert!(sftp.write("/dangling/x.txt", b"x").await.is_err());
    assert!(sftp.create_dir("/dangling/d").await.is_err());
    // Opening the link itself to write must not create its missing target either.
    assert!(sftp.write("/dangling", b"x").await.is_err());
    assert!(!gone.exists());

    // Deleting a link leaves the target alone.
    sftp.remove_file("/공지.lnk").await.unwrap();
    sftp.remove_dir("/to-pub").await.unwrap();
    assert!(env.pub_dir.path().join("notice.txt").exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn home_quota_is_enforced_and_freed() {
    let env = start().await;
    let mut users = (*env.state.users()).clone();
    users.set_quota("alice", Some(ByteSize(1000))).unwrap();
    env.state.replace_users(users);
    let sftp = sftp(env.port).await;

    sftp.write("/a.bin", &[0u8; 800]).await.unwrap();
    assert!(sftp.write("/b.bin", &[0u8; 300]).await.is_err());
    // The share is not part of the home's quota.
    sftp.write("/a/b/big.bin", &[0u8; 5000]).await.unwrap();
    sftp.remove_file("/a.bin").await.unwrap();
    sftp.write("/b.bin", &[0u8; 300]).await.unwrap();
    let usage = env.state.quota.get("user:alice").unwrap();
    assert!(
        usage.used() >= 300 && usage.used() <= 1000,
        "{}",
        usage.used()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn appending_is_charged_to_the_quota() {
    use tokio::io::AsyncSeekExt;
    let env = start().await;
    let mut users = (*env.state.users()).clone();
    users.set_quota("alice", Some(ByteSize(1000))).unwrap();
    env.state.replace_users(users);
    let sftp = sftp(env.port).await;

    // An append handle writes at the end whatever offset it names; offset 0 must not be
    // taken as "no growth".
    let mut file = sftp
        .open_with_flags(
            "/log.bin",
            OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::APPEND,
        )
        .await
        .unwrap();
    for _ in 0..10 {
        let _ = file.seek(std::io::SeekFrom::Start(0)).await;
        let _ = file.write_all(&[0u8; 300]).await;
        let _ = file.flush().await;
    }
    let _ = file.shutdown().await;
    let len = std::fs::metadata(env.home.path().join("log.bin"))
        .unwrap()
        .len();
    assert!(len <= 1000, "{len} bytes written past a 1000-byte quota");
}

#[tokio::test(flavor = "multi_thread")]
async fn share_quota_is_shared_by_its_mounts() {
    let env = start().await;
    let mut shares = (*env.state.shares()).clone();
    shares.get_mut("pub").unwrap().quota = Some(ByteSize(2000));
    env.state.replace_shares(shares);
    // Let the startup scan of the share finish (it holds the 6-byte notice).
    for _ in 0..50 {
        if env.state.quota.get("share:pub").unwrap().used() > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let sftp = sftp(env.port).await;
    sftp.write("/a/b/one.bin", &[0u8; 1500]).await.unwrap();
    assert!(sftp.write("/a/b/two.bin", &[0u8; 1500]).await.is_err());
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread")]
async fn users_create_links_only_where_allowed() {
    let env = start().await;
    let sftp = sftp(env.port).await;
    // OpenSSH order: target first, then the new link.
    assert!(sftp.symlink("/a/b/notice.txt", "/a/b/l.txt").await.is_err());

    let mut shares = (*env.state.shares()).clone();
    shares.get_mut("pub").unwrap().allow_symlink_create = true;
    env.state.replace_shares(shares);
    match sftp.symlink("/a/b/notice.txt", "/a/b/l.txt").await {
        Ok(()) => {
            assert_eq!(sftp.read("/a/b/l.txt").await.unwrap(), b"shared");
            let link = std::fs::read_link(env.pub_dir.path().join("l.txt")).unwrap();
            // Absolute, so moving the link does not change where it leads.
            assert!(link.is_absolute(), "{link:?}");
            assert_eq!(
                std::fs::canonicalize(&link).unwrap(),
                std::fs::canonicalize(env.pub_dir.path().join("notice.txt")).unwrap()
            );
            sftp.create_dir("/a/b/sub").await.unwrap();
            sftp.rename("/a/b/l.txt", "/a/b/sub/l.txt").await.unwrap();
            assert_eq!(sftp.read("/a/b/sub/l.txt").await.unwrap(), b"shared");

            // Never through a shortcut, which could lead anywhere.
            shortcut(&env.pub_dir.path().join("dir.lnk"), env.outside.path());
            assert!(
                sftp.symlink("/a/b/notice.txt", "/a/b/dir.lnk/x.txt")
                    .await
                    .is_err()
            );
            assert!(!env.outside.path().join("x.txt").exists());

            // A relative link (as 0.1.0 made them) cannot be moved: it would lead elsewhere.
            std::os::windows::fs::symlink_file("notice.txt", env.pub_dir.path().join("rel.txt"))
                .unwrap();
            assert!(
                sftp.rename("/a/b/rel.txt", "/a/b/sub/rel.txt")
                    .await
                    .is_err()
            );
        }
        // Creating symbolic links needs a privilege that test accounts may lack.
        Err(e) => eprintln!("skipped: {e}"),
    }
    // Never to another folder.
    assert!(sftp.symlink("/h.txt", "/a/b/x.txt").await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_share_inside_the_home_keeps_its_own_rules() {
    let env = start().await;
    // The administrator keeps a read-only share inside alice's home.
    let inner = env.home.path().join("inner");
    std::fs::create_dir(&inner).unwrap();
    std::fs::write(inner.join("doc.txt"), b"doc").unwrap();
    let mut shares = (*env.state.shares()).clone();
    shares.add(share("inner", &inner, None)).unwrap();
    env.state.replace_shares(shares);
    let mut users = (*env.state.users()).clone();
    users
        .set_mounts(
            "alice",
            &[
                mount("/공용", "pub", "r"),
                mount("/a/b", "pub", "rwdm"),
                mount("/inner-ro", "inner", "r"),
            ],
        )
        .unwrap();
    env.state.replace_users(users);
    let sftp = sftp(env.port).await;

    // Reached through the home path, it is still the read-only share.
    assert_eq!(sftp.read("/inner/doc.txt").await.unwrap(), b"doc");
    assert!(sftp.write("/inner/x.txt", b"x").await.is_err());
    assert!(sftp.remove_file("/inner/doc.txt").await.is_err());
    assert!(!inner.join("x.txt").exists());
    // The same share mounted twice keeps each mount's permissions.
    assert!(sftp.write("/공용/y.txt", b"y").await.is_err());
    sftp.write("/a/b/y.txt", b"y").await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn lowering_a_mounts_permission_stops_open_writes() {
    let env = start().await;
    let sftp = sftp(env.port).await;
    let mut file = sftp
        .open_with_flags(
            "/a/b/f.txt",
            OpenFlags::CREATE | OpenFlags::WRITE | OpenFlags::TRUNCATE,
        )
        .await
        .unwrap();
    file.write_all(b"one").await.unwrap();
    file.flush().await.unwrap();

    let mut users = (*env.state.users()).clone();
    users
        .set_mounts(
            "alice",
            &[mount("/공용", "pub", "r"), mount("/a/b", "pub", "r")],
        )
        .unwrap();
    env.state.replace_users(users);

    let late = async {
        file.write_all(b"two").await?;
        file.flush().await
    };
    assert!(late.await.is_err(), "the next write is refused");
    assert_eq!(
        std::fs::read(env.pub_dir.path().join("f.txt")).unwrap(),
        b"one"
    );
}
