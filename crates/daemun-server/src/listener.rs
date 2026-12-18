//! SSH listeners that can be swapped while sessions keep running (docs/DESIGN.md §9.1).
//!
//! Each listener runs its own accept loop; connections it hands off run independently, so
//! stopping a listener never touches a session. A port change binds the new port next to the
//! old one (`prepare`), then drops the old one (`commit`) or the new one (`abort`).
//!
//! The gate is a flag every accept loop checks: while closed, the socket stays bound (so no
//! other process can take the port) and new connections are accepted and dropped at once.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::State;

pub struct ListenerManager {
    ssh: Arc<russh::server::Config>,
    state: Arc<State>,
    gate_open: Arc<AtomicBool>,
    slots: Mutex<Slots>,
}

#[derive(Default)]
struct Slots {
    /// The port in use.
    active: Option<Slot>,
    /// The new port during a change; accepts alongside `active` until commit or abort.
    staged: Option<Slot>,
}

struct Slot {
    addr: SocketAddr,
    cancel: CancellationToken,
    task: JoinHandle<()>,
}

impl Slot {
    async fn stop(self) {
        self.cancel.cancel();
        let _ = self.task.await;
    }
}

impl ListenerManager {
    pub fn new(ssh: Arc<russh::server::Config>, state: Arc<State>) -> Self {
        Self {
            ssh,
            state,
            gate_open: Arc::new(AtomicBool::new(true)),
            slots: Mutex::default(),
        }
    }

    /// Binds `addr` and starts accepting on it, replacing any active listener.
    pub async fn start(&self, addr: &str) -> anyhow::Result<SocketAddr> {
        let listener = TcpListener::bind(addr)
            .await
            .with_context(|| format!("binding {addr}"))?;
        let slot = self.spawn(listener)?;
        let local = slot.addr;
        let old = self.slots().active.replace(slot);
        if let Some(old) = old {
            old.stop().await;
        }
        Ok(local)
    }

    /// Step 1 of a port change: binds `port` on the active address. Both ports accept until
    /// `commit` or `abort`. Nothing changes if the bind fails.
    pub async fn prepare(&self, port: u16) -> std::io::Result<SocketAddr> {
        let ip = {
            let slots = self.slots();
            if slots.staged.is_some() {
                return Err(std::io::Error::other(
                    "a port change is already in progress",
                ));
            }
            match &slots.active {
                Some(active) => active.addr.ip(),
                None => return Err(std::io::Error::other("not listening")),
            }
        };
        let slot = self.spawn(TcpListener::bind(SocketAddr::new(ip, port)).await?)?;
        let local = slot.addr;
        let raced = self.slots().staged.replace(slot);
        if let Some(raced) = raced {
            raced.stop().await;
        }
        Ok(local)
    }

    /// Makes the staged listener the active one and stops accepting on the old port.
    pub async fn commit(&self) -> anyhow::Result<SocketAddr> {
        let (old, addr) = {
            let mut slots = self.slots();
            let staged = slots
                .staged
                .take()
                .ok_or_else(|| anyhow::anyhow!("no port change in progress"))?;
            let addr = staged.addr;
            (slots.active.replace(staged), addr)
        };
        if let Some(old) = old {
            old.stop().await;
        }
        Ok(addr)
    }

    /// Closes the staged listener; the active one is untouched.
    pub async fn abort(&self) {
        let staged = self.slots().staged.take();
        if let Some(staged) = staged {
            staged.stop().await;
        }
    }

    /// Stops admitting new connections on every port. Running sessions are not touched.
    /// Returns whether the gate was open.
    pub fn close_gate(&self) -> bool {
        self.gate_open.swap(false, Ordering::SeqCst)
    }

    /// Resumes admitting new connections. Returns whether the gate was closed.
    pub fn open_gate(&self) -> bool {
        !self.gate_open.swap(true, Ordering::SeqCst)
    }

    pub fn gate_open(&self) -> bool {
        self.gate_open.load(Ordering::SeqCst)
    }

    pub fn local_addr(&self) -> Option<SocketAddr> {
        self.slots().active.as_ref().map(|s| s.addr)
    }

    /// Whether new connections are accepted: listening, and the gate is open.
    pub fn accepting(&self) -> bool {
        self.gate_open() && self.slots().active.is_some()
    }

    /// Stops accepting on every port. Sessions already running are not touched.
    pub async fn shutdown(&self) {
        let Slots { active, staged } = std::mem::take(&mut *self.slots());
        for slot in [active, staged].into_iter().flatten() {
            slot.stop().await;
        }
    }

    fn slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().expect("listener lock poisoned")
    }

    fn spawn(&self, listener: TcpListener) -> std::io::Result<Slot> {
        let addr = listener.local_addr()?;
        let cancel = CancellationToken::new();
        let task = tokio::spawn(accept_loop(
            listener,
            self.ssh.clone(),
            self.state.clone(),
            self.gate_open.clone(),
            cancel.clone(),
        ));
        Ok(Slot { addr, cancel, task })
    }
}

async fn accept_loop(
    listener: TcpListener,
    ssh: Arc<russh::server::Config>,
    state: Arc<State>,
    gate_open: Arc<AtomicBool>,
    cancel: CancellationToken,
) {
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    tracing::debug!(port, "accepting");
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    continue;
                }
            },
            () = cancel.cancelled() => break,
        };
        if !gate_open.load(Ordering::SeqCst) {
            tracing::debug!(%peer, "gate closed: connection dropped");
            continue;
        }
        tokio::spawn(crate::run_connection(
            stream,
            peer,
            ssh.clone(),
            state.clone(),
        ));
    }
    tracing::debug!(port, "stopped accepting");
}
