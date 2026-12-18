//! Reads the target of a Windows shortcut (`.lnk`, MS-SHLLINK) so the SFTP layer can follow
//! it like a symbolic link (docs/DESIGN.md §16.8).
//!
//! Shortcut files come from users, so this is a parser for untrusted input: every offset is
//! bounds-checked, nothing is allocated from a length field without a cap, and anything odd
//! makes the shortcut unresolvable rather than guessed at.

use std::path::PathBuf;

/// Shortcuts bigger than this are not read.
pub const MAX_LNK_SIZE: u64 = 64 * 1024;

const HEADER_SIZE: u32 = 0x4C;
const LINK_CLSID: [u8; 16] = [
    0x01, 0x14, 0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46,
];

const HAS_ID_LIST: u32 = 0x1;
const HAS_LINK_INFO: u32 = 0x2;
const HAS_NAME: u32 = 0x4;
const HAS_RELATIVE_PATH: u32 = 0x8;
const IS_UNICODE: u32 = 0x80;
const FORCE_NO_LINK_INFO: u32 = 0x100;

const VOLUME_ID_AND_LOCAL_BASE_PATH: u32 = 0x1;
const COMMON_NETWORK_RELATIVE_LINK: u32 = 0x2;

/// Where a shortcut points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LnkTarget {
    /// A drive path (`D:\pub\a.txt`) or UNC path (`\\nas\in\a.txt`).
    Absolute(PathBuf),
    /// Relative to the folder holding the shortcut, with `\` separators.
    Relative(String),
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LnkError {
    #[error("not a shortcut file")]
    NotLnk,
    #[error("shortcut is damaged")]
    Malformed,
    #[error("shortcut target uses environment variables")]
    EnvTarget,
    #[error("shortcut has no file system target")]
    NoTarget,
}

struct Reader<'a> {
    buf: &'a [u8],
}

impl Reader<'_> {
    fn u16(&self, at: usize) -> Result<u16, LnkError> {
        let b = self.buf.get(at..at + 2).ok_or(LnkError::Malformed)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&self, at: usize) -> Result<u32, LnkError> {
        let b = self.buf.get(at..at + 4).ok_or(LnkError::Malformed)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// A NUL-terminated single-byte string. Only ASCII is accepted: other bytes are in the
    /// creating machine's code page, which this machine may not share.
    fn ascii_z(&self, at: usize) -> Result<Option<String>, LnkError> {
        let rest = self.buf.get(at..).ok_or(LnkError::Malformed)?;
        let end = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or(LnkError::Malformed)?;
        let bytes = &rest[..end];
        Ok(bytes
            .is_ascii()
            .then(|| String::from_utf8_lossy(bytes).into_owned()))
    }

    /// A NUL-terminated UTF-16LE string.
    fn utf16_z(&self, at: usize) -> Result<String, LnkError> {
        let rest = self.buf.get(at..).ok_or(LnkError::Malformed)?;
        let units: Vec<u16> = rest
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        if units.len() * 2 >= rest.len() {
            return Err(LnkError::Malformed); // no terminator
        }
        String::from_utf16(&units).map_err(|_| LnkError::Malformed)
    }
}

/// Parses a shortcut and returns its target.
pub fn parse(buf: &[u8]) -> Result<LnkTarget, LnkError> {
    if buf.len() as u64 > MAX_LNK_SIZE {
        return Err(LnkError::Malformed);
    }
    let r = Reader { buf };
    if r.u32(0).map_err(|_| LnkError::NotLnk)? != HEADER_SIZE
        || buf.get(4..20) != Some(&LINK_CLSID[..])
    {
        return Err(LnkError::NotLnk);
    }
    let flags = r.u32(0x14)?;
    let mut at = HEADER_SIZE as usize;
    if flags & HAS_ID_LIST != 0 {
        at += 2 + r.u16(at)? as usize;
    }

    let mut absolute = None;
    if flags & HAS_LINK_INFO != 0 && flags & FORCE_NO_LINK_INFO == 0 {
        let info = at;
        let size = r.u32(info)? as usize;
        if size < 0x1C || info + size > buf.len() {
            return Err(LnkError::Malformed);
        }
        absolute = link_info_target(&r, info)?;
        at += size;
    } else if flags & HAS_LINK_INFO != 0 {
        at += r.u32(at)? as usize;
    }

    // StringData: NAME_STRING then RELATIVE_PATH, each a u16 character count and the text.
    let unicode = flags & IS_UNICODE != 0;
    let string_data = |at: &mut usize| -> Result<String, LnkError> {
        let count = r.u16(*at)? as usize;
        *at += 2;
        let width = if unicode { 2 } else { 1 };
        let bytes = buf
            .get(*at..*at + count * width)
            .ok_or(LnkError::Malformed)?;
        *at += count * width;
        if unicode {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16(&units).map_err(|_| LnkError::Malformed)
        } else if bytes.is_ascii() {
            Ok(String::from_utf8_lossy(bytes).into_owned())
        } else {
            Err(LnkError::NoTarget)
        }
    };
    if flags & HAS_NAME != 0 {
        string_data(&mut at)?;
    }
    let relative = if flags & HAS_RELATIVE_PATH != 0 {
        Some(string_data(&mut at))
    } else {
        None
    };

    let target = match (absolute, relative) {
        (Some(abs), _) => LnkTarget::Absolute(PathBuf::from(abs)),
        (None, Some(Ok(rel))) if !rel.is_empty() => LnkTarget::Relative(rel),
        (None, Some(Err(e))) => return Err(e),
        _ => return Err(LnkError::NoTarget),
    };
    let text = match &target {
        LnkTarget::Absolute(p) => p.to_string_lossy().into_owned(),
        LnkTarget::Relative(s) => s.clone(),
    };
    // Expanded under the service account, `%USERPROFILE%` and friends would point elsewhere.
    if text.contains('%') {
        return Err(LnkError::EnvTarget);
    }
    Ok(target)
}

/// The absolute target recorded in the LinkInfo block, if there is one this machine can read.
fn link_info_target(r: &Reader<'_>, info: usize) -> Result<Option<String>, LnkError> {
    let header_size = r.u32(info + 4)?;
    let info_flags = r.u32(info + 8)?;
    let unicode_offsets = header_size >= 0x24;
    // 0 VolumeID, 1 LocalBasePath, 2 CommonNetworkRelativeLink, 3 CommonPathSuffix,
    // 4 LocalBasePathUnicode, 5 CommonPathSuffixUnicode (the last two only in a 0x24 header).
    let field = |n: usize| r.u32(info + 12 + 4 * n).map(|v| v as usize);

    let suffix = if unicode_offsets && field(5)? != 0 {
        Some(r.utf16_z(info + field(5)?)?)
    } else if field(3)? != 0 {
        r.ascii_z(info + field(3)?)?
    } else {
        Some(String::new())
    };
    let Some(suffix) = suffix else {
        return Ok(None);
    };

    if info_flags & VOLUME_ID_AND_LOCAL_BASE_PATH != 0 {
        let base = if unicode_offsets && field(4)? != 0 {
            Some(r.utf16_z(info + field(4)?)?)
        } else {
            r.ascii_z(info + field(1)?)?
        };
        if let Some(base) = base {
            return Ok(Some(join_win(&base, &suffix)));
        }
    }
    if info_flags & COMMON_NETWORK_RELATIVE_LINK != 0 {
        let net = info + field(2)?;
        let net_name_offset = r.u32(net + 8)? as usize;
        let name = if net_name_offset > 0x14 {
            let uni = r.u32(net + 20)? as usize;
            Some(r.utf16_z(net + uni)?)
        } else {
            r.ascii_z(net + net_name_offset)?
        };
        if let Some(name) = name {
            return Ok(Some(join_win(&name, &suffix)));
        }
    }
    Ok(None)
}

fn join_win(base: &str, suffix: &str) -> String {
    if suffix.is_empty() {
        base.to_string()
    } else if base.ends_with('\\') {
        format!("{base}{suffix}")
    } else {
        format!("{base}\\{suffix}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16z(s: &str) -> Vec<u8> {
        s.encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    fn header(flags: u32) -> Vec<u8> {
        let mut b = vec![0u8; HEADER_SIZE as usize];
        b[0..4].copy_from_slice(&HEADER_SIZE.to_le_bytes());
        b[4..20].copy_from_slice(&LINK_CLSID);
        b[0x14..0x18].copy_from_slice(&flags.to_le_bytes());
        b
    }

    /// A LinkInfo block with a Unicode local base path, as Windows writes for non-ASCII paths.
    fn link_info_local(base: &str) -> Vec<u8> {
        let header_len = 0x24usize;
        let ascii_base = b"\0".to_vec(); // non-ASCII path: the ANSI field is left empty
        let ascii_suffix = b"\0".to_vec();
        let uni_base = utf16z(base);
        let uni_suffix = utf16z("");
        let volume: Vec<u8> = vec![0x10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10, 0, 0, 0, 0];
        let mut body: Vec<u8> = Vec::new();
        let mut off = header_len;
        let vol_off = off;
        body.extend(&volume);
        off += volume.len();
        let base_off = off;
        body.extend(&ascii_base);
        off += ascii_base.len();
        let suffix_off = off;
        body.extend(&ascii_suffix);
        off += ascii_suffix.len();
        let uni_base_off = off;
        body.extend(&uni_base);
        off += uni_base.len();
        let uni_suffix_off = off;
        body.extend(&uni_suffix);
        off += uni_suffix.len();
        let mut b = Vec::new();
        for v in [
            off as u32,
            header_len as u32,
            VOLUME_ID_AND_LOCAL_BASE_PATH,
            vol_off as u32,
            base_off as u32,
            0,
            suffix_off as u32,
            uni_base_off as u32,
            uni_suffix_off as u32,
        ] {
            b.extend(v.to_le_bytes());
        }
        b.extend(body);
        b
    }

    fn string_data(s: &str) -> Vec<u8> {
        let units: Vec<u16> = s.encode_utf16().collect();
        let mut b = (units.len() as u16).to_le_bytes().to_vec();
        b.extend(units.iter().flat_map(|u| u.to_le_bytes()));
        b
    }

    #[test]
    fn reads_unicode_local_path() {
        let mut b = header(HAS_LINK_INFO | IS_UNICODE);
        b.extend(link_info_local(r"D:\공용\보고서.xlsx"));
        assert_eq!(
            parse(&b),
            Ok(LnkTarget::Absolute(r"D:\공용\보고서.xlsx".into()))
        );
    }

    #[test]
    fn falls_back_to_relative_path() {
        let mut b = header(HAS_NAME | HAS_RELATIVE_PATH | IS_UNICODE);
        b.extend(string_data("설명"));
        b.extend(string_data(r"..\docs\a.txt"));
        assert_eq!(parse(&b), Ok(LnkTarget::Relative(r"..\docs\a.txt".into())));
    }

    #[test]
    fn refuses_environment_targets() {
        let mut b = header(HAS_RELATIVE_PATH | IS_UNICODE);
        b.extend(string_data(r"%USERPROFILE%\Desktop"));
        assert_eq!(parse(&b), Err(LnkError::EnvTarget));
    }

    #[test]
    fn refuses_junk_without_panicking() {
        assert_eq!(parse(b"hello"), Err(LnkError::NotLnk));
        assert_eq!(parse(&header(0)), Err(LnkError::NoTarget));
        let good = {
            let mut b = header(HAS_LINK_INFO | IS_UNICODE);
            b.extend(link_info_local(r"C:\x"));
            b
        };
        // Every truncation and every single-byte corruption must fail cleanly.
        for len in 0..good.len() {
            let _ = parse(&good[..len]);
        }
        for i in 0..good.len() {
            for v in [0x00, 0x7F, 0xFF] {
                let mut b = good.clone();
                b[i] = v;
                let _ = parse(&b);
            }
        }
    }
}
