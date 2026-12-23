//! Runtime port change, firewall rule and the gate (docs/DESIGN.md §9, §10).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use daemun_core::api::{AdminError, AdminResult, Event, FirewallPatch, FirewallState, PortStep};
use daemun_core::config::check_remote;
use daemun_core::firewall::{Firewall, FirewallRule, NoPermission, SyncOutcome};
use daemun_core::reason::Reason;
use tokio::io::AsyncReadExt;

use super::{AdminService, firewall_for};

const SELF_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// How a firewall step went, when it did not fail the change.
enum FwStep {
    Done(SyncOutcome),
    Skipped(&'static str),
    /// No rights to change rules (§10.2): the change goes on without the firewall.
    NoPermission,
}

impl AdminService {
    /// The five-step change of §9.2. Sessions on the old port keep running.
    pub async fn change_port(&self, port: u16, firewall: bool) -> AdminResult<()> {
        if port == 0 {
            return Err(Reason::PortOutOfRange.into());
        }
        let _guard = self.port_change.lock().await;
        let old = self
            .listeners
            .local_addr()
            .ok_or_else(|| AdminError::from(Reason::NotListening))?
            .port();
        if old == port {
            return Ok(());
        }
        let firewall = firewall && self.config().firewall.manage;

        // 1. Bind the new port next to the old one.
        let new_addr = match self.listeners.prepare(port).await {
            Ok(addr) => addr,
            Err(e) => {
                let err = bind_error(port, &e);
                self.step(port, PortStep::BindNew, Err(err.to_string()));
                return Err(err);
            }
        };
        self.step(port, PortStep::BindNew, Ok(None));

        // 2-4; on failure the new listener closes. The rule is per process, not per
        // port, so it has nothing to undo.
        if let Err(e) = self.switch(port, new_addr, firewall).await {
            self.listeners.abort().await;
            self.refresh_firewall_state().await;
            return Err(e);
        }

        // 5. The rule is still in place. The port has changed by now, so a failure here
        // is reported but not undone.
        let res = self.fw_step(firewall).await;
        if let Err(e) = self.fw_report(port, PortStep::FirewallNew, res) {
            tracing::warn!(error = %e, "firewall rule check after the port change failed");
        }

        self.refresh_firewall_state().await;
        tracing::info!(old, new = port, "port changed");
        self.state.emit(Event::PortChanged { port });
        Ok(())
    }

    /// Steps 2-4. Leaves both listeners up on error; the caller rolls back.
    async fn switch(&self, port: u16, new_addr: SocketAddr, firewall: bool) -> AdminResult<()> {
        // 2. The process rule exists, so the new port is reachable before the old closes.
        let res = self.fw_step(firewall).await;
        self.fw_report(port, PortStep::FirewallBoth, res)?;

        // 3. The new port answers with an SSH banner.
        let check = self_check(new_addr, self.listeners.gate_open()).await;
        self.step(port, PortStep::SelfCheck, check.clone());
        check.map_err(|m| AdminError::Internal(m.into()))?;

        // 4. Save, then stop accepting on the old port. Saving first keeps a failure
        // recoverable: the old listener is still up.
        let mut cfg = self.config();
        cfg.server.port = port;
        if let Err(e) = cfg.save(&self.dir) {
            let msg = format!("saving config.toml: {e:#}");
            self.step(port, PortStep::StopOld, Err(msg.clone()));
            return Err(AdminError::Internal(msg.into()));
        }
        *self.config.write().expect("config lock poisoned") = cfg;
        self.listeners.commit().await.map_err(AdminError::from)?;
        self.step(port, PortStep::StopOld, Ok(None));
        Ok(())
    }

    /// Makes the firewall rule for this process match the config.
    pub async fn sync_firewall(&self) -> AdminResult<FirewallState> {
        let _guard = self.port_change.lock().await;
        let port = self.current_port();
        match self.fw_sync().await {
            Ok(outcome) => tracing::info!(?outcome, port, "firewall rule synced"),
            Err(e) if e.is::<NoPermission>() => {
                self.refresh_firewall_state().await;
                return Err(AdminError::Forbidden(e.to_string().into()));
            }
            Err(e) => return Err(e.into()),
        }
        Ok(self.refresh_firewall_state().await)
    }

    /// Changes who the rule lets in, or whether Daemun keeps one at all. Turned off, its
    /// rule is removed, so nothing stale stays open.
    pub async fn set_firewall(&self, patch: FirewallPatch) -> AdminResult<FirewallState> {
        let _guard = self.port_change.lock().await;
        let mut cfg = self.config();
        if let Some(remote) = &patch.remote {
            cfg.firewall.remote = check_remote(remote)?;
        }
        let managed = cfg.firewall.manage;
        cfg.firewall.manage = patch.manage.unwrap_or(managed);
        cfg.save(&self.dir)
            .map_err(|e| AdminError::Internal(format!("saving config.toml: {e:#}").into()))?;
        let (manage, remote) = (cfg.firewall.manage, cfg.firewall.remote.clone());
        let name = cfg.firewall.rule_name.clone();
        *self.config.write().expect("config lock poisoned") = cfg;
        tracing::info!(target: "audit", user = "", peer = "admin", op = "firewall-set", path = %remote, detail = %format!("manage={manage}"));
        let done = if manage {
            if !managed {
                *self.firewall.write().expect("firewall lock poisoned") = firewall_for(true);
            }
            self.fw_sync().await.map(|_| ())
        } else {
            let old = std::mem::replace(
                &mut *self.firewall.write().expect("firewall lock poisoned"),
                firewall_for(false),
            );
            blocking(move || old.remove(&name)).await
        };
        match done {
            // Saved; the state says what an administrator still has to do.
            // A rule that could not be removed still lets connections in: say so.
            Err(e) if !manage || !e.is::<NoPermission>() => Err(e.into()),
            _ => Ok(self.refresh_firewall_state().await),
        }
    }

    /// Closes or opens the gate: stop or resume accepting new connections. Running
    /// sessions are not touched, and the port stays bound while closed.
    pub async fn set_gate(&self, open: bool) -> AdminResult<()> {
        let changed = if open {
            self.listeners.open_gate()
        } else {
            self.listeners.close_gate()
        };
        if changed {
            tracing::info!(open, "gate {}", if open { "opened" } else { "closed" });
        }
        self.state.emit(Event::GateChanged { open });
        Ok(())
    }

    fn firewall(&self) -> Arc<dyn Firewall> {
        self.firewall
            .read()
            .expect("firewall lock poisoned")
            .clone()
    }

    pub(crate) fn firewall_rule(&self) -> FirewallRule {
        FirewallRule::for_config(&self.config().firewall)
    }

    fn current_port(&self) -> u16 {
        self.listeners
            .local_addr()
            .map(|a| a.port())
            .unwrap_or_else(|| self.config().server.port)
    }

    /// Reads the rule's state from Windows and caches it for `status()`.
    pub(crate) async fn refresh_firewall_state(&self) -> FirewallState {
        let (fw, rule) = (self.firewall(), self.firewall_rule());
        let state = blocking(move || fw.state(&rule)).await;
        *self
            .firewall_state
            .write()
            .expect("firewall state lock poisoned") = state.clone();
        state
    }

    async fn fw_sync(&self) -> anyhow::Result<SyncOutcome> {
        let (fw, rule) = (self.firewall(), self.firewall_rule());
        blocking(move || fw.sync(&rule)).await
    }

    async fn fw_step(&self, enabled: bool) -> anyhow::Result<FwStep> {
        if !enabled {
            return Ok(FwStep::Skipped("firewall not managed"));
        }
        match self.fw_sync().await {
            Ok(outcome) => Ok(FwStep::Done(outcome)),
            Err(e) if e.is::<NoPermission>() => Ok(FwStep::NoPermission),
            Err(e) => Err(e),
        }
    }

    /// Emits the step; a firewall error (other than missing rights) fails the change.
    fn fw_report(&self, port: u16, step: PortStep, res: anyhow::Result<FwStep>) -> AdminResult<()> {
        match res {
            Ok(FwStep::Done(outcome)) => {
                self.step(port, step, Ok(Some(format!("{outcome:?}").to_lowercase())));
                Ok(())
            }
            Ok(FwStep::Skipped(why)) => {
                self.step(port, step, Ok(Some(format!("skipped: {why}"))));
                Ok(())
            }
            Ok(FwStep::NoPermission) => {
                tracing::warn!("{NoPermission}");
                self.step(port, step, Err(NoPermission.to_string()));
                Ok(())
            }
            Err(e) => {
                let msg = format!("{e:#}");
                self.step(port, step, Err(msg.clone()));
                Err(AdminError::Internal(msg.into()))
            }
        }
    }

    fn step(&self, port: u16, step: PortStep, res: Result<Option<String>, String>) {
        let (ok, message) = match res {
            Ok(m) => (true, m),
            Err(m) => (false, Some(m)),
        };
        tracing::debug!(port, ?step, ok, message, "port change step");
        self.state.emit(Event::PortStep {
            port,
            step,
            ok,
            message,
        });
    }
}

/// Runs firewall calls off the async workers; they block on COM.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f)
        .await
        .expect("firewall call panicked")
}

fn bind_error(port: u16, e: &std::io::Error) -> AdminError {
    match e.kind() {
        std::io::ErrorKind::AddrInUse => Reason::PortInUse { port }.into(),
        // WSAEACCES: reserved by Hyper-V/WinNAT (`netsh int ipv4 show excludedportrange
        // tcp`) or held exclusively by another program.
        std::io::ErrorKind::PermissionDenied => Reason::PortReserved { port }.into(),
        _ => AdminError::Internal(format!("binding port {port}: {e}").into()),
    }
}

/// Step 3: connects to the new listener the way a client would. With the gate closed the
/// listener drops the connection without a banner; it is then enough that it was accepted.
async fn self_check(addr: SocketAddr, gate_open: bool) -> Result<Option<String>, String> {
    let target = SocketAddr::new(loopback_for(addr.ip()), addr.port());
    let attempt = async {
        let mut stream = tokio::net::TcpStream::connect(target)
            .await
            .map_err(|e| format!("connecting to {target}: {e}"))?;
        let mut buf = Vec::with_capacity(64);
        let mut byte = [0u8; 1];
        while buf.len() < 255 && !buf.ends_with(b"\n") {
            match stream.read(&mut byte).await {
                Ok(0) => break,
                Ok(_) => buf.push(byte[0]),
                Err(e) if !gate_open && buf.is_empty() => {
                    tracing::debug!(error = %e, "self-check read with gate closed");
                    break;
                }
                Err(e) => return Err(format!("reading from {target}: {e}")),
            }
        }
        Ok(buf)
    };
    let buf = tokio::time::timeout(SELF_CHECK_TIMEOUT, attempt)
        .await
        .map_err(|_| format!("no answer from {target}"))??;
    if buf.starts_with(b"SSH-2.0-") {
        Ok(None)
    } else if !gate_open && buf.is_empty() {
        Ok(Some(
            "gate closed: checked the connection is accepted".into(),
        ))
    } else {
        Err(format!(
            "{target} did not answer with an SSH banner: {:?}",
            String::from_utf8_lossy(&buf)
        ))
    }
}

/// Where to reach a listener bound to `ip` from this machine.
fn loopback_for(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other,
    }
}
