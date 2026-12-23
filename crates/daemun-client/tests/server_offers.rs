//! This crate turns on russh features that a workspace build then gives the server as well.
//! What Daemun offers in the key exchange must stay as it is without them (docs/DESIGN.md §5).

mod common;

use daemun_core::remote::SftpShare;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

const CIPHERS: &str =
    "chacha20-poly1305@openssh.com,aes256-gcm@openssh.com,aes256-ctr,aes192-ctr,aes128-ctr";
const MACS: &str =
    "hmac-sha2-512-etm@openssh.com,hmac-sha2-256-etm@openssh.com,hmac-sha2-512,hmac-sha2-256";

/// The name lists of the peer's KEXINIT: key exchange, host key, then cipher, MAC and
/// compression, each once per direction.
async fn offers(tcp: TcpStream) -> Vec<String> {
    let mut tcp = BufReader::new(tcp);
    tcp.write_all(b"SSH-2.0-Offers\r\n").await.unwrap();
    tcp.read_until(b'\n', &mut Vec::new()).await.unwrap();
    let mut packet = vec![0; tcp.read_u32().await.unwrap() as usize];
    tcp.read_exact(&mut packet).await.unwrap();
    // Padding length, message number, cookie.
    assert_eq!(packet[1], 20, "not a KEXINIT");
    let mut rest = &packet[1 + 1 + 16..];
    let mut lists = Vec::new();
    for _ in 0..8 {
        let (len, after) = rest.split_first_chunk().unwrap();
        let (list, after) = after.split_at(u32::from_be_bytes(*len) as usize);
        lists.push(String::from_utf8(list.to_vec()).unwrap());
        rest = after;
    }
    lists
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_offers_what_it_always_did() {
    let server = common::server(false).await;
    let tcp = TcpStream::connect(("127.0.0.1", server.port))
        .await
        .unwrap();
    let kex = "curve25519-sha256,curve25519-sha256@libssh.org,ext-info-s,\
               kex-strict-s-v00@openssh.com";
    let expected = [
        kex,
        "ssh-ed25519",
        CIPHERS,
        CIPHERS,
        MACS,
        MACS,
        "none",
        "none",
    ];
    assert_eq!(offers(tcp).await, expected);
}

/// The host key algorithms matter most here: a remote server with several keys would show
/// another one than the share trusts.
#[tokio::test(flavor = "multi_thread")]
async fn the_sftp_relay_offers_what_it_always_did() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let share = SftpShare {
        host: "127.0.0.1".into(),
        port: listener.local_addr().unwrap().port(),
        user: "x".into(),
        ..Default::default()
    };
    let probe = tokio::spawn(async move {
        daemun_server::remote::sftp::Pool::probe(&share, None).await;
    });
    let (tcp, _) = listener.accept().await.unwrap();
    let kex = "curve25519-sha256,curve25519-sha256@libssh.org,ext-info-c,\
               kex-strict-c-v00@openssh.com";
    let keys = "ssh-ed25519,rsa-sha2-512,rsa-sha2-256,ssh-rsa";
    let expected = [kex, keys, CIPHERS, CIPHERS, MACS, MACS, "none", "none"];
    assert_eq!(offers(tcp).await, expected);
    probe.abort();
}
