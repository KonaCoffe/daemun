//! Passwords and keys for remote shares (docs/DESIGN.md §16.9). On disk they are sealed with
//! DPAPI for the machine and written as `dpapi:<base64>`; a value typed by an administrator
//! stays plain in memory only until the file is saved. `Debug` never shows either form.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

const PREFIX: &str = "dpapi:";

#[derive(Clone, PartialEq, Eq)]
pub enum Secret {
    /// As stored: `dpapi:<base64>`.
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
                let bytes = base64_decode(b64)
                    .ok_or_else(|| anyhow::anyhow!("stored secret is not valid base64"))?;
                let clear = imp::unprotect(&bytes)?;
                String::from_utf8(clear).map_err(|_| anyhow::anyhow!("stored secret is not text"))
            }
        }
    }

    /// Seals a plain value for this machine. Sealed values are left as they are.
    pub fn seal(&mut self) -> anyhow::Result<()> {
        if let Secret::Plain(p) = self {
            let sealed = imp::protect(p.as_bytes())?;
            *self = Secret::Sealed(format!("{PREFIX}{}", base64_encode(&sealed)));
        }
        Ok(())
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

    pub fn protect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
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
        .map_err(|e| anyhow::anyhow!("sealing a secret with DPAPI failed: {e}"))
    }

    pub fn unprotect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
        run(data, |input, output| unsafe {
            CryptUnprotectData(input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, output)
        })
        .map_err(|e| {
            anyhow::anyhow!(
                "opening a stored secret failed ({e}); it was sealed on another computer, so enter it again"
            )
        })
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn protect(_: &[u8]) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("secrets can only be stored on Windows")
    }
    pub fn unprotect(_: &[u8]) -> anyhow::Result<Vec<u8>> {
        anyhow::bail!("secrets can only be read on Windows")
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

    #[cfg(windows)]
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
            text.starts_with("\"dpapi:") && !text.contains("hunter2"),
            "{text}"
        );
        let back: Secret = serde_json::from_str(&text).unwrap();
        assert_eq!(back.reveal().unwrap(), "hunter2-한글");
        assert_eq!(format!("{back:?}"), "Secret(***)");
    }
}
