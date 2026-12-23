//! A real Daemun server in this process, and options and programs that log in to it with a
//! home folder of their own.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use daemun_client::{HostKeyPolicy, Options, Password, Target};
use daemun_core::config::Config;
use daemun_core::perm::Perm;
use daemun_core::users::UserDb;
use daemun_server::State;
use tokio::net::TcpListener;

pub const PASSWORD: &str = "correct-horse";

pub struct Server {
    pub port: u16,
    /// The account's home folder on the server.
    pub files: tempfile::TempDir,
    /// The home folder of the person at the client.
    pub home: tempfile::TempDir,
    _data: tempfile::TempDir,
}

/// Starts a server with the account `alice`, who may use a shell if `shell`.
pub async fn server(shell: bool) -> Server {
    let data = tempfile::tempdir().unwrap();
    let files = tempfile::tempdir().unwrap();
    let mut users = UserDb::default();
    users
        .add("alice", PASSWORD, files.path().to_path_buf(), Perm::ALL)
        .unwrap();
    users.set_shell("alice", shell).unwrap();
    let key = daemun_server::load_or_create_host_key(&data.path().join("hostkey")).unwrap();
    let ssh = Arc::new(daemun_server::ssh_config(&Config::default(), key));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(daemun_server::serve(
        listener,
        ssh,
        Arc::new(State::new(users, 2)),
        std::future::pending(),
    ));
    Server {
        port,
        files,
        home: tempfile::tempdir().unwrap(),
        _data: data,
    }
}

impl Server {
    pub fn options(&self, host_keys: HostKeyPolicy, password: &str) -> Options {
        options(self.port, self.home.path(), host_keys, password)
    }

    pub fn known_hosts(&self) -> PathBuf {
        self.home.path().join(".ssh").join("known_hosts")
    }

    /// Runs one of the built programs against this server, with `stdin` after the password.
    pub async fn program(
        &self,
        exe: &str,
        options: &[&str],
        rest: &[&str],
        stdin: &[u8],
    ) -> Output {
        let mut command = Command::new(exe);
        command
            .args(["-p", &self.port.to_string(), "--password-stdin"])
            .args(options)
            .arg("alice@127.0.0.1")
            .args(rest);
        self.start(command, [PASSWORD.as_bytes(), b"\n", stdin].concat())
            .await
    }

    pub async fn start(&self, mut command: Command, stdin: Vec<u8>) -> Output {
        command
            .env("HOME", self.home.path())
            .env("USERPROFILE", self.home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        tokio::task::spawn_blocking(move || {
            let mut child = command.spawn().unwrap();
            let mut input = child.stdin.take().unwrap();
            let typing = std::thread::spawn(move || {
                // The program may end without reading it all.
                let _ = std::io::Write::write_all(&mut input, &stdin);
            });
            let output = child.wait_with_output().unwrap();
            typing.join().unwrap();
            output
        })
        .await
        .unwrap()
    }
}

pub fn options(port: u16, home: &Path, host_keys: HostKeyPolicy, password: &str) -> Options {
    Options {
        target: Target::parse("alice@127.0.0.1", port).unwrap(),
        ssh_dir: home.join(".ssh"),
        host_keys,
        keys: Vec::new(),
        password: Password::Given(password.into()),
    }
}
