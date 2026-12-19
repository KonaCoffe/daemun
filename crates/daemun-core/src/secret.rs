//! Passwords and keys for remote shares (docs/DESIGN.md §16.9). On disk they are sealed with
//! DPAPI for the machine and Daemun's own entropy and written as `dpapi:v2:<base64>`; a value
//! typed by an administrator stays plain in memory only until the file is saved. `Debug`
//! never shows either form.
//!
//! On Linux and macOS there is no DPAPI: see the Unix `imp` below.
//!
//! 0.1.0 sealed without entropy as `dpapi:<base64>`, which any program on the machine could
//! open with one call. Those are still read, and sealed again the v2 way on the next save.
//! The entropy is in daemun.exe, so this only raises the bar: the data folder's ACL (§7.1)
//! is what keeps other local users away.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const PREFIX: &str = "dpapi:";
/// After `PREFIX`. Base64 has no `:`, so a 0.1.0 value never starts with it.
const V2: &str = "v2:";
/// Passed to DPAPI with every v2 value: a caller without it cannot unseal them.
const ENTROPY: &[u8] = b"Daemun remote share secret (dpapi v2)";

#[derive(Clone, PartialEq, Eq)]
pub enum Secret {
    /// As stored: `dpapi:v2:<base64>`, or `dpapi:<base64>` from 0.1.0.
    Sealed(String),
    /// As typed; must be sealed before it is written anywhere.
    Plain(String),
}

impl Secret {
    pub fn plain(s: impl Into<String>) -> Self {
        Secret::Plain(s.into())
    }

    /// The secret in clear, for logging in to the remote server. Never log it.
    pub fn reveal(&self) -> anyhow::Result<String> {
        match self {
            Secret::Plain(p) => Ok(p.clone()),
            Secret::Sealed(s) => {
                let b64 = s.strip_prefix(PREFIX).unwrap_or(s);
                let (b64, entropy) = match b64.strip_prefix(V2) {
                    Some(b64) => (b64, Some(ENTROPY)),
                    None => (b64, None),
                };
                let bytes = base64_decode(b64)
                    .ok_or_else(|| anyhow::anyhow!("stored secret is not valid base64"))?;
                let clear = imp::unprotect(&bytes, entropy)?;
                String::from_utf8(clear).map_err(|_| anyhow::anyhow!("stored secret is not text"))
            }
        }
    }

    /// Seals a plain value for this machine, and seals a 0.1.0 value again the v2 way.
    /// Other sealed values are left as they are, so saving does not change them.
    pub fn seal(&mut self) -> anyhow::Result<()> {
        let clear = match self {
            Secret::Plain(p) => p.clone(),
            Secret::Sealed(_) if self.is_legacy() => match self.reveal() {
                Ok(clear) => clear,
                // From another computer: kept, and reported when it is used.
                Err(_) => return Ok(()),
            },
            Secret::Sealed(_) => return Ok(()),
        };
        let sealed = imp::protect(clear.as_bytes(), ENTROPY)?;
        *self = Secret::Sealed(format!("{PREFIX}{V2}{}", base64_encode(&sealed)));
        Ok(())
    }

    /// Sealed by 0.1.0, without Daemun's entropy.
    fn is_legacy(&self) -> bool {
        matches!(self, Secret::Sealed(s) if !s.strip_prefix(PREFIX).unwrap_or(s).starts_with(V2))
    }

    pub fn is_sealed(&self) -> bool {
        matches!(self, Secret::Sealed(_))
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Secret::Sealed(v) => s.serialize_str(v),
            Secret::Plain(_) => Err(serde::ser::Error::custom(
                "a secret must be sealed before it is written",
            )),
        }
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(if s.starts_with(PREFIX) {
            Secret::Sealed(s)
        } else {
            Secret::Plain(s)
        })
    }
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn base64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let text = text.trim_end_matches('=');
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = B64.iter().position(|&b| b == c)? as u32;
        acc = acc << 6 | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
        CryptProtectData, CryptUnprotectData,
    };

    fn run(
        data: &[u8],
        f: impl FnOnce(*const CRYPT_INTEGER_BLOB, *mut CRYPT_INTEGER_BLOB) -> windows::core::Result<()>,
    ) -> anyhow::Result<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(data.len())?,
            pbData: data.as_ptr() as *mut u8,
        };
        let mut output = CRYPT_INTEGER_BLOB::default();
        f(&input, &mut output)?;
        // SAFETY: on success DPAPI returns a LocalAlloc'd buffer of cbData bytes, freed below.
        let bytes =
            unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize) }.to_vec();
        unsafe {
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
        }
        Ok(bytes)
    }

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    pub fn protect(data: &[u8], entropy: &[u8]) -> anyhow::Result<Vec<u8>> {
        let entropy = blob(entropy);
        run(data, |input, output| unsafe {
            CryptProtectData(
                input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
        .map_err(|e| anyhow::anyhow!("sealing a secret with DPAPI failed: {e}"))
    }

    /// How 0.1.0 sealed: for the test of reading its files.
    #[cfg(test)]
    pub fn protect_without_entropy(data: &[u8]) -> Vec<u8> {
        run(data, |input, output| unsafe {
            CryptProtectData(
                input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
        .unwrap()
    }

    pub fn unprotect(data: &[u8], entropy: Option<&[u8]>) -> anyhow::Result<Vec<u8>> {
        let entropy = entropy.map(blob);
        run(data, |input, output| unsafe {
            CryptUnprotectData(
                input,
                None,
                entropy.as_ref().map(|e| e as *const _),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                output,
            )
        })
        .map_err(|e| {
            anyhow::anyhow!(
                "opening a stored secret failed ({e}); it was sealed on another computer, so enter it again"
            )
        })
    }
}

/// Where the Unix key file is: set by `acl::secure_data_dir` before anything is sealed.
#[cfg(unix)]
static KEY_DIR: std::sync::Mutex<Option<std::path::PathBuf>> = std::sync::Mutex::new(None);

/// Unix: seal with the key in `<dir>/secret.key` from now on.
#[cfg(unix)]
pub fn use_key_dir(dir: &std::path::Path) {
    *KEY_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir.to_path_buf());
}

#[cfg(not(unix))]
pub fn use_key_dir(_dir: &std::path::Path) {}

/// Unix has no DPAPI. Values are sealed with AES-256-GCM under a random key kept in the
/// data folder (`secret.key`, mode 0600, the folder itself 0700); the entropy is the
/// associated data. They keep the `dpapi:v2:` tag so the file format is the same on every
/// platform; a value sealed on another machine does not open here, as on Windows.
/// Without a data folder (library tests) the key lives only in memory for this process.
#[cfg(unix)]
mod imp {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    use std::sync::Mutex;

    use anyhow::Context;
    use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
    use ring::rand::{SecureRandom, SystemRandom};

    const KEY_FILE: &str = "secret.key";
    const KEY_LEN: usize = 32;

    static MEMORY_KEY: Mutex<Option<[u8; KEY_LEN]>> = Mutex::new(None);

    fn random<const N: usize>() -> anyhow::Result<[u8; N]> {
        let mut b = [0u8; N];
        SystemRandom::new()
            .fill(&mut b)
            .map_err(|_| anyhow::anyhow!("no random numbers"))?;
        Ok(b)
    }

    fn key() -> anyhow::Result<LessSafeKey> {
        let dir = super::KEY_DIR
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let bytes = match dir {
            Some(dir) => file_key(&dir.join(KEY_FILE))?,
            None => {
                let mut k = MEMORY_KEY.lock().unwrap_or_else(|e| e.into_inner());
                match *k {
                    Some(b) => b,
                    None => *k.insert(random()?),
                }
            }
        };
        let unbound =
            UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| anyhow::anyhow!("bad secret key"))?;
        Ok(LessSafeKey::new(unbound))
    }

    fn file_key(path: &std::path::Path) -> anyhow::Result<[u8; KEY_LEN]> {
        match std::fs::read(path) {
            Ok(b) => b
                .try_into()
                .map_err(|_| anyhow::anyhow!("{} is not a Daemun key", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let b: [u8; KEY_LEN] = random()?;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .with_context(|| format!("creating {}", path.display()))?;
                f.write_all(&b)?;
                f.sync_all()?;
                Ok(b)
            }
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn protect(data: &[u8], entropy: &[u8]) -> anyhow::Result<Vec<u8>> {
        let key = key()?;
        let nonce: [u8; NONCE_LEN] = random()?;
        let mut sealed = data.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(entropy),
            &mut sealed,
        )
        .map_err(|_| anyhow::anyhow!("sealing failed"))?;
        let mut out = nonce.to_vec();
        out.extend(sealed);
        Ok(out)
    }

    pub fn unprotect(data: &[u8], entropy: Option<&[u8]>) -> anyhow::Result<Vec<u8>> {
        let entropy = entropy
            .ok_or_else(|| anyhow::anyhow!("this secret was sealed by Daemun 0.1.0 on Windows"))?;
        if data.len() < NONCE_LEN {
            anyhow::bail!("stored secret is too short");
        }
        let (nonce, sealed) = data.split_at(NONCE_LEN);
        let nonce =
            Nonce::try_assume_unique_for_key(nonce).map_err(|_| anyhow::anyhow!("bad nonce"))?;
        let mut buf = sealed.to_vec();
        let clear = key()?
            .open_in_place(nonce, Aad::from(entropy), &mut buf)
            .map_err(|_| anyhow::anyhow!("stored secret does not open with this machine's key"))?;
        Ok(clear.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for n in 0..40u8 {
            let data: Vec<u8> = (0..n).map(|i| i.wrapping_mul(37)).collect();
            assert_eq!(base64_decode(&base64_encode(&data)).unwrap(), data);
        }
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
    }

    #[test]
    fn seals_and_reveals() {
        let mut s = Secret::plain("hunter2-한글");
        assert!(
            serde_json::to_string(&s).is_err(),
            "plain secrets are never written"
        );
        s.seal().unwrap();
        let text = serde_json::to_string(&s).unwrap();
        assert!(
            text.starts_with("\"dpapi:v2:") && !text.contains("hunter2"),
            "{text}"
        );
        let back: Secret = serde_json::from_str(&text).unwrap();
        assert_eq!(back.reveal().unwrap(), "hunter2-한글");
        assert_eq!(format!("{back:?}"), "Secret(***)");
        // Without Daemun's entropy, DPAPI does not open it.
        let b64 = text.trim_matches('"').strip_prefix("dpapi:v2:").unwrap();
        assert!(imp::unprotect(&base64_decode(b64).unwrap(), None).is_err());
        let mut again = back.clone();
        again.seal().unwrap();
        assert_eq!(again, back, "sealed values stay as they are");
    }

    #[cfg(windows)]
    #[test]
    fn values_sealed_by_0_1_0_are_read_and_sealed_again() {
        let old = imp::protect_without_entropy(b"from-0.1.0");
        let mut s: Secret =
            serde_json::from_str(&format!("\"dpapi:{}\"", base64_encode(&old))).unwrap();
        assert!(s.is_sealed() && s.is_legacy());
        assert_eq!(s.reveal().unwrap(), "from-0.1.0");
        s.seal().unwrap();
        assert!(!s.is_legacy());
        assert!(
            serde_json::to_string(&s)
                .unwrap()
                .starts_with("\"dpapi:v2:")
        );
        assert_eq!(s.reveal().unwrap(), "from-0.1.0");
    }
}
