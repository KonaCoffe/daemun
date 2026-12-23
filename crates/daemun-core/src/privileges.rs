//! Takes the Windows privileges Daemun does not use out of the service's token
//! (docs/DESIGN.md §6). The service has to be LocalSystem, but it need not keep the right to
//! debug other processes, load drivers or act as part of the system. What it starts, shells
//! included, gets the smaller token.

use anyhow::Context;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    AdjustTokenPrivileges, GetTokenInformation, LUID_AND_ATTRIBUTES, LookupPrivilegeNameW,
    SE_PRIVILEGE_REMOVED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY, TokenPrivileges,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::core::{PCWSTR, PWSTR};

/// What the services keep.
pub const KEPT: [&str; 5] = [
    // Reach a folder below one that cannot be listed.
    "SeChangeNotifyPrivilege",
    // Consoles for shells and terminals.
    "SeCreateGlobalPrivilege",
    // SFTP `symlink`, where a share allows it.
    "SeCreateSymbolicLinkPrivilege",
    // Windows components (COM, the firewall) answer callers with it.
    "SeImpersonatePrivilege",
    // An administrator's shell may restart the computer.
    "SeShutdownPrivilege",
];

struct Token(HANDLE);

impl Drop for Token {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenProcessToken and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn token() -> anyhow::Result<Token> {
    let mut h = HANDLE::default();
    // SAFETY: the pseudo handle needs no closing; `h` is written on success.
    unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_QUERY | TOKEN_ADJUST_PRIVILEGES,
            &mut h,
        )
    }
    .context("opening the process token")?;
    Ok(Token(h))
}

fn name(entry: &LUID_AND_ATTRIBUTES) -> anyhow::Result<String> {
    let mut buf = [0u16; 128];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` characters and both outlive the call.
    unsafe {
        LookupPrivilegeNameW(
            PCWSTR::null(),
            &entry.Luid,
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    }?;
    Ok(String::from_utf16_lossy(&buf[..len as usize]))
}

fn entries(token: &Token) -> anyhow::Result<Vec<LUID_AND_ATTRIBUTES>> {
    let mut len = 0;
    // SAFETY: asks for the size only.
    let _ = unsafe { GetTokenInformation(token.0, TokenPrivileges, None, 0, &mut len) };
    // u64 for the alignment of the structure read below.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: the buffer holds at least `len` bytes.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenPrivileges,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )
    }
    .context("reading the process token")?;
    let head = buf.as_ptr().cast::<TOKEN_PRIVILEGES>();
    // SAFETY: the system filled in PrivilegeCount entries behind the header, all inside
    // `buf`; the array is read through a raw pointer because its declared length is 1.
    Ok(unsafe {
        let count = (*head).PrivilegeCount as usize;
        std::slice::from_raw_parts((&raw const (*head).Privileges).cast(), count).to_vec()
    })
}

/// Names of the privileges this process holds.
pub fn held() -> anyhow::Result<Vec<String>> {
    entries(&token()?)?.iter().map(name).collect()
}

/// Removes every privilege but [`KEPT`], for the life of the process. Returns those removed.
pub fn drop_unused() -> anyhow::Result<Vec<String>> {
    let token = token()?;
    let mut removed = Vec::new();
    for mut entry in entries(&token)? {
        let name = name(&entry)?;
        if KEPT.contains(&name.as_str()) {
            continue;
        }
        entry.Attributes = SE_PRIVILEGE_REMOVED;
        let change = TOKEN_PRIVILEGES {
            PrivilegeCount: 1,
            Privileges: [entry],
        };
        // SAFETY: one entry, as PrivilegeCount says; no previous state is asked for.
        unsafe { AdjustTokenPrivileges(token.0, false, Some(&change), 0, None, None) }
            .with_context(|| format!("removing {name}"))?;
        removed.push(name);
    }
    // AdjustTokenPrivileges can succeed without changing anything: look.
    if let Some(left) = held()?.iter().find(|n| !KEPT.contains(&n.as_str())) {
        anyhow::bail!("{left} could not be removed");
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lasts for the test process; no other test needs what it removes.
    #[test]
    fn only_the_kept_privileges_stay() {
        drop_unused().unwrap();
        let held = held().unwrap();
        assert!(held.contains(&"SeChangeNotifyPrivilege".to_string()));
        assert!(held.iter().all(|n| KEPT.contains(&n.as_str())), "{held:?}");
        assert!(drop_unused().unwrap().is_empty());
    }
}
