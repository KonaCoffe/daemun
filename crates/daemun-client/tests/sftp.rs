//! `daemun-sftp` against a Daemun server, and against a server that lies.

mod common;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Output;

use common::{Server, server};
use daemun_client::Error;
use daemun_client::sftp::{Command, Sftp};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status,
    StatusCode,
};

const SFTP: &str = env!("CARGO_BIN_EXE_daemun-sftp");
const NEW: &[&str] = &["--host-key", "accept-new"];

/// Runs `lines` from stdin, in the local folder `dir`.
async fn sftp(server: &Server, dir: &Path, lines: &str) -> Output {
    let lines = format!("lcd \"{}\"\n{lines}", dir.display());
    server.program(SFTP, NEW, &[], lines.as_bytes()).await
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

/// Every file under `dir` with its content; folders have none.
fn tree(dir: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(dir).unwrap().to_str().unwrap();
            let name = name.replace('\\', "/");
            if path.is_dir() {
                found.insert(name, None);
                folders.push(path);
            } else {
                found.insert(name, Some(std::fs::read(&path).unwrap()));
            }
        }
    }
    found
}

#[tokio::test(flavor = "multi_thread")]
async fn a_file_goes_there_and_back() {
    let server = server(false).await;
    let here = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..3_000_001u32).map(|i| (i ^ (i >> 9)) as u8).collect();
    std::fs::write(here.path().join("my report 한글.bin"), &data).unwrap();
    let batch = here.path().join("batch.txt");
    let lines = format!(
        "# made for this test\r\nlcd \"{}\"\r\nput \"my report 한글.bin\"\r\nls\r\n\
         rename \"my report 한글.bin\" second.bin\r\nget second.bin back.bin\r\n\
         rm second.bin\r\nls\r\nexit\r\nnot reached\r\n",
        here.path().display()
    );
    std::fs::write(&batch, lines).unwrap();

    let options = [NEW, &["-b", batch.to_str().unwrap()]].concat();
    let o = server.program(SFTP, &options, &[], b"").await;
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let listed = stdout(&o);
    let lines: Vec<&str> = listed.lines().map(str::trim).collect();
    assert_eq!(lines, ["3000001  my report 한글.bin"], "one ls, then none");
    assert!(std::fs::read(here.path().join("back.bin")).unwrap() == data);
    assert!(tree(server.files.path()).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_folder_goes_there_and_back() {
    let server = server(false).await;
    let here = tempfile::tempdir().unwrap();
    let docs = here.path().join("docs");
    std::fs::create_dir_all(docs.join("a/b")).unwrap();
    std::fs::create_dir(docs.join("empty folder")).unwrap();
    std::fs::write(docs.join("top.txt"), "top").unwrap();
    std::fs::write(docs.join("a/b/deep.bin"), vec![7; 400_000]).unwrap();
    std::fs::write(docs.join("a/nothing"), "").unwrap();

    let lines = "mkdir in\nput -r docs\nput -r docs in\nput -r docs copy\n\
                 mkdir merged\ncd merged\nlcd docs\nput -r .\nlcd ..\ncd /\n\
                 get -r docs/ back\nget -r in all\n";
    let o = sftp(&server, here.path(), lines).await;
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let expected = tree(&docs);
    let there = server.files.path();
    for copy in ["docs", "in/docs", "copy", "merged"] {
        assert!(tree(&there.join(copy)) == expected, "{copy}");
    }
    for copy in ["back", "all/docs"] {
        assert!(tree(&here.path().join(copy)) == expected, "{copy}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn it_starts_in_the_given_folder_and_shows_both_sides() {
    let server = server(false).await;
    std::fs::create_dir_all(server.files.path().join("logs/old")).unwrap();
    std::fs::write(server.files.path().join("logs/today"), "12345").unwrap();
    let here = tempfile::tempdir().unwrap();
    std::fs::write(here.path().join("mine"), "123").unwrap();

    let mut command = std::process::Command::new(SFTP);
    command
        .current_dir(here.path())
        .args(["-p", &server.port.to_string(), "--password-stdin"])
        .args(NEW)
        .arg("alice@127.0.0.1:logs");
    let lines = format!(
        "{}\npwd\nls\ncd ..\npwd\nls logs/today\nlls\n",
        common::PASSWORD
    );
    let o = server.start(command, lines.into_bytes()).await;
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let shown = stdout(&o);
    let words: Vec<Vec<&str>> = shown
        .lines()
        .map(|l| l.split_whitespace().collect())
        .collect();
    let expected: [&[&str]; 6] = [
        &["/logs"],
        &["<DIR>", "old"],
        &["5", "today"],
        &["/"],
        &["5", "/logs/today"],
        &["3", "mine"],
    ];
    assert_eq!(words, expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_first_failed_line_ends_a_batch() {
    let server = server(false).await;
    let here = tempfile::tempdir().unwrap();
    std::fs::create_dir(here.path().join("folder")).unwrap();
    for (bad, why) in [
        ("get missing", "/missing: "),
        ("put missing", "missing: "),
        ("put folder", "put -r"),
        ("get a b c", "usage: get [-r] remote [local]"),
        ("rm -r folder", "no option -r"),
        ("cd missing", "/missing: "),
    ] {
        let o = sftp(&server, here.path(), &format!("{bad}\nmkdir after\n")).await;
        assert_eq!(o.status.code(), Some(1), "{bad}");
        let err = stderr(&o);
        assert!(err.contains("daemun-sftp: line 2: "), "{bad}: {err}");
        assert!(err.contains(why), "{bad}: {err}");
        assert!(!server.files.path().join("after").exists(), "{bad}");
    }
}

/// Serves one folder whose entries have the given names, each a file with its name as content.
struct Liar {
    names: Option<Vec<&'static str>>,
    open: String,
}

impl russh_sftp::server::Handler for Liar {
    type Error = StatusCode;

    fn unimplemented(&self) -> StatusCode {
        StatusCode::OpUnsupported
    }

    async fn realpath(&mut self, id: u32, _: SftpString) -> Result<Name, StatusCode> {
        let files = vec![File::dummy("/")];
        Ok(Name { id, files })
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Result<Attrs, StatusCode> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(if path == "/loot" { 0o040755 } else { 0o100644 });
        Ok(Attrs { id, attrs })
    }

    async fn opendir(&mut self, id: u32, _: SftpString) -> Result<Handle, StatusCode> {
        let handle = "folder".into();
        Ok(Handle { id, handle })
    }

    async fn readdir(&mut self, id: u32, _: SftpHandle) -> Result<Name, StatusCode> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(0o100644);
        let names = self.names.take().ok_or(StatusCode::Eof)?;
        let files = names.into_iter().map(|n| File::new(n, attrs.clone()));
        let files = files.collect();
        Ok(Name { id, files })
    }

    async fn open(
        &mut self,
        id: u32,
        path: SftpString,
        _: OpenFlags,
        _: FileAttributes,
    ) -> Result<Handle, StatusCode> {
        self.open = path;
        let handle = "file".into();
        Ok(Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        _: SftpHandle,
        offset: u64,
        _: u32,
    ) -> Result<Data, StatusCode> {
        let data = self.open.clone().into_bytes();
        match offset {
            0 => Ok(Data { id, data }),
            _ => Err(StatusCode::Eof),
        }
    }

    async fn close(&mut self, id: u32, _: SftpHandle) -> Result<Status, StatusCode> {
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_cannot_write_outside_the_chosen_folder() {
    let mut names = vec![
        "../escaped",
        "/tmp/daemun-client-escaped",
        "sub/file",
        "..\\escaped",
        "C:\\escaped",
        "\u{1b}[2Jname",
        "",
    ];
    if cfg!(windows) {
        names.extend(["C:escaped", "good.txt:stream", "NUL", "com1.txt", "dot."]);
    }
    let bad = names.len();
    names.push("good.txt");

    let outer = tempfile::tempdir().unwrap();
    let here = outer.path().join("downloads");
    std::fs::create_dir(&here).unwrap();
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let liar = Liar {
        names: Some(names),
        open: String::new(),
    };
    russh_sftp::server::run(theirs, liar).await;
    let session = SftpSession::new(ours).await.unwrap();
    let mut sftp = Sftp::new(session, here, false).await.unwrap();
    let get = Command::parse("get -r /loot").unwrap().unwrap();
    let end = sftp.run(get).await;

    assert!(
        matches!(&end, Err(Error::LeftOut(n)) if *n == bad),
        "{end:?}"
    );
    let expected = [
        ("downloads", None),
        ("downloads/loot", None),
        ("downloads/loot/good.txt", Some(&b"/loot/good.txt"[..])),
    ];
    let expected = expected.map(|(name, data)| (name.to_string(), data.map(<[u8]>::to_vec)));
    assert_eq!(tree(outer.path()), BTreeMap::from(expected));
    assert!(!Path::new("/tmp/daemun-client-escaped").exists());
}
