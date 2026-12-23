//! The one-time code that lets whoever installed the server make the first web console
//! administrator at the first login (docs/DESIGN.md §12.4). Without it, the first visitor to
//! a new console could take it over.
//!
//! Only its hash is kept, in the locked data folder, and only while there is no administrator.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::admins::AdminDb;
use crate::agents::sha256_hex;
use crate::config::DataDir;
use crate::fsutil::write_atomic;
use crate::reason::Reason;
use crate::update::now_unix;

/// How long a code works.
pub const TTL_SECS: u64 = 3600;

/// 32 characters that are not mistaken for one another.
const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
/// 80 random bits.
const LEN: usize = 16;

#[derive(Serialize, Deserialize)]
struct Pending {
    code_sha256: String,
    expires_unix: u64,
}

/// As typed by a person: any case, with or without dashes, `O` for `0`, `I` and `L` for `1`.
fn normal(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| match c.to_ascii_uppercase() {
            'O' => '0',
            'I' | 'L' => '1',
            c => c,
        })
        .collect()
}

/// Makes a new code, in place of any before it. Refused once there is an administrator.
pub fn issue(dir: &DataDir) -> anyhow::Result<String> {
    use ring::rand::SecureRandom;
    if !AdminDb::load(&dir.admins_file())?.is_empty() {
        return Err(Reason::AdminsExist.into());
    }
    let mut random = [0u8; LEN];
    ring::rand::SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| anyhow::anyhow!("no random numbers from the system"))?;
    let code: String = random
        .iter()
        .map(|b| ALPHABET[usize::from(b % 32)] as char)
        .collect();
    let pending = Pending {
        code_sha256: sha256_hex(code.as_bytes()),
        expires_unix: now_unix() + TTL_SECS,
    };
    write_atomic(
        &dir.setup_file(),
        toml::to_string_pretty(&pending)?.as_bytes(),
    )?;
    let groups: Vec<&str> = (0..LEN).step_by(4).map(|i| &code[i..i + 4]).collect();
    Ok(groups.join("-"))
}

fn matches_at(file: &Path, code: &str, now: u64) -> bool {
    let Some(p) = std::fs::read_to_string(file)
        .ok()
        .and_then(|t| toml::from_str::<Pending>(&t).ok())
    else {
        return false;
    };
    let given = sha256_hex(normal(code).as_bytes());
    let same = given.len() == p.code_sha256.len()
        && given
            .bytes()
            .zip(p.code_sha256.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0;
    same && now < p.expires_unix
}

/// Whether `code` is the outstanding one and still good.
pub fn matches(dir: &DataDir, code: &str) -> bool {
    matches_at(&dir.setup_file(), code, now_unix())
}

/// Forgets the code, once it was used or an administrator was added another way.
pub fn clear(dir: &DataDir) {
    let _ = std::fs::remove_file(dir.setup_file());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_works_as_typed_until_it_expires_or_is_replaced() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        assert!(!matches(&dir, ""));
        let code = issue(&dir).unwrap();
        assert_eq!(code.len(), LEN + 3);
        assert!(matches(&dir, &code));
        assert!(matches(&dir, &code.replace('-', "").to_lowercase()));
        assert!(!matches(&dir, "0000-0000-0000-0000"));
        assert!(!matches_at(
            &dir.setup_file(),
            &code,
            now_unix() + TTL_SECS + 1
        ));
        let text = std::fs::read_to_string(dir.setup_file()).unwrap();
        assert!(!text.contains(&code.replace('-', "")), "{text}");

        let second = issue(&dir).unwrap();
        assert!(!matches(&dir, &code) && matches(&dir, &second));
        clear(&dir);
        assert!(!matches(&dir, &second));
    }

    #[test]
    fn no_code_once_there_is_an_administrator() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = DataDir::new(tmp.path());
        let mut db = AdminDb::default();
        db.add("root", "correct horse").unwrap();
        db.save(&dir.admins_file()).unwrap();
        let e = issue(&dir).unwrap_err();
        assert_eq!(e.downcast_ref::<Reason>(), Some(&Reason::AdminsExist));
        assert!(!dir.setup_file().exists());
    }
}
