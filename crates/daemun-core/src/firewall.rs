//! Process-based Windows Firewall rule (docs/DESIGN.md §10).
//!
//! One inbound allow rule for the program (and, as a service, the service SID) over TCP
//! on any local port: the process decides what it listens on, so a port change needs no
//! rule change. Rules are ours only if their
//! Grouping is [`GROUP`]; a user rule with the same name is never read, changed or removed.

use std::path::PathBuf;

use crate::api::FirewallState;
use crate::config::FirewallConfig;

/// Grouping of every rule Daemun owns.
pub const GROUP: &str = "Daemun";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallRule {
    pub name: String,
    pub program: PathBuf,
    /// Set in service mode: the rule then applies to the Daemun service SID only.
    pub service: Option<String>,
    /// `any`, or a comma-separated list of addresses/ranges.
    pub remote: String,
}

impl FirewallRule {
    /// The rule for this executable.
    pub fn for_config(cfg: &FirewallConfig) -> Self {
        Self {
            name: cfg.rule_name.clone(),
            program: std::env::current_exe().unwrap_or_default(),
            service: None,
            remote: cfg.remote.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncOutcome {
    Created,
    Updated,
    Unchanged,
}

/// The process may not change firewall rules (not elevated, or a virtual account).
/// Returned inside `anyhow::Error`; find it with `downcast_ref`.
#[derive(Debug, thiserror::Error)]
#[error("no permission to change firewall rules: run `daemun firewall sync` as administrator")]
pub struct NoPermission;

pub trait Firewall: Send + Sync {
    /// Makes the rule match, creating it if needed. Idempotent.
    fn sync(&self, rule: &FirewallRule) -> anyhow::Result<SyncOutcome>;
    /// Removes rules of this name in the Daemun group. Missing rules are not an error.
    fn remove(&self, name: &str) -> anyhow::Result<()>;
    /// What the console shows for this rule right now.
    fn state(&self, rule: &FirewallRule) -> FirewallState;
}

/// Used when `[firewall].manage = false` and on non-Windows builds.
pub struct NoFirewall;

impl Firewall for NoFirewall {
    fn sync(&self, _rule: &FirewallRule) -> anyhow::Result<SyncOutcome> {
        Ok(SyncOutcome::Unchanged)
    }
    fn remove(&self, _name: &str) -> anyhow::Result<()> {
        Ok(())
    }
    fn state(&self, _rule: &FirewallRule) -> FirewallState {
        FirewallState::Unmanaged
    }
}

/// The firewall of this machine.
pub fn system() -> Box<dyn Firewall> {
    #[cfg(windows)]
    {
        Box::new(windows_fw::WindowsFirewall::new())
    }
    #[cfg(not(windows))]
    {
        Box::new(NoFirewall)
    }
}

/// `RemoteAddresses` reads back normalized: `any` as `*`, IPv4 prefixes as masks
/// (`10.0.0.0/24` as `10.0.0.0/255.255.255.0`), single addresses with a full mask or, for
/// IPv6, as a range. So the addresses are compared, not the text.
#[cfg(any(windows, test))]
fn same_remote(current: &str, wanted: &str) -> bool {
    fn norm_one(a: &str) -> String {
        let a = a.trim().to_ascii_lowercase();
        if a == "any" {
            return "*".into();
        }
        let entry = match a.split_once('/') {
            Some((addr, mask)) => match mask.parse::<std::net::Ipv4Addr>() {
                Ok(mask) => format!("{addr}/{}", u32::from(mask).count_ones()),
                Err(_) => a.clone(),
            },
            None => a.clone(),
        };
        crate::config::remote_range(&entry).map_or(a, |(from, to)| format!("{from}-{to}"))
    }
    fn norm(s: &str) -> Vec<String> {
        let mut v: Vec<String> = s
            .split(',')
            .filter(|a| !a.trim().is_empty())
            .map(norm_one)
            .collect();
        v.sort();
        v
    }
    norm(current) == norm(wanted)
}

#[cfg(windows)]
mod windows_fw {
    //! `INetFwPolicy2` over COM. Every call runs on one dedicated MTA thread, so no caller
    //! (async workers included) ever needs COM initialized.

    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use anyhow::Context;
    use windows::Win32::Foundation::{E_ACCESSDENIED, S_OK, VARIANT_FALSE, VARIANT_TRUE};
    use windows::Win32::NetworkManagement::WindowsFirewall::{
        INetFwPolicy2, INetFwRule, NET_FW_ACTION_ALLOW, NET_FW_IP_PROTOCOL_TCP,
        NET_FW_MODIFY_STATE_OK, NET_FW_PROFILE2_ALL, NET_FW_RULE_DIR_IN, NetFwPolicy2, NetFwRule,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IDispatch,
    };
    use windows::Win32::System::Ole::IEnumVARIANT;
    use windows::Win32::System::Variant::{VARIANT, VariantClear};
    use windows::core::{BSTR, Interface};

    use super::{FirewallRule, GROUP, NoPermission, SyncOutcome, same_remote};
    use crate::api::FirewallState;

    type Job = Box<dyn FnOnce() + Send>;

    pub struct WindowsFirewall {
        jobs: Mutex<mpsc::Sender<Job>>,
        /// The last write was refused. Reading rules needs no rights, so without this a
        /// process that may not write would show a missing rule instead of the reason.
        denied: AtomicBool,
    }

    impl WindowsFirewall {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("daemun-firewall".into())
                .spawn(move || {
                    // First COM call on this thread, which lives as long as the process.
                    // If it fails, every job fails with the COM error instead.
                    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                    for job in rx {
                        job();
                    }
                })
                .expect("spawning firewall thread");
            Self {
                jobs: Mutex::new(tx),
                denied: AtomicBool::new(false),
            }
        }

        /// Runs `f` on the COM thread and waits for it.
        fn run<T: Send + 'static>(
            &self,
            f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
        ) -> anyhow::Result<T> {
            let (tx, rx) = mpsc::sync_channel(1);
            self.jobs
                .lock()
                .expect("firewall lock poisoned")
                .send(Box::new(move || {
                    let _ = tx.send(f());
                }))
                .map_err(|_| anyhow::anyhow!("firewall thread is gone"))?;
            rx.recv().context("firewall thread is gone")?
        }

        /// Notes whether a write was refused for lack of rights.
        fn wrote<T>(&self, res: anyhow::Result<T>) -> anyhow::Result<T> {
            match &res {
                Ok(_) => self.denied.store(false, Ordering::Relaxed),
                Err(e) if e.is::<NoPermission>() => self.denied.store(true, Ordering::Relaxed),
                Err(_) => {}
            }
            res
        }
    }

    impl super::Firewall for WindowsFirewall {
        fn sync(&self, rule: &FirewallRule) -> anyhow::Result<SyncOutcome> {
            let rule = rule.clone();
            self.wrote(self.run(move || unsafe { sync(&rule) }.map_err(map_err)))
        }

        fn remove(&self, name: &str) -> anyhow::Result<()> {
            let name = name.to_string();
            self.wrote(self.run(move || {
                unsafe {
                    let policy = policy()?;
                    for r in owned(&policy, &name)? {
                        delete(&policy, &r)?;
                    }
                    Ok(())
                }
                .map_err(map_err)
            }))
        }

        fn state(&self, rule: &FirewallRule) -> FirewallState {
            let rule = rule.clone();
            let res = self.run(move || unsafe { state(&rule) }.map_err(map_err));
            match res {
                Ok(FirewallState::OutOfSync { .. }) if self.denied.load(Ordering::Relaxed) => {
                    FirewallState::NoPermission
                }
                Ok(s) => s,
                Err(e) if e.is::<NoPermission>() => FirewallState::NoPermission,
                Err(e) => FirewallState::OutOfSync {
                    reason: format!("{e:#}"),
                },
            }
        }
    }

    fn map_err(e: windows::core::Error) -> anyhow::Error {
        if e.code() == E_ACCESSDENIED {
            NoPermission.into()
        } else {
            anyhow::Error::new(e).context("Windows Firewall")
        }
    }

    unsafe fn policy() -> windows::core::Result<INetFwPolicy2> {
        unsafe { CoCreateInstance(&NetFwPolicy2, None, CLSCTX_INPROC_SERVER) }
    }

    /// Rules named `name` in our group.
    unsafe fn owned(policy: &INetFwPolicy2, name: &str) -> windows::core::Result<Vec<INetFwRule>> {
        let mut found = Vec::new();
        unsafe {
            let rules = policy.Rules()?;
            let all: IEnumVARIANT = rules._NewEnum()?.cast()?;
            loop {
                let mut slot = [VARIANT::default()];
                let mut fetched = 0u32;
                let hr = all.Next(&mut slot, &mut fetched);
                if hr != S_OK || fetched == 0 {
                    hr.ok()?;
                    break;
                }
                let disp: Option<IDispatch> =
                    (*slot[0].Anonymous.Anonymous.Anonymous.pdispVal).clone();
                VariantClear(&mut slot[0])?;
                let Some(rule) = disp.and_then(|d| d.cast::<INetFwRule>().ok()) else {
                    continue;
                };
                if rule.Grouping().map(|g| g == GROUP).unwrap_or(false)
                    && rule.Name().map(|n| n == name).unwrap_or(false)
                {
                    found.push(rule);
                }
            }
        }
        Ok(found)
    }

    /// Removes one rule without touching a same-named rule outside our group: it is
    /// renamed to something unique first, since `INetFwRules::Remove` goes by name.
    unsafe fn delete(policy: &INetFwPolicy2, rule: &INetFwRule) -> windows::core::Result<()> {
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = BSTR::from(format!(
            "Daemun removing {}-{n}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        ));
        unsafe {
            rule.SetName(&tmp)?;
            policy.Rules()?.Remove(&tmp)
        }
    }

    fn program_text(p: &Path) -> String {
        p.to_string_lossy().into_owned()
    }

    /// Differences between `r` and what we want, as short reasons. Empty = matches.
    unsafe fn diff(r: &INetFwRule, want: &FirewallRule) -> windows::core::Result<Vec<String>> {
        let mut out = Vec::new();
        unsafe {
            let app = r.ApplicationName()?.to_string();
            if !app.eq_ignore_ascii_case(&program_text(&want.program)) {
                out.push(format!("program is {app}"));
            }
            let svc = r.ServiceName()?.to_string();
            if !svc.eq_ignore_ascii_case(want.service.as_deref().unwrap_or("")) {
                out.push(format!("service is {svc:?}"));
            }
            if r.Protocol()? != NET_FW_IP_PROTOCOL_TCP.0 {
                out.push("protocol is not TCP".into());
            }
            // Process based: an older rule limited to the SSH port gets widened.
            let ports = r.LocalPorts()?.to_string();
            if ports != "*" {
                out.push(format!("local ports are {ports}, want any"));
            }
            let remote = r.RemoteAddresses()?.to_string();
            if !same_remote(&remote, &want.remote) {
                out.push(format!("remote is {remote}, want {}", want.remote));
            }
            if r.Direction()? != NET_FW_RULE_DIR_IN {
                out.push("not inbound".into());
            }
            if r.Action()? != NET_FW_ACTION_ALLOW {
                out.push("not allow".into());
            }
            if r.Enabled()? != VARIANT_TRUE {
                out.push("disabled".into());
            }
            // Domain, private and public; ALL may read back as 7 or as 0x7FFFFFFF.
            if r.Profiles()? & 7 != 7 {
                out.push("not all profiles".into());
            }
        }
        Ok(out)
    }

    unsafe fn apply(r: &INetFwRule, want: &FirewallRule) -> windows::core::Result<()> {
        unsafe {
            r.SetName(&BSTR::from(want.name.as_str()))?;
            r.SetDescription(&BSTR::from(
                "Managed by Daemun: allows inbound TCP to daemun.exe, on whatever port it listens.",
            ))?;
            r.SetGrouping(&BSTR::from(GROUP))?;
            r.SetApplicationName(&BSTR::from(program_text(&want.program)))?;
            match &want.service {
                Some(svc) => r.SetServiceName(&BSTR::from(svc.as_str()))?,
                None if !r.ServiceName()?.is_empty() => r.SetServiceName(&BSTR::new())?,
                None => {}
            }
            r.SetProtocol(NET_FW_IP_PROTOCOL_TCP.0)?;
            r.SetLocalPorts(&BSTR::from("*"))?;
            let remote = if want.remote.trim().eq_ignore_ascii_case("any") {
                "*"
            } else {
                want.remote.as_str()
            };
            r.SetRemoteAddresses(&BSTR::from(remote))?;
            r.SetDirection(NET_FW_RULE_DIR_IN)?;
            r.SetAction(NET_FW_ACTION_ALLOW)?;
            r.SetProfiles(NET_FW_PROFILE2_ALL.0)?;
            r.SetEnabled(VARIANT_TRUE)?;
        }
        Ok(())
    }

    unsafe fn sync(want: &FirewallRule) -> windows::core::Result<SyncOutcome> {
        unsafe {
            let policy = policy()?;
            let mut rules = owned(&policy, &want.name)?;
            if rules.len() == 1 {
                let r = rules.remove(0);
                if diff(&r, want)?.is_empty() {
                    return Ok(SyncOutcome::Unchanged);
                }
                apply(&r, want)?;
                return Ok(SyncOutcome::Updated);
            }
            let existed = !rules.is_empty();
            for r in &rules {
                delete(&policy, r)?;
            }
            let r: INetFwRule = CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
            // Disabled until fully set, so a half-made rule never allows anything.
            r.SetEnabled(VARIANT_FALSE)?;
            apply(&r, want)?;
            policy.Rules()?.Add(&r)?;
            Ok(if existed {
                SyncOutcome::Updated
            } else {
                SyncOutcome::Created
            })
        }
    }

    unsafe fn state(want: &FirewallRule) -> windows::core::Result<FirewallState> {
        unsafe {
            let policy = policy()?;
            if policy.LocalPolicyModifyState()? != NET_FW_MODIFY_STATE_OK {
                return Ok(FirewallState::OverriddenByPolicy);
            }
            let rules = owned(&policy, &want.name)?;
            let reason = match rules.as_slice() {
                [] => "rule missing".to_string(),
                [r] => {
                    let d = diff(r, want)?;
                    if d.is_empty() {
                        return Ok(FirewallState::InSync {
                            rule: want.name.clone(),
                        });
                    }
                    d.join("; ")
                }
                many => format!("{} rules named {:?}", many.len(), want.name),
            };
            Ok(FirewallState::OutOfSync { reason })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Properties written to a rule read back as matching, for each kind of remote.
        /// Needs no elevation: the rule is never added to the policy.
        #[test]
        fn applied_rule_reads_back_in_sync() {
            let fw = WindowsFirewall::new();
            for remote in [
                "any",
                "10.0.0.0/24",
                "10.0.0.5,LocalSubnet",
                "10.0.0.5-10.0.0.9",
                "*",
                crate::config::PRIVATE_NETWORKS,
                "192.168.0.5,2001:db8::1",
            ] {
                let want = FirewallRule {
                    name: "Daemun readback".into(),
                    program: std::env::current_exe().unwrap(),
                    service: None,
                    remote: remote.into(),
                };
                let diff = fw
                    .run(move || {
                        unsafe {
                            let r: INetFwRule =
                                CoCreateInstance(&NetFwRule, None, CLSCTX_INPROC_SERVER)?;
                            apply(&r, &want)?;
                            r.SetServiceName(&BSTR::from("Daemun"))?;
                            let mut svc = want.clone();
                            svc.service = Some("Daemun".into());
                            apply(&r, &svc)?;
                            let mut d = diff(&r, &svc)?;
                            apply(&r, &want)?;
                            d.extend(diff(&r, &want)?);
                            Ok(d)
                        }
                        .map_err(map_err)
                    })
                    .unwrap();
                assert!(diff.is_empty(), "{remote}: {diff:?}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_compares_normalized() {
        assert!(same_remote("*", "any"));
        assert!(same_remote("10.0.0.0/255.255.255.0", "10.0.0.0/24"));
        assert!(!same_remote("10.0.0.0/255.255.0.0", "10.0.0.0/24"));
        assert!(same_remote(
            "10.0.0.5/255.255.255.255,LocalSubnet",
            "localsubnet, 10.0.0.5"
        ));
        assert!(!same_remote("*", "10.0.0.5"));
        assert!(same_remote("2001:db8::1-2001:db8::1", "2001:DB8:0::1"));
        assert!(!same_remote("fc00::/7", "fc00::/8"));
    }

    /// Needs an elevated shell: creates, moves and removes a real rule.
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn windows_rule_roundtrip() {
        let fw = system();
        let name = format!("Daemun test {}", std::process::id());
        let mut rule = FirewallRule {
            name: name.clone(),
            program: std::env::current_exe().unwrap(),
            service: None,
            remote: "any".into(),
        };
        assert_eq!(fw.sync(&rule).unwrap(), SyncOutcome::Created);
        assert_eq!(fw.sync(&rule).unwrap(), SyncOutcome::Unchanged);
        assert!(matches!(fw.state(&rule), FirewallState::InSync { .. }));
        rule.remote = "10.0.0.0/24".into();
        assert!(matches!(fw.state(&rule), FirewallState::OutOfSync { .. }));
        assert_eq!(fw.sync(&rule).unwrap(), SyncOutcome::Updated);
        assert!(matches!(fw.state(&rule), FirewallState::InSync { .. }));
        fw.remove(&name).unwrap();
        fw.remove(&name).unwrap();
        assert!(matches!(fw.state(&rule), FirewallState::OutOfSync { .. }));
    }

    /// Reading needs no elevation: the state of a rule that does not exist.
    #[cfg(windows)]
    #[test]
    fn windows_state_reads_without_elevation() {
        let rule = FirewallRule {
            name: format!("Daemun absent {}", std::process::id()),
            program: std::env::current_exe().unwrap(),
            service: None,
            remote: "any".into(),
        };
        match system().state(&rule) {
            FirewallState::OutOfSync { reason } => assert_eq!(reason, "rule missing"),
            FirewallState::OverriddenByPolicy | FirewallState::NoPermission => {}
            other => panic!("unexpected {other:?}"),
        }
    }
}
