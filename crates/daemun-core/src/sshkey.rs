//! Public keys an account may log in with (docs/DESIGN.md §7.2): the lines of an
//! `authorized_keys` file, without options.

use ring::digest;

use crate::reason::Reason;
use crate::secret::{base64_decode, base64_encode};

/// Shorter RSA keys are refused.
pub const MIN_RSA_BITS: usize = 2048;
/// Keys one account may have.
pub const MAX_KEYS: usize = 64;
/// Longest comment kept, in characters.
const MAX_COMMENT: usize = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshKey {
    pub algorithm: String,
    /// The key itself, as SSH sends it.
    pub blob: Vec<u8>,
    pub comment: String,
}

fn bad(detail: &str) -> Reason {
    Reason::InvalidSshKey {
        detail: detail.into(),
    }
}

/// The next length-prefixed string of an SSH blob.
fn take<'a>(blob: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (len, rest) = blob.split_at_checked(4)?;
    let len = u32::from_be_bytes(len.try_into().ok()?) as usize;
    let (value, rest) = rest.split_at_checked(len)?;
    *blob = rest;
    Some(value)
}

fn check_blob(algorithm: &str, blob: &[u8]) -> Result<(), Reason> {
    let broken = || bad("the key is cut off or damaged");
    let mut rest = blob;
    if take(&mut rest).ok_or_else(broken)? != algorithm.as_bytes() {
        return Err(bad("the key is not of the type its line names"));
    }
    match algorithm {
        "ssh-ed25519" => {
            if take(&mut rest).ok_or_else(broken)?.len() != 32 {
                return Err(broken());
            }
        }
        "ecdsa-sha2-nistp256" | "ecdsa-sha2-nistp384" | "ecdsa-sha2-nistp521" => {
            take(&mut rest).ok_or_else(broken)?;
            take(&mut rest).ok_or_else(broken)?;
        }
        "ssh-rsa" => {
            take(&mut rest).ok_or_else(broken)?;
            let n = take(&mut rest).ok_or_else(broken)?;
            // An mpint: a leading zero byte only keeps it positive.
            let n = n.strip_prefix(&[0]).unwrap_or(n);
            let bits = n
                .first()
                .map_or(0, |b| n.len() * 8 - b.leading_zeros() as usize);
            if bits < MIN_RSA_BITS {
                return Err(bad("RSA keys need at least 2048 bits"));
            }
        }
        _ => {
            return Err(bad(
                "only Ed25519, ECDSA (nistp256, 384, 521) and RSA keys are accepted",
            ));
        }
    }
    if rest.is_empty() {
        Ok(())
    } else {
        Err(broken())
    }
}

impl SshKey {
    /// One line of a `.pub` or `authorized_keys` file: `ssh-ed25519 AAAA... comment`.
    pub fn parse(line: &str) -> Result<Self, Reason> {
        let line = line.trim();
        if line.contains("PRIVATE KEY") {
            return Err(bad("this is a private key; give the .pub file"));
        }
        if line.contains(['\r', '\n']) {
            return Err(bad("one key per line"));
        }
        let mut parts = line.splitn(3, char::is_whitespace);
        let (Some(algorithm), Some(data)) = (parts.next(), parts.next()) else {
            return Err(bad("expected a line such as 'ssh-ed25519 AAAA... name'"));
        };
        let blob = base64_decode(data).ok_or_else(|| {
            bad("expected a line such as 'ssh-ed25519 AAAA... name', without options")
        })?;
        check_blob(algorithm, &blob)?;
        let comment = parts
            .next()
            .unwrap_or_default()
            .trim()
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_COMMENT)
            .collect();
        Ok(Self {
            algorithm: algorithm.into(),
            blob,
            comment,
        })
    }

    /// The line, in the form it is stored.
    pub fn line(&self) -> String {
        let data = base64_encode(&self.blob);
        format!("{} {data} {}", self.algorithm, self.comment)
            .trim_end()
            .to_string()
    }

    /// `SHA256:...`, as `ssh-keygen -l` prints it.
    pub fn fingerprint(&self) -> String {
        let hash = digest::digest(&digest::SHA256, &self.blob);
        format!(
            "SHA256:{}",
            base64_encode(hash.as_ref()).trim_end_matches('=')
        )
    }
}

/// `lines` in stored form, each a valid key and none twice.
pub fn normalize(lines: &[String]) -> Result<Vec<String>, Reason> {
    let mut keys: Vec<SshKey> = Vec::with_capacity(lines.len());
    for line in lines {
        let key = SshKey::parse(line)?;
        if keys.iter().any(|k| k.blob == key.blob) {
            return Err(Reason::DuplicateSshKey {
                fingerprint: key.fingerprint(),
            });
        }
        keys.push(key);
    }
    if keys.len() > MAX_KEYS {
        return Err(bad("too many keys for one account"));
    }
    Ok(keys.iter().map(SshKey::line).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJdD7y3aLq454yWBdwLWbieU1ebz9/cu7/QEXn9OIeZJ";

    fn field(out: &mut Vec<u8>, v: &[u8]) {
        out.extend((v.len() as u32).to_be_bytes());
        out.extend(v);
    }

    fn rsa(bits: usize) -> String {
        let mut blob = Vec::new();
        field(&mut blob, b"ssh-rsa");
        field(&mut blob, &[1, 0, 1]);
        let mut n = vec![0u8];
        n.extend(vec![0xff; bits / 8]);
        field(&mut blob, &n);
        format!("ssh-rsa {}", base64_encode(&blob))
    }

    #[test]
    fn a_line_round_trips_with_its_fingerprint() {
        let k = SshKey::parse(&format!("  {ED}  alice at work \r\n")).unwrap();
        assert_eq!(k.comment, "alice at work");
        assert_eq!(k.line(), format!("{ED} alice at work"));
        // From `ssh-keygen -lf`.
        assert_eq!(
            k.fingerprint(),
            "SHA256:T7SvZ2cslqpPj6nKzitCBHHlpVF3r3MvLwmFL0fk0IE"
        );
    }

    #[test]
    fn what_is_not_a_strong_public_key_is_refused() {
        for line in [
            "",
            "ssh-ed25519",
            "ssh-ed25519 AAAA",
            "ssh-dss AAAAB3NzaC1kc3M=",
            &ED.replace("ssh-ed25519 ", "ssh-rsa "),
            &format!("command=\"x\" {ED}"),
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            &rsa(1024),
        ] {
            assert!(SshKey::parse(line).is_err(), "{line}");
        }
        assert!(SshKey::parse(&rsa(2048)).is_ok());
    }

    #[test]
    fn a_key_counts_once_whatever_its_comment() {
        let two = [format!("{ED} a"), format!("{ED} b")];
        assert!(matches!(
            normalize(&two),
            Err(Reason::DuplicateSshKey { .. })
        ));
        assert_eq!(normalize(&two[..1]).unwrap(), [format!("{ED} a")]);
    }
}
