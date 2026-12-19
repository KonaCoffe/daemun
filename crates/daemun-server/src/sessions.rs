//! Live SSH sessions: who is connected, byte counters, kicking.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use daemun_core::api::{AdminError, AdminResult, SessionInfo};
use daemun_core::reason::Reason;
use russh::Disconnect;
use russh::server::Handle;

pub struct SessionEntry {
    pub id: u64,
    pub user: String,
    pub peer: SocketAddr,
    started_unix: u64,
    /// Bytes the client downloaded.
    pub sent: AtomicU64,
    /// Bytes the client uploaded.
    pub received: AtomicU64,
    handle: Handle,
}

impl SessionEntry {
    pub fn info(&self) -> SessionInfo {
        SessionInfo {
            id: self.id,
            user: self.user.clone(),
            peer: self.peer.to_string(),
            started_unix: self.started_unix,
            bytes_sent: self.sent.load(Ordering::Relaxed),
            bytes_received: self.received.load(Ordering::Relaxed),
        }
    }
}

#[derive(Default)]
pub struct SessionRegistry {
    live: Mutex<HashMap<u64, Arc<SessionEntry>>>,
    next_id: AtomicU64,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn register(
        &self,
        user: &str,
        peer: SocketAddr,
        handle: Handle,
    ) -> Arc<SessionEntry> {
        let entry = Arc::new(SessionEntry {
            id: self.next_id.fetch_add(1, Ordering::Relaxed) + 1,
            user: user.to_string(),
            peer,
            started_unix: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            handle,
        });
        self.lock().insert(entry.id, entry.clone());
        entry
    }

    pub(crate) fn unregister(&self, id: u64) {
        self.lock().remove(&id);
    }

    /// Oldest first.
    pub fn list(&self) -> Vec<SessionInfo> {
        let mut all: Vec<_> = self.lock().values().map(|e| e.info()).collect();
        all.sort_by_key(|s| s.id);
        all
    }

    pub fn len(&self) -> usize {
        self.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Disconnects the session. It leaves the list when its connection has closed.
    pub fn kick(&self, id: u64) -> AdminResult<()> {
        let entry = self
            .lock()
            .get(&id)
            .cloned()
            .ok_or_else(|| AdminError::from(Reason::SessionNotFound { id: id.to_string() }))?;
        tracing::info!(target: "audit", user = %entry.user, peer = %entry.peer, op = "kick", path = "");
        tokio::spawn(async move {
            let _ = entry
                .handle
                .disconnect(
                    Disconnect::ByApplication,
                    "disconnected by the administrator".into(),
                    String::new(),
                )
                .await;
        });
        Ok(())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Arc<SessionEntry>>> {
        self.live.lock().expect("session registry poisoned")
    }
}
