//! Swap the exe, start, verify, and put everything back if that fails
//! (docs/DESIGN.md §22, step 6). Runs in the detached helper, from the exe that is
//! installed now, so rolling back never depends on the new build's code.
//!
//! Every step is written to `update\state.json` before the next one starts.

use std::io::Write;
use std::path::{Path, PathBuf};

use super::{CONFIG_FILES, Phase, Program, UpdateState, now_unix, stamp};

/// The service, as the engine needs it. Each call waits until it is done.
pub trait ServiceControl {
    fn stop(&mut self) -> anyhow::Result<()>;
    /// Started and reported Running within 30 s.
    fn start(&mut self) -> anyhow::Result<()>;
    /// The SSH port answers with a banner and the control pipe reports `version`.
    fn probe(&mut self, version: &str) -> anyhow::Result<()>;
}

/// The exe names in the install folder of one program (`daemun.exe`, `daemun-agent.exe`).
pub struct InstallDir(pub PathBuf, pub Program);

impl InstallDir {
    fn named(&self, suffix: &str) -> PathBuf {
        self.0.join(format!("{}{suffix}.exe", self.1.stem))
    }
    pub fn exe(&self) -> PathBuf {
        self.named("")
    }
    /// The candidate, copied here before the swap.
    pub fn new_exe(&self) -> PathBuf {
        self.named(".new")
    }
    /// The version before the last swap, for `--rollback`.
    pub fn old_exe(&self) -> PathBuf {
        self.named(".old")
    }
    /// A build that failed to start, kept for a look until the next update.
    pub fn failed_exe(&self) -> PathBuf {
        self.named(".failed")
    }
}

pub struct Engine<'a> {
    pub program: Program,
    pub state: &'a mut UpdateState,
    pub state_path: &'a Path,
    pub data_dir: &'a Path,
    pub svc: &'a mut dyn ServiceControl,
    pub log: &'a mut dyn Write,
}

impl Engine<'_> {
    /// Runs the whole swap and returns the phase it ended in: `verified`, `rolled-back`
    /// or `failed`.
    pub fn run(mut self) -> Phase {
        let dir = InstallDir(self.state.install_dir.clone(), self.program);
        self.say(&format!(
            "{:?} {} -> {} (id {}, sha256 {})",
            self.state.kind, self.state.from, self.state.to, self.state.id, self.state.sha256
        ));

        if let Err(e) = self.svc.stop() {
            return self.roll_back(&dir, false, format!("stopping the service: {e:#}"));
        }
        self.set(Phase::Stopped);

        if let Err(e) = std::fs::rename(dir.exe(), dir.old_exe()) {
            let name = self.program.stem;
            return self.roll_back(&dir, false, format!("renaming {name}.exe: {e}"));
        }
        if let Err(e) = std::fs::rename(dir.new_exe(), dir.exe()) {
            let reason = format!("putting {}.new.exe in place: {e}", self.program.stem);
            if let Err(back) = std::fs::rename(dir.old_exe(), dir.exe()) {
                return self.give_up(
                    &dir,
                    format!(
                        "{reason}; renaming {}.old.exe back: {back}",
                        self.program.stem
                    ),
                );
            }
            return self.roll_back(&dir, false, reason);
        }
        self.set(Phase::Swapped);

        if let Err(e) = self.svc.start() {
            return self.roll_back(&dir, true, format!("starting {}: {e:#}", self.state.to));
        }
        self.set(Phase::Started);

        let to = self.state.to.clone();
        if let Err(e) = self.svc.probe(&to) {
            return self.roll_back(&dir, true, format!("checking {to}: {e:#}"));
        }
        self.finish(Phase::Verified, None);
        self.say(&format!("done: {to} is running"));
        Phase::Verified
    }

    /// Puts the old exe (if it was swapped) and the settings back, and starts it.
    fn roll_back(&mut self, dir: &InstallDir, swapped: bool, reason: String) -> Phase {
        self.say(&format!("failed: {reason}; rolling back"));
        if let Err(e) = self.svc.stop() {
            self.say(&format!("stopping before the rollback: {e:#}"));
        }
        if swapped {
            let _ = std::fs::remove_file(dir.failed_exe());
            if let Err(e) = std::fs::rename(dir.exe(), dir.failed_exe())
                .and_then(|()| std::fs::rename(dir.old_exe(), dir.exe()))
            {
                return self.give_up(dir, format!("{reason}; putting the old exe back: {e}"));
            }
            for name in CONFIG_FILES {
                let from = self.state.backup_dir.join(name);
                if from.is_file()
                    && let Err(e) = std::fs::copy(&from, self.data_dir.join(name))
                {
                    self.say(&format!("restoring {name}: {e}"));
                }
            }
        }
        let from = self.state.from.clone();
        let restarted = self.svc.start().and_then(|()| self.svc.probe(&from));
        if let Err(e) = restarted {
            return self.give_up(dir, format!("{reason}; starting {from} again: {e:#}"));
        }
        self.finish(Phase::RolledBack, Some(reason));
        self.say(&format!("rolled back: {from} is running"));
        Phase::RolledBack
    }

    /// Both versions failed: leave the files where they are and say how to recover.
    fn give_up(&mut self, dir: &InstallDir, reason: String) -> Phase {
        self.say(&format!("FAILED: {reason}"));
        let (svc, stem) = (self.program.service, self.program.stem);
        self.say(&format!(
            "Manual recovery, from an elevated terminal: `sc stop {svc}`; in {} make the \
             version that worked {stem}.exe (it is {stem}.old.exe if that file exists); copy \
             the files in {} into {}; `sc start {svc}`.",
            dir.0.display(),
            self.state.backup_dir.display(),
            self.data_dir.display()
        ));
        self.finish(Phase::Failed, Some(reason));
        Phase::Failed
    }

    fn set(&mut self, phase: Phase) {
        self.state.phase = phase;
        self.save();
    }

    fn finish(&mut self, phase: Phase, error: Option<String>) {
        self.state.error = error;
        self.state.finished_unix = Some(now_unix());
        self.set(phase);
    }

    fn save(&mut self) {
        if let Err(e) = self.state.save(self.state_path) {
            let msg = format!("cannot write {}: {e}", self.state_path.display());
            self.say(&msg);
        }
    }

    fn say(&mut self, msg: &str) {
        let _ = writeln!(self.log, "{} {msg}", stamp(now_unix()));
        let _ = self.log.flush();
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use crate::update::{DAEMUN, Kind};
    use anyhow::anyhow;

    use super::*;

    /// Answers each kind of call from a script; an empty script means success.
    #[derive(Default)]
    struct Fake {
        stop: VecDeque<bool>,
        start: VecDeque<bool>,
        probe: VecDeque<bool>,
        calls: Vec<String>,
        /// Which exe "runs": the contents of daemun.exe when start was called.
        ran: Vec<String>,
        exe: PathBuf,
    }

    fn next(q: &mut VecDeque<bool>, what: &str) -> anyhow::Result<()> {
        if q.pop_front().unwrap_or(true) {
            Ok(())
        } else {
            Err(anyhow!("{what} broke"))
        }
    }

    impl ServiceControl for Fake {
        fn stop(&mut self) -> anyhow::Result<()> {
            self.calls.push("stop".into());
            next(&mut self.stop, "stop")
        }
        fn start(&mut self) -> anyhow::Result<()> {
            self.calls.push("start".into());
            self.ran
                .push(std::fs::read_to_string(&self.exe).unwrap_or_default());
            next(&mut self.start, "start")
        }
        fn probe(&mut self, version: &str) -> anyhow::Result<()> {
            self.calls.push(format!("probe {version}"));
            next(&mut self.probe, "probe")
        }
    }

    struct Setup {
        _tmp: tempfile::TempDir,
        install: InstallDir,
        data: PathBuf,
        state: UpdateState,
        state_path: PathBuf,
        svc: Fake,
        log: Vec<u8>,
    }

    fn setup() -> Setup {
        let tmp = tempfile::tempdir().unwrap();
        let install = InstallDir(tmp.path().join("install"), DAEMUN);
        let data = tmp.path().join("data");
        let backup = data.join("backup").join("x");
        for d in [&install.0, &data, &backup] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(install.exe(), "v1").unwrap();
        std::fs::write(install.new_exe(), "v2").unwrap();
        std::fs::write(backup.join("config.toml"), "port = 1").unwrap();
        // The new version rewrote the config before failing.
        std::fs::write(data.join("config.toml"), "port = 2").unwrap();
        let state = UpdateState {
            id: "x".into(),
            kind: Kind::Update,
            from: "0.1.0".into(),
            to: "0.2.0".into(),
            sha256: "ab".into(),
            install_dir: install.0.clone(),
            backup_dir: backup,
            phase: Phase::Prepared,
            error: None,
            started_unix: 0,
            finished_unix: None,
            reported: false,
        };
        let svc = Fake {
            exe: install.exe(),
            ..Fake::default()
        };
        Setup {
            state_path: data.join("update").join("state.json"),
            _tmp: tmp,
            install,
            data,
            state,
            svc,
            log: Vec::new(),
        }
    }

    impl Setup {
        fn run(&mut self) -> Phase {
            Engine {
                program: DAEMUN,
                state: &mut self.state,
                state_path: &self.state_path,
                data_dir: &self.data,
                svc: &mut self.svc,
                log: &mut self.log,
            }
            .run()
        }
        fn read(&self, p: PathBuf) -> String {
            std::fs::read_to_string(p).unwrap_or_else(|_| "<none>".into())
        }
        fn saved(&self) -> UpdateState {
            UpdateState::load(&self.state_path).unwrap().unwrap()
        }
        fn log(&self) -> String {
            String::from_utf8_lossy(&self.log).into_owned()
        }
    }

    #[test]
    fn swaps_starts_and_verifies() {
        let mut s = setup();
        // The version before the previous update is replaced by this swap.
        std::fs::write(s.install.old_exe(), "v0").unwrap();
        assert_eq!(s.run(), Phase::Verified);
        assert_eq!(s.read(s.install.exe()), "v2");
        assert_eq!(s.read(s.install.old_exe()), "v1");
        assert!(!s.install.new_exe().exists());
        assert_eq!(s.svc.calls, ["stop", "start", "probe 0.2.0"]);
        assert_eq!(s.svc.ran, ["v2"]);
        let saved = s.saved();
        assert_eq!(saved.phase, Phase::Verified);
        assert!(saved.finished_unix.is_some() && saved.error.is_none());
        // Settings are left as the new version wrote them.
        assert_eq!(s.read(s.data.join("config.toml")), "port = 2");
    }

    #[test]
    fn start_failure_rolls_back_exe_and_settings() {
        let mut s = setup();
        s.svc.start = [false].into();
        assert_eq!(s.run(), Phase::RolledBack);
        assert_eq!(s.read(s.install.exe()), "v1");
        assert_eq!(s.read(s.install.failed_exe()), "v2");
        assert!(!s.install.old_exe().exists());
        assert_eq!(s.read(s.data.join("config.toml")), "port = 1");
        assert_eq!(
            s.svc.calls,
            ["stop", "start", "stop", "start", "probe 0.1.0"]
        );
        assert_eq!(s.svc.ran, ["v2", "v1"]);
        let saved = s.saved();
        assert_eq!(saved.phase, Phase::RolledBack);
        assert!(saved.error.unwrap().contains("starting 0.2.0: start broke"));
        assert!(
            s.log().contains("rolled back: 0.1.0 is running"),
            "{}",
            s.log()
        );
    }

    #[test]
    fn probe_failure_rolls_back() {
        let mut s = setup();
        s.svc.probe = [false].into();
        assert_eq!(s.run(), Phase::RolledBack);
        assert_eq!(s.read(s.install.exe()), "v1");
        assert_eq!(s.svc.ran, ["v2", "v1"]);
        assert!(s.saved().error.unwrap().contains("checking 0.2.0"));
    }

    #[test]
    fn stop_failure_changes_nothing() {
        let mut s = setup();
        s.svc.stop = [false].into();
        assert_eq!(s.run(), Phase::RolledBack);
        assert_eq!(s.read(s.install.exe()), "v1");
        assert_eq!(s.read(s.install.new_exe()), "v2");
        // Not swapped, so the settings are not touched either.
        assert_eq!(s.read(s.data.join("config.toml")), "port = 2");
        assert_eq!(s.svc.ran, ["v1"]);
    }

    #[test]
    fn both_failing_leaves_files_and_says_how_to_recover() {
        let mut s = setup();
        s.svc.start = [false, false].into();
        assert_eq!(s.run(), Phase::Failed);
        let saved = s.saved();
        assert_eq!(saved.phase, Phase::Failed);
        assert!(saved.error.unwrap().contains("starting 0.1.0 again"));
        assert!(s.log().contains("Manual recovery"), "{}", s.log());
        // The old version is in place, ready for a manual start.
        assert_eq!(s.read(s.install.exe()), "v1");
    }

    #[test]
    fn missing_candidate_puts_the_running_exe_back() {
        let mut s = setup();
        std::fs::remove_file(s.install.new_exe()).unwrap();
        assert_eq!(s.run(), Phase::RolledBack);
        assert_eq!(s.read(s.install.exe()), "v1");
        assert!(!s.install.old_exe().exists());
        assert!(s.saved().error.unwrap().contains("daemun.new.exe"));
    }
}
