//! Is this file a Daemun build we may install? (docs/DESIGN.md §22, step 1)
//!
//! Run against the copy already in the install folder, so the file checked is the file
//! that will run: the uploaded one in the user's home could be swapped after the check.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{Program, Version};
use anyhow::{Context, bail};

/// `IMAGE_FILE_MACHINE_*` of this build: a new exe must run on the same CPU.
pub const HOST_MACHINE: u16 = if cfg!(target_arch = "aarch64") {
    0xAA64
} else if cfg!(target_arch = "x86") {
    0x014C
} else {
    0x8664
};

const VERSION_TIMEOUT: Duration = Duration::from_secs(10);
const VERSION_OUTPUT_MAX: u64 = 4096;

pub struct Options {
    pub sha256: Option<String>,
    pub allow_downgrade: bool,
}

#[derive(Debug)]
pub struct Candidate {
    pub version: Version,
    pub sha256: String,
}

/// All checks in order: PE header, hash, `--version`, version order.
pub fn check(
    exe: &Path,
    program: Program,
    current: &Version,
    opts: &Options,
) -> anyhow::Result<Candidate> {
    let mut head = Vec::with_capacity(4096);
    std::fs::File::open(exe)
        .with_context(|| format!("cannot open {}", exe.display()))?
        .take(4096)
        .read_to_end(&mut head)?;
    check_pe(&head, HOST_MACHINE)?;
    let sha256 = sha256_file(exe)?;
    if let Some(want) = &opts.sha256 {
        check_hash(&sha256, want)?;
    }
    let version = parse_version_output(&run_version(exe)?, program)?;
    check_order(&version, current, opts.allow_downgrade)?;
    Ok(Candidate { version, sha256 })
}

/// `MZ`, then at `e_lfanew` the `PE\0\0` signature and the expected machine.
pub fn check_pe(head: &[u8], machine: u16) -> anyhow::Result<()> {
    if !head.starts_with(b"MZ") {
        bail!("not a Windows program (no MZ header)");
    }
    let at = |i: usize, n: usize| {
        head.get(i..i + n)
            .context("not a Windows program (header cut short)")
    };
    let lfanew = u32::from_le_bytes(at(0x3C, 4)?.try_into().unwrap()) as usize;
    if at(lfanew, 4)? != b"PE\0\0" {
        bail!("not a Windows program (no PE signature)");
    }
    let found = u16::from_le_bytes(at(lfanew + 4, 2)?.try_into().unwrap());
    if found != machine {
        bail!("built for another CPU (machine 0x{found:04X}, this server needs 0x{machine:04X})");
    }
    Ok(())
}

pub fn sha256_file(path: &Path) -> anyhow::Result<String> {
    let mut f = std::fs::File::open(path)?;
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(ctx
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

pub fn check_hash(actual: &str, want: &str) -> anyhow::Result<()> {
    let want = want.trim();
    if want.len() != 64 || !want.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("--sha256 takes 64 hex digits");
    }
    if !actual.eq_ignore_ascii_case(want) {
        bail!(
            "SHA-256 mismatch: the file is {actual}, --sha256 says {}",
            want.to_ascii_lowercase()
        );
    }
    Ok(())
}

/// The first line must be `<program> X.Y.Z`, as clap's `--version` prints it.
pub fn parse_version_output(out: &str, program: Program) -> anyhow::Result<Version> {
    let line = out.lines().next().unwrap_or("").trim();
    let stem = program.stem;
    let v = line
        .strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix(' '))
        .and_then(Version::parse)
        .with_context(|| {
            let shown: String = line.chars().take(80).collect();
            format!("not a {stem} build: `--version` printed {shown:?}, not `{stem} X.Y.Z`")
        })?;
    Ok(v)
}

pub fn check_order(new: &Version, current: &Version, allow_downgrade: bool) -> anyhow::Result<()> {
    if new <= current && !allow_downgrade {
        let what = if new == current {
            "the same as"
        } else {
            "older than"
        };
        bail!(
            "version {new} is {what} the installed {current}; add --allow-downgrade to install it anyway"
        );
    }
    Ok(())
}

/// Runs `<exe> --version` with no input, at most 10 s and 4 KiB of output.
pub fn run_version(exe: &Path) -> anyhow::Result<String> {
    let mut child = Command::new(exe)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("cannot run {} --version", exe.display()))?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.take(VERSION_OUTPUT_MAX).read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + VERSION_TIMEOUT;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!(
                "`{} --version` did not finish in {}s",
                exe.display(),
                VERSION_TIMEOUT.as_secs()
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    // A child of the child may still hold the pipe; its output so far is enough.
    let out = reader.join().unwrap_or_default();
    if !status.success() {
        bail!("`{} --version` failed ({status})", exe.display());
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{AGENT, DAEMUN};

    fn pe(machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 0x100];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x84..0x86].copy_from_slice(&machine.to_le_bytes());
        b
    }

    #[test]
    fn pe_header() {
        check_pe(&pe(0x8664), 0x8664).unwrap();
        let err = |b: &[u8]| check_pe(b, 0x8664).unwrap_err().to_string();
        assert!(err(b"#!/bin/sh\n").contains("no MZ"));
        assert!(err(b"MZ").contains("cut short"));
        let mut no_sig = pe(0x8664);
        no_sig[0x80] = b'X';
        assert!(err(&no_sig).contains("no PE signature"));
        let mut far = pe(0x8664);
        far[0x3C..0x40].copy_from_slice(&0xFFFF_FFF0u32.to_le_bytes());
        assert!(err(&far).contains("cut short"));
        assert!(err(&pe(0xAA64)).contains("another CPU"));
    }

    #[test]
    fn version_output() {
        let v = parse_version_output("daemun 0.2.0\r\n", DAEMUN).unwrap();
        assert_eq!(v.to_string(), "0.2.0");
        for bad in ["", "hello 1.0.0", "daemun", "daemun 1.0", "Daemun 1.0.0"] {
            assert!(parse_version_output(bad, DAEMUN).is_err(), "{bad:?}");
        }
        let a = parse_version_output("daemun-agent 0.3.0\n", AGENT).unwrap();
        assert_eq!(a.to_string(), "0.3.0");
        // One program's build is not the other's.
        assert!(parse_version_output("daemun 0.3.0", AGENT).is_err());
        assert!(parse_version_output("daemun-agent 0.3.0", DAEMUN).is_err());
    }

    #[test]
    fn version_order() {
        let v = |s| Version::parse(s).unwrap();
        check_order(&v("0.2.0"), &v("0.1.0"), false).unwrap();
        let same = check_order(&v("0.1.0"), &v("0.1.0"), false).unwrap_err();
        assert!(same.to_string().contains("the same as"));
        assert!(
            check_order(&v("0.0.9"), &v("0.1.0"), false)
                .unwrap_err()
                .to_string()
                .contains("older")
        );
        check_order(&v("0.0.9"), &v("0.1.0"), true).unwrap();
    }

    #[test]
    fn hashes() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("a");
        std::fs::write(&f, b"abc").unwrap();
        let h = sha256_file(&f).unwrap();
        assert_eq!(
            h,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        check_hash(&h, &h.to_ascii_uppercase()).unwrap();
        let wrong = "0".repeat(64);
        assert!(
            check_hash(&h, &wrong)
                .unwrap_err()
                .to_string()
                .contains("mismatch")
        );
        assert!(
            check_hash(&h, "abc")
                .unwrap_err()
                .to_string()
                .contains("64 hex")
        );
    }

    #[cfg(unix)]
    fn script(dir: &Path, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let p = dir.join("fake");
        std::fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        p
    }

    #[cfg(unix)]
    #[test]
    fn runs_version_with_limits() {
        let dir = tempfile::tempdir().unwrap();
        let ok = script(dir.path(), "echo daemun 9.9.9");
        assert_eq!(run_version(&ok).unwrap().trim(), "daemun 9.9.9");
        let other = script(dir.path(), "echo something else");
        assert!(parse_version_output(&run_version(&other).unwrap(), DAEMUN).is_err());
        let fails = script(dir.path(), "exit 3");
        assert!(
            run_version(&fails)
                .unwrap_err()
                .to_string()
                .contains("failed")
        );
        let chatty = script(dir.path(), "yes daemun 1.0.0");
        let out = run_version(&chatty);
        // Either cut at 4 KiB and killed by the timeout, or ended by SIGPIPE: never unbounded.
        if let Ok(out) = out {
            assert!(out.len() as u64 <= VERSION_OUTPUT_MAX);
        }
    }
}
