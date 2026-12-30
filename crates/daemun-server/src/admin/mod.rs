//! The one place admin operations live (docs/DESIGN.md §3). The control pipe (CLI) and the
//! web API are thin adapters over `AdminService`, so both can always do the same things.
//!
//! Methods are split by owner: `users.rs` and `sessions.rs` (M3), `port.rs` (M4),
//! `audit.rs` (M2). This file holds the shared state and startup.

mod admins;
mod agents;
mod audit;
mod pins;
mod port;
mod sessions;
mod shares;
mod update;
mod users;
mod web;

use std::sync::{Arc, RwLock};
use std::time::Instant;

use daemun_core::agents::AgentDb;
use daemun_core::api::{Event, FirewallState, RunMode, Status};
use daemun_core::config::{Config, DataDir, remote_is_any};
use daemun_core::firewall::{self, Firewall, NoFirewall};
use daemun_core::shares::ShareDb;
use daemun_core::users::UserDb;
use tokio::sync::broadcast;

use crate::State;
use crate::audit::AuditLog;
use crate::fs::quota::QuotaRegistry;
use crate::listener::ListenerManager;

pub struct StartOptions {
    pub dir: DataDir,
    /// Overrides the configured port for this run only; not saved.
    pub port: Option<u16>,
    pub run_mode: RunMode,
}

pub struct AdminService {
    pub(crate) dir: DataDir,
    pub(crate) config: RwLock<Config>,
    pub(crate) state: Arc<State>,
    pub(crate) listeners: ListenerManager,
    /// Swapped when `[firewall].manage` changes.
    pub(crate) firewall: RwLock<Arc<dyn Firewall>>,
    pub(crate) audit: AuditLog,
    /// Last known rule state. Reading it from Windows walks every rule over COM, so
    /// `status()` uses this and it is refreshed after each sync or port change.
    pub(crate) firewall_state: RwLock<FirewallState>,
    /// Serializes account changes: read, change, save, swap in.
    pub(crate) users_lock: tokio::sync::Mutex<()>,
    /// The same for administrators.
    pub(crate) admins_lock: tokio::sync::Mutex<()>,
    /// Held for the whole of a port change so two never interleave.
    pub(crate) port_change: tokio::sync::Mutex<()>,
    started: Instant,
    fingerprint: String,
    run_mode: RunMode,
}

pub(crate) fn firewall_for(manage: bool) -> Arc<dyn Firewall> {
    if manage {
        firewall::system().into()
    } else {
        Arc::new(NoFirewall)
    }
}

/// Recounts quota usage once a day, to catch changes made outside Daemun.
fn spawn_daily_rescan(state: &Arc<State>) {
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(24 * 3600));
        tick.tick().await; // the first tick is now; startup already scanned
        loop {
            tick.tick().await;
            let Some(state) = weak.upgrade() else { return };
            state.rescan(state.quota.all());
        }
    });
}

/// Checks remote shares every second: reconnects those whose wait is over and checks
/// open connections whose interval is up (§20.2).
fn spawn_health_checks(state: &Arc<State>) {
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let Some(state) = weak.upgrade() else { return };
            state.remotes.check_all();
        }
    });
}

impl AdminService {
    /// Loads config, accounts and host key, and starts accepting SSH connections.
    pub async fn start(opts: StartOptions) -> anyhow::Result<Arc<Self>> {
        let dir = opts.dir;
        let mut cfg = Config::load_or_init(&dir)?;
        if let Some(port) = opts.port {
            cfg.server.port = port;
        }
        let users = UserDb::load(&dir.users_file())?;
        if users.users().is_empty() {
            tracing::warn!("no accounts yet: add one with `daemun user add <name> --home <dir>`");
        }
        let host_key = crate::load_or_create_host_key(&dir.host_key_file())?;
        let fingerprint = crate::fingerprint(&host_key);
        let ssh = Arc::new(crate::ssh_config(&cfg, host_key));
        let shares = ShareDb::load(&dir.shares_file())?;
        let quota = QuotaRegistry::new(dir.usage_file());
        let state = Arc::new(
            State::with_shares(users, shares, quota, cfg.auth.effective_hash_concurrency())
                .with_limits(&cfg),
        );
        state.remotes.set_own_host_key(fingerprint.clone());
        let agents_file = dir.agents_file();
        state
            .agents
            .load(agents_file.clone(), AgentDb::load(&agents_file)?);
        state.rescan(state.quota.all());
        spawn_daily_rescan(&state);
        spawn_health_checks(&state);
        let firewall = RwLock::new(firewall_for(cfg.firewall.manage));
        if cfg!(windows) && cfg.firewall.manage && remote_is_any(&cfg.firewall.remote) {
            tracing::warn!(
                "the firewall rule lets every address in: limit it with \
                 `daemun firewall set --remote <addresses>`"
            );
        }

        let listeners = ListenerManager::new(ssh, state.clone());
        let addr = listeners
            .start(&format!("{}:{}", cfg.server.listen_addr, cfg.server.port))
            .await?;
        tracing::info!(%addr, %fingerprint, data_dir = %dir.path().display(), "Daemun listening");

        let service = Arc::new(Self {
            audit: AuditLog::open(&dir)?,
            dir,
            config: RwLock::new(cfg),
            state,
            listeners,
            firewall,
            users_lock: tokio::sync::Mutex::new(()),
            admins_lock: tokio::sync::Mutex::new(()),
            port_change: tokio::sync::Mutex::new(()),
            firewall_state: RwLock::new(FirewallState::Unmanaged),
            started: Instant::now(),
            fingerprint,
            run_mode: opts.run_mode,
        });
        // An update whose helper could not reach this service gets audited now.
        service.report_update();
        if let Err(e) = service.sync_firewall().await {
            tracing::warn!(error = %e, "firewall rule not synced at startup");
        }
        service.refresh_firewall_state().await;
        service.spawn_retention();
        service.spawn_pin_renewal();
        Ok(service)
    }

    pub fn data_dir(&self) -> &DataDir {
        &self.dir
    }

    pub fn config(&self) -> Config {
        self.config.read().expect("config lock poisoned").clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.state.subscribe()
    }

    pub fn status(&self) -> Status {
        let cfg = self.config();
        let port = self
            .listeners
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(cfg.server.port);
        Status {
            version: env!("CARGO_PKG_VERSION").into(),
            listen_addr: cfg.server.listen_addr.clone(),
            port,
            gate_open: self.listeners.accepting(),
            sessions: self.state.sessions.len(),
            uptime_secs: self.started.elapsed().as_secs(),
            host_key_fingerprint: self.fingerprint.clone(),
            firewall: self
                .firewall_state
                .read()
                .expect("firewall state lock poisoned")
                .clone(),
            firewall_remote: cfg.firewall.remote.clone(),
            run_mode: self.run_mode,
            last_update: self.last_update(),
            platform: daemun_core::api::Platform::current(),
            container: daemun_core::api::in_container(),
            data_dir: self.data_dir().path().display().to_string(),
        }
    }

    /// Stops accepting new connections. Running sessions end on their own.
    pub async fn shutdown(&self) {
        self.listeners.shutdown().await;
    }
}
