//! Locks the data folder to SYSTEM and Administrators (docs/DESIGN.md §7.1). M2 owns this file.

use std::path::Path;

/// Replaces the folder's ACL so only SYSTEM and Administrators can open it. The entries
/// are inherited by what is already inside. When elevated, the owner becomes Administrators too, so a
/// user who created the folder first cannot change it back.
#[cfg(windows)]
pub fn restrict_data_dir(path: &Path) -> anyhow::Result<()> {
    std::fs::create_dir_all(path)?;
    let owner = if win::is_elevated()? { "O:BA" } else { "" };
    win::set_security(path, &format!("{owner}{DATA_DIR_DACL}"))
}

/// Unix: the folder becomes `0700`, so only its owner (and root) can open it.
#[cfg(unix)]
pub fn restrict_data_dir(path: &Path) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Makes the data folder safe to keep secrets in, in every mode and before anything is
/// written to it: creates it, locks it as `restrict_data_dir` does, and refuses it when
/// someone other than an administrator placed something there first. Unelevated, the
/// account running Daemun keeps access too, or it could not read its own folder.
/// Cheap once locked: only the folder's owner and access list are read.
#[cfg(windows)]
pub fn secure_data_dir(path: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    std::fs::create_dir_all(path)
        .with_context(|| format!("cannot create the data folder {}", path.display()))?;
    let me = if is_elevated()? {
        None
    } else {
        Some(win::current_user_sid()?)
    };
    let dacl = match &me {
        None => DATA_DIR_DACL.to_string(),
        Some(sid) => format!("{DATA_DIR_DACL}(A;OICI;FA;;;{sid})"),
    };
    let (owner, current) = win::owner_and_dacl(path).with_context(|| match me {
        None => format!("cannot read the permissions of {}", path.display()),
        Some(_) => format!(
            "the data folder {} is open to administrators only; use an elevated \
             (Administrator) terminal",
            path.display()
        ),
    })?;
    let trusted = |sid: &str| win::is_admin_sid(sid) || me.as_deref() == Some(sid);
    // The system adds AI (auto-inherited) when it stores a protected list.
    if trusted(&owner) && current.replacen("D:PAI(", "D:P(", 1) == dacl {
        return Ok(());
    }
    if me.is_some() && !trusted(&owner) {
        // Its owner could undo the lock whenever it liked; only an administrator can take it.
        anyhow::bail!(
            "the data folder {} belongs to {owner}, not this account; use an elevated \
             (Administrator) terminal",
            path.display()
        );
    }
    let owner = if me.is_none() { "O:BA" } else { "" };
    win::set_security(path, &format!("{owner}{dacl}")).with_context(|| match me {
        None => "cannot lock the data folder".to_string(),
        Some(_) => "cannot lock the data folder; use an elevated (Administrator) terminal".into(),
    })?;
    // Locked now, so nothing new can appear. A non-admin may have placed accounts or a host
    // key before; Daemun must not trust them.
    if let Some((found, owner)) = win::foreign_owned_but(path, me.as_deref())? {
        anyhow::bail!(
            "{} is owned by {owner}, not an administrator, so Daemun will not trust it. \
             Remove it, or make Administrators its owner \
             (icacls \"{}\" /setowner *S-1-5-32-544 /T) from an elevated terminal",
            found.display(),
            path.display()
        );
    }
    Ok(())
}

/// Unix: creates the folder, refuses it when another user (not root, not this account)
/// owns it, and makes it `0700`. The key that seals remote share secrets lives in it
/// (`crate::secret`), so it is also where that key is looked up from now on.
#[cfg(unix)]
pub fn secure_data_dir(path: &Path) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::os::unix::fs::MetadataExt;
    std::fs::create_dir_all(path)
        .with_context(|| format!("cannot create the data folder {}", path.display()))?;
    let owner = std::fs::metadata(path)?.uid();
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    if owner != me && owner != 0 {
        anyhow::bail!(
            "the data folder {} belongs to user id {owner}, not to this account ({me}) or root; \
             it may have been placed there to read Daemun's secrets",
            path.display()
        );
    }
    if owner == me {
        restrict_data_dir(path)?;
    }
    crate::secret::use_key_dir(path);
    Ok(())
}

/// Protected; SYSTEM and Administrators full control, inherited by files and folders.
#[cfg(windows)]
const DATA_DIR_DACL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

#[cfg(windows)]
pub use win::{changeable_by_others, foreign_owned, is_elevated, process_is_trusted};

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use anyhow::{Context, bail};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW,
        ConvertStringSecurityDescriptorToSecurityDescriptorW, GetNamedSecurityInfoW,
        SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl,
        GetSecurityDescriptorOwner, GetTokenInformation, OBJECT_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, TOKEN_ELEVATION, TOKEN_GROUPS, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER,
        TokenElevation, TokenGroups, TokenUser,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::core::{BOOL, PCWSTR, PWSTR};

    fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        s.as_ref().encode_wide().chain([0]).collect()
    }

    /// Frees a buffer the system allocated with LocalAlloc.
    struct Local(*mut core::ffi::c_void);
    impl Drop for Local {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { LocalFree(Some(HLOCAL(self.0))) };
            }
        }
    }

    fn take_pwstr(p: PWSTR) -> String {
        let _free = Local(p.0.cast());
        unsafe { p.to_string() }.unwrap_or_default()
    }

    /// Sets the owner (if `sddl` has `O:`) and the protected DACL of `sddl` on `path`.
    pub fn set_security(path: &Path, sddl: &str) -> anyhow::Result<()> {
        let text = wide(sddl);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(text.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .with_context(|| format!("parse {sddl}"))?;
        let _free = Local(sd.0);
        let mut present = BOOL(0);
        let mut defaulted = BOOL(0);
        let mut dacl: *mut ACL = std::ptr::null_mut();
        unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) }?;
        let mut owner = PSID::default();
        unsafe { GetSecurityDescriptorOwner(sd, &mut owner, &mut defaulted) }?;
        let mut info = DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION;
        if !owner.0.is_null() {
            info |= OWNER_SECURITY_INFORMATION;
        }
        let name = wide(path);
        let err = unsafe {
            SetNamedSecurityInfoW(
                PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                info,
                (!owner.0.is_null()).then_some(owner),
                None,
                Some(dacl),
                None,
            )
        };
        if err.is_err() {
            bail!(
                "set the permissions of {}: {}",
                path.display(),
                std::io::Error::from_raw_os_error(err.0 as i32)
            );
        }
        Ok(())
    }

    /// The owner and DACL of `path` as SDDL.
    #[cfg(test)]
    pub fn read_sddl(path: &Path) -> anyhow::Result<String> {
        sddl(path, OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION)
    }

    /// The owner SID and the DACL (as SDDL, `D:...`) of `path`.
    pub fn owner_and_dacl(path: &Path) -> anyhow::Result<(String, String)> {
        Ok((owner_sid(path)?, sddl(path, DACL_SECURITY_INFORMATION)?))
    }

    fn sddl(path: &Path, info: OBJECT_SECURITY_INFORMATION) -> anyhow::Result<String> {
        let sd = named_security(path, info, None, None)?;
        let mut s = PWSTR::null();
        unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                PSECURITY_DESCRIPTOR(sd.0),
                SDDL_REVISION_1,
                info,
                &mut s,
                None,
            )
        }?;
        Ok(take_pwstr(s))
    }

    fn named_security(
        path: &Path,
        info: OBJECT_SECURITY_INFORMATION,
        owner: Option<*mut PSID>,
        dacl: Option<*mut *mut ACL>,
    ) -> anyhow::Result<Local> {
        let name = wide(path);
        let mut sd = PSECURITY_DESCRIPTOR::default();
        let err = unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(name.as_ptr()),
                SE_FILE_OBJECT,
                info,
                owner,
                None,
                dacl,
                None,
                &mut sd,
            )
        };
        if err.is_err() {
            bail!(
                "read the permissions of {}: {}",
                path.display(),
                std::io::Error::from_raw_os_error(err.0 as i32)
            );
        }
        Ok(Local(sd.0))
    }

    /// True when this process runs with an elevated (or SYSTEM) token.
    pub fn is_elevated() -> anyhow::Result<bool> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
        let mut elevation = TOKEN_ELEVATION::default();
        let mut len = 0;
        let res = unsafe {
            GetTokenInformation(
                token,
                TokenElevation,
                Some((&raw mut elevation).cast()),
                size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            )
        };
        let _ = unsafe { CloseHandle(token) };
        res?;
        Ok(elevation.TokenIsElevated != 0)
    }

    fn sid_string(sid: PSID) -> anyhow::Result<String> {
        let mut s = PWSTR::null();
        unsafe { ConvertSidToStringSidW(sid, &mut s) }.context("read a SID")?;
        Ok(take_pwstr(s))
    }

    /// Closes a handle on drop.
    struct Owned(HANDLE);
    impl Drop for Owned {
        fn drop(&mut self) {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    /// One class of token information, in a buffer aligned for the structs it holds.
    fn token_info(token: HANDLE, class: TOKEN_INFORMATION_CLASS) -> anyhow::Result<Vec<u64>> {
        let mut len = 0;
        // Fails with ERROR_INSUFFICIENT_BUFFER, telling the size.
        let _ = unsafe { GetTokenInformation(token, class, None, 0, &mut len) };
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        unsafe {
            GetTokenInformation(
                token,
                class,
                Some(buf.as_mut_ptr().cast()),
                (buf.len() * 8) as u32,
                &mut len,
            )
        }
        .context("read a process token")?;
        Ok(buf)
    }

    fn token_user(token: HANDLE) -> anyhow::Result<String> {
        let buf = token_info(token, TokenUser)?;
        let user = unsafe { &*buf.as_ptr().cast::<TOKEN_USER>() };
        sid_string(user.User.Sid)
    }

    /// The SID of the account this process runs as.
    pub fn current_user_sid() -> anyhow::Result<String> {
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }?;
        let token = Owned(token);
        token_user(token.0)
    }

    /// Whether process `pid` runs as SYSTEM, with Administrators enabled in its token
    /// (elevated), or as the same account as this process: someone the CLI may hand
    /// passwords to. Anyone else serving Daemun's pipe is squatting on it.
    pub fn process_is_trusted(pid: u32) -> anyhow::Result<bool> {
        const SE_GROUP_ENABLED: u32 = 0x4;
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .with_context(|| format!("open process {pid}"))?;
        let process = Owned(process);
        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process.0, TOKEN_QUERY, &mut token) }
            .with_context(|| format!("open the token of process {pid}"))?;
        let token = Owned(token);
        let user = token_user(token.0)?;
        if user == ADMIN_SIDS[0] || user == current_user_sid()? {
            return Ok(true);
        }
        let buf = token_info(token.0, TokenGroups)?;
        let groups = unsafe { &*buf.as_ptr().cast::<TOKEN_GROUPS>() };
        let groups = unsafe {
            std::slice::from_raw_parts(groups.Groups.as_ptr(), groups.GroupCount as usize)
        };
        for g in groups {
            // Unelevated, Administrators is in the token for deny only, not enabled.
            if g.Attributes & SE_GROUP_ENABLED != 0 && sid_string(g.Sid)? == ADMIN_SIDS[1] {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// SYSTEM, Administrators, TrustedInstaller.
    const ADMIN_SIDS: [&str; 3] = [
        "S-1-5-18",
        "S-1-5-32-544",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    ];
    /// OWNER RIGHTS: whatever the owner may do, and the owner is checked on its own.
    const OWNER_RIGHTS: &str = "S-1-3-4";

    pub fn is_admin_sid(sid: &str) -> bool {
        ADMIN_SIDS.contains(&sid)
    }

    fn owner_sid(path: &Path) -> anyhow::Result<String> {
        let mut owner = PSID::default();
        let _sd = named_security(path, OWNER_SECURITY_INFORMATION, Some(&mut owner), None)?;
        sid_string(owner)
    }

    /// The first entry under `root` (not `root` itself, nor through links) whose owner is
    /// not SYSTEM, Administrators or TrustedInstaller, with that owner: something a
    /// non-admin may have placed. Check after locking the folder, so nothing new appears.
    pub fn foreign_owned(root: &Path) -> anyhow::Result<Option<(std::path::PathBuf, String)>> {
        foreign_owned_but(root, None)
    }

    /// `foreign_owned`, also trusting `also` (the unelevated account running Daemun).
    pub fn foreign_owned_but(
        root: &Path,
        also: Option<&str>,
    ) -> anyhow::Result<Option<(std::path::PathBuf, String)>> {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for ent in std::fs::read_dir(&dir)? {
                let ent = ent?;
                let path = ent.path();
                let owner = owner_sid(&path)?;
                if !is_admin_sid(&owner) && also != Some(owner.as_str()) {
                    return Ok(Some((path, owner)));
                }
                if ent.file_type()?.is_dir() {
                    stack.push(path);
                }
            }
        }
        Ok(None)
    }

    /// Why someone other than an administrator could change `path`, if anyone can: its
    /// owner, or an entry that lets any account but SYSTEM, Administrators or
    /// TrustedInstaller write, delete or re-permission it. An allowlist, so a single user
    /// or a group like Backup Operators given write access counts too.
    pub fn changeable_by_others(path: &Path) -> anyhow::Result<Option<String>> {
        const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
        const INHERIT_ONLY_ACE: u8 = 0x08;
        // FILE_WRITE_DATA, FILE_APPEND_DATA, FILE_WRITE_EA, FILE_DELETE_CHILD,
        // FILE_WRITE_ATTRIBUTES, DELETE, WRITE_DAC, WRITE_OWNER, GENERIC_ALL, GENERIC_WRITE.
        const CHANGE: u32 = 0x2
            | 0x4
            | 0x10
            | 0x40
            | 0x100
            | 0x1_0000
            | 0x4_0000
            | 0x8_0000
            | 0x1000_0000
            | 0x4000_0000;

        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let _sd = named_security(
            path,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            Some(&mut dacl),
        )?;
        let owner = sid_string(owner)?;
        if !is_admin_sid(&owner) {
            return Ok(Some(format!("it is owned by {owner}")));
        }
        if dacl.is_null() {
            return Ok(Some("it has no access list".into()));
        }
        for i in 0..unsafe { (*dacl).AceCount } {
            let mut ace = std::ptr::null_mut();
            unsafe { GetAce(dacl, i.into(), &mut ace) }
                .with_context(|| format!("read the permissions of {}", path.display()))?;
            let ace = unsafe { &*(ace as *const ACCESS_ALLOWED_ACE) };
            if ace.Header.AceType != ACCESS_ALLOWED_ACE_TYPE
                || ace.Header.AceFlags & INHERIT_ONLY_ACE != 0
                || ace.Mask & CHANGE == 0
            {
                continue;
            }
            let sid = sid_string(PSID((&raw const ace.SidStart).cast_mut().cast()))?;
            if !is_admin_sid(&sid) && sid != OWNER_RIGHTS {
                return Ok(Some(format!("{sid} may change it")));
            }
        }
        Ok(None)
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn data_dir_gets_a_protected_dacl_for_system_and_admins() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        std::fs::create_dir_all(dir.join("logs")).unwrap();
        std::fs::write(dir.join("config.toml"), "x").unwrap();

        restrict_data_dir(&dir).unwrap();
        let sddl = win::read_sddl(&dir).unwrap();
        // Unelevated, the inherited entries now keep us out of the file inside.
        let locked_out = std::fs::read(dir.join("config.toml")).is_err();
        // The owner keeps READ_CONTROL and WRITE_DAC, so this undoes it unelevated.
        win::set_security(&dir, "D:(A;OICI;FA;;;WD)").unwrap();

        assert!(
            // P: protected; AI: auto-inherited, added by the system.
            sddl.ends_with("D:PAI(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            "{sddl}"
        );
        assert_eq!(locked_out, !is_elevated().unwrap());
        assert!(std::fs::read(dir.join("config.toml")).is_ok());
    }

    #[test]
    fn user_owned_folders_are_changeable_by_others() {
        let open = tempfile::tempdir().unwrap();
        // Elevated, new files are owned by Administrators (as on CI runners), so only an
        // unelevated run makes a folder that someone other than an administrator owns.
        if !is_elevated().unwrap() {
            assert!(changeable_by_others(open.path()).unwrap().is_some());
        }
        let windir = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        assert_eq!(
            changeable_by_others(&windir.join("System32")).unwrap(),
            None
        );
    }

    #[test]
    fn write_access_for_any_non_admin_is_changeable() {
        if !is_elevated().unwrap() {
            return; // setting Administrators as the owner needs elevation
        }
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("bin");
        std::fs::create_dir(&dir).unwrap();
        win::set_security(&dir, "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)").unwrap();
        assert_eq!(changeable_by_others(&dir).unwrap(), None);
        // Backup Operators is no broad group, but may now write into the folder.
        win::set_security(&dir, "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;;0x2;;;BO)").unwrap();
        let why = changeable_by_others(&dir).unwrap().unwrap();
        assert!(why.contains("S-1-5-32-551"), "{why}");
    }

    #[test]
    fn data_dir_is_secured_once_and_then_left_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("data");
        secure_data_dir(&dir).unwrap();
        // This account can still use the folder, elevated or not.
        std::fs::write(dir.join("users.toml"), "x").unwrap();
        let first = win::read_sddl(&dir).unwrap();
        secure_data_dir(&dir).unwrap();
        assert_eq!(win::read_sddl(&dir).unwrap(), first);
        assert!(
            first.contains("(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)"),
            "{first}"
        );
        assert!(!first.contains(";BU)"), "{first}");
        if is_elevated().unwrap() {
            assert!(first.starts_with("O:BA"), "{first}");
        }
    }

    #[test]
    fn files_a_user_placed_are_found() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(foreign_owned(tmp.path()).unwrap(), None);
        std::fs::create_dir(tmp.path().join("hostkeys")).unwrap();
        let found = foreign_owned(tmp.path()).unwrap();
        if is_elevated().unwrap() {
            // Made by an elevated process, it is owned by Administrators: nothing foreign.
            assert_eq!(found, None);
        } else {
            assert_eq!(found.unwrap().0, tmp.path().join("hostkeys"));
        }
    }
}
