//! One logged-in connection (docs/DESIGN.md §27).

use std::borrow::Cow;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use russh::client::{self, GexParams, Handle};
use russh::keys::{Algorithm, EcdsaCurve, HashAlg};
use russh::{Channel, ChannelMsg, Disconnect, Preferred, SshId};
use russh::{cipher, compression, kex, mac};
use russh_sftp::client::SftpSession;
use tokio::net::TcpStream;
use tokio::sync::mpsc;

use crate::hostkey::HostKeys;
use crate::term::Size;
use crate::{Error, Options, Target, auth};

/// For each address the host name has.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// After this much silence the server is asked whether it is still there. The fourth
/// unanswered question ends the connection.
const KEEPALIVE: Duration = Duration::from_secs(15);

/// What this client offers. More than Daemun itself speaks, to reach older servers and
/// devices, but nothing that rests on SHA-1 or CBC.
const ALGORITHMS: Preferred = Preferred {
    kex: Cow::Borrowed(&[
        kex::CURVE25519,
        kex::CURVE25519_PRE_RFC_8731,
        kex::ECDH_SHA2_NISTP256,
        kex::ECDH_SHA2_NISTP384,
        kex::ECDH_SHA2_NISTP521,
        kex::DH_GEX_SHA256,
        kex::DH_G16_SHA512,
        kex::DH_G18_SHA512,
        kex::DH_G14_SHA256,
        kex::EXTENSION_SUPPORT_AS_CLIENT,
        kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
    ]),
    key: Cow::Borrowed(&[
        Algorithm::Ed25519,
        Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP256,
        },
        Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP384,
        },
        Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP521,
        },
        Algorithm::Rsa {
            hash: Some(HashAlg::Sha512),
        },
        Algorithm::Rsa {
            hash: Some(HashAlg::Sha256),
        },
    ]),
    host_key_certificates: Cow::Borrowed(&[]),
    cipher: Cow::Borrowed(&[
        cipher::CHACHA20_POLY1305,
        cipher::AES_256_GCM,
        cipher::AES_128_GCM,
        cipher::AES_256_CTR,
        cipher::AES_192_CTR,
        cipher::AES_128_CTR,
    ]),
    mac: Cow::Borrowed(&[
        mac::HMAC_SHA512_ETM,
        mac::HMAC_SHA256_ETM,
        mac::HMAC_SHA512,
        mac::HMAC_SHA256,
    ]),
    compression: Cow::Borrowed(&[compression::NONE]),
};

pub struct Session {
    ssh: Handle<HostKeys>,
}

/// The terminal a remote program is given.
pub struct Pty {
    pub term: String,
    pub size: Size,
}

/// What a remote program is connected to on this side.
pub struct Io<'a> {
    pub input: mpsc::Receiver<Vec<u8>>,
    /// New sizes for its terminal.
    pub sizes: mpsc::Receiver<Size>,
    pub out: &'a mut (dyn Write + Send),
    pub err: &'a mut (dyn Write + Send),
}

/// Connects, checks the server's key, and logs in.
pub async fn connect(opts: &Options) -> Result<Session, Error> {
    let tcp = dial(&opts.target).await?;
    let host_keys = HostKeys::new(opts);
    let config = client::Config {
        client_id: SshId::Standard(
            concat!("SSH-2.0-DaemunClient_", env!("CARGO_PKG_VERSION")).into(),
        ),
        preferred: Preferred {
            key: host_keys.known_first(ALGORITHMS.key.into_owned())?.into(),
            ..ALGORITHMS
        },
        // russh asks for 3072 bits and up. Older servers have 2048 at most, as OpenSSH allows.
        gex: GexParams::new(2048, 3072, 8192)?,
        keepalive_interval: Some(KEEPALIVE),
        ..Default::default()
    };
    let mut ssh = client::connect_stream(Arc::new(config), tcp, host_keys).await?;
    auth::login(&mut ssh, opts).await?;
    Ok(Session { ssh })
}

async fn dial(target: &Target) -> Result<TcpStream, Error> {
    let failed = |why: String| Error::Connect {
        to: target.address(),
        why,
    };
    let addresses = tokio::net::lookup_host((target.host.as_str(), target.port))
        .await
        .map_err(|e| failed(e.to_string()))?;
    let mut why = "the name has no address".to_string();
    for address in addresses {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(tcp)) => {
                // Without it every typed key would wait for the answer to the one before.
                tcp.set_nodelay(true)?;
                return Ok(tcp);
            }
            Ok(Err(e)) => why = e.to_string(),
            Err(_) => why = "no answer".into(),
        }
    }
    Err(failed(why))
}

impl Session {
    /// Runs `command`, or the account's shell, until it ends. Returns its exit code.
    pub async fn run(
        &self,
        command: Option<&str>,
        pty: Option<&Pty>,
        mut io: Io<'_>,
    ) -> Result<u32, Error> {
        let mut channel = self.ssh.channel_open_session().await?;
        if let Some(Pty { term, size }) = pty {
            channel
                .request_pty(true, term, size.cols.into(), size.rows.into(), 0, 0, &[])
                .await?;
            accepted(&mut channel, "a terminal").await?;
        }
        match command {
            Some(command) => channel.exec(true, command).await?,
            None => channel.request_shell(true).await?,
        }
        accepted(
            &mut channel,
            "to run it: this account may not have the right to use a shell",
        )
        .await?;

        let (mut from, to) = channel.split();
        let to = Arc::new(to);
        // Apart from the loop below: while the server takes no more input, its output must
        // still be read, or both sides wait for ever.
        let keyboard = to.clone();
        let typing = tokio::spawn(async move {
            while let Some(data) = io.input.recv().await {
                keyboard.data_bytes(data).await?;
            }
            keyboard.eof().await
        });
        let mut end = Err(Error::Closed);
        loop {
            tokio::select! {
                message = from.wait() => match message {
                    Some(ChannelMsg::Data { data }) => {
                        io.out.write_all(&data)?;
                        io.out.flush()?;
                    }
                    Some(ChannelMsg::ExtendedData { data, ext: 1 }) => {
                        io.err.write_all(&data)?;
                        io.err.flush()?;
                    }
                    Some(ChannelMsg::ExitStatus { exit_status }) => end = Ok(exit_status),
                    Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                        end = Err(Error::Killed(crate::printable(&format!("{signal_name:?}"))));
                    }
                    Some(_) => {}
                    None => break,
                },
                Some(size) = io.sizes.recv() => {
                    to.window_change(size.cols.into(), size.rows.into(), 0, 0).await?;
                }
            }
        }
        typing.abort();
        end
    }

    pub async fn sftp(&self) -> Result<SftpSession, Error> {
        let mut channel = self.ssh.channel_open_session().await?;
        channel.request_subsystem(true, "sftp").await?;
        accepted(&mut channel, "SFTP").await?;
        let config = russh_sftp::client::Config {
            // The default 10 seconds are short for a disk that has to spin up.
            request_timeout_secs: 60,
            ..Default::default()
        };
        Ok(SftpSession::new_with_config(channel.into_stream(), config).await?)
    }

    /// Says goodbye, so the server does not have to notice a dropped connection.
    pub async fn close(self) {
        let _ = self.ssh.disconnect(Disconnect::ByApplication, "", "").await;
        let _ = tokio::time::timeout(Duration::from_secs(1), self.ssh).await;
    }
}

/// Waits for the server's answer to the request just sent on `channel`.
async fn accepted(channel: &mut Channel<client::Msg>, what: &'static str) -> Result<(), Error> {
    loop {
        match channel.wait().await {
            Some(ChannelMsg::Success) => return Ok(()),
            Some(ChannelMsg::Failure) => return Err(Error::Refused(what)),
            Some(_) => {}
            None => return Err(Error::Closed),
        }
    }
}
