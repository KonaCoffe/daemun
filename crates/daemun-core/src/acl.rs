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

#[cfg(not(windows))]
pub fn restrict_data_dir(_path: &Path) -> anyhow::Result<()> {
    Ok(())
}

/// Protected; SYSTEM and Administrators full control, inherited by files and folders.
#[cfg(windows)]
const DATA_DIR_DACL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

#[cfg(windows)]
pub use win::{changeable_by_others, foreign_owned, is_elevated};

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use anyhow::{Context, bail};
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
        GetNamedSecurityInfoW, SDDL_REVISION_1, SE_FILE_OBJECT, SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, GetAce, GetSecurityDescriptorDacl,
        GetSecurityDescriptorOwner, GetTokenInformation, OBJECT_SECURITY_INFORMATION,
        OWNER_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
        PSID, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
    };
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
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
        let info = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;
        let sd = named_security(path, info, None, None)?;
        use windows::Win32::Security::Authorization::ConvertSecurityDescriptorToStringSecurityDescriptorW;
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

    /// SYSTEM, Administrators, TrustedInstaller.
    const ADMIN_SIDS: [&str; 3] = [
        "S-1-5-18",
        "S-1-5-32-544",
        "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
    ];
    /// Everyone, Authenticated Users, Users, INTERACTIVE.
    const BROAD_SIDS: [&str; 4] = ["S-1-1-0", "S-1-5-11", "S-1-5-32-545", "S-1-5-4"];

    fn owner_sid(path: &Path) -> anyhow::Result<String> {
        let mut owner = PSID::default();
        let _sd = named_security(path, OWNER_SECURITY_INFORMATION, Some(&mut owner), None)?;
        sid_string(owner)
    }

    /// The first entry under `root` (not `root` itself, nor through links) whose owner is
    /// not SYSTEM, Administrators or TrustedInstaller, with that owner: something a
    /// non-admin may have placed. Check after locking the folder, so nothing new appears.
    pub fn foreign_owned(root: &Path) -> anyhow::Result<Option<(std::path::PathBuf, String)>> {
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for ent in std::fs::read_dir(&dir)? {
                let ent = ent?;
                let path = ent.path();
                let owner = owner_sid(&path)?;
                if !ADMIN_SIDS.contains(&owner.as_str()) {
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
    /// owner, or an entry that lets a broad group write, delete or re-permission it.
    pub fn changeable_by_others(path: &Path) -> anyhow::Result<Option<String>> {
        const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
        const INHERIT_ONLY_ACE: u8 = 0x08;
        // FILE_WRITE_DATA, FILE_APPEND_DATA, FILE_DELETE_CHILD, DELETE, WRITE_DAC,
        // WRITE_OWNER, GENERIC_ALL, GENERIC_WRITE.
        const CHANGE: u32 =
            0x2 | 0x4 | 0x40 | 0x1_0000 | 0x4_0000 | 0x8_0000 | 0x1000_0000 | 0x4000_0000;

        let mut owner = PSID::default();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let _sd = named_security(
            path,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            Some(&mut owner),
            Some(&mut dacl),
        )?;
        let owner = sid_string(owner)?;
        if !ADMIN_SIDS.contains(&owner.as_str()) {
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
            if BROAD_SIDS.contains(&sid.as_str()) {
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
