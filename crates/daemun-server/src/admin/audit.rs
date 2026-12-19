//! Audit queries for the console and CLI, and keeping the daily log files (§7.1). M2 owns
//! this file.

use std::sync::{Arc, Weak};

use daemun_core::api::{
    AdminError, AdminResult, AuditEntry, AuditQuery, LogKind, LogStorage, PruneResult,
};
use daemun_core::config::RetentionConfig;

use super::AdminService;
use crate::retention;

impl AdminService {
    /// Reads files, a big day for a while: on a blocking thread, off the async workers.
    pub async fn query_audit(&self, q: &AuditQuery) -> AdminResult<Vec<AuditEntry>> {
        let (log, q) = (self.audit.clone(), q.clone());
        tokio::task::spawn_blocking(move || log.query(&q))
            .await
            .map_err(|e| AdminError::Internal(format!("audit query: {e}")))?
    }

    pub fn log_storage(&self) -> AdminResult<LogStorage> {
        let keep = self.config().retention;
        let usage = |kind, days, mb| {
            retention::usage(self.data_dir(), kind, days, mb)
                .map_err(|e| AdminError::Internal(format!("reading the log folder: {e}")))
        };
        Ok(LogStorage {
            audit: usage(LogKind::Audit, keep.audit_days, keep.audit_max_mb)?,
            server: usage(LogKind::Server, keep.log_days, keep.log_max_mb)?,
        })
    }

    /// Removes daily files older than `keep_days` by hand. Audited, the audit log's own
    /// cleanup too: the record lands in today's file, which is always kept.
    /// `by` is the web administrator who asked, empty from the CLI.
    pub fn prune_logs(&self, kind: LogKind, keep_days: u32, by: &str) -> AdminResult<PruneResult> {
        if keep_days == 0 {
            return Err(AdminError::Invalid("keep at least 1 day".into()));
        }
        let done = self.prune(kind, keep_days)?;
        tracing::info!(target: "audit", user = %by, peer = "admin", op = "log-prune", path = %format!("{} keep {keep_days}d: {} files", name(kind), done.files));
        Ok(done)
    }

    fn prune(&self, kind: LogKind, keep_days: u32) -> AdminResult<PruneResult> {
        retention::prune(self.data_dir(), kind, keep_days)
            .map_err(|e| AdminError::Internal(format!("cleaning up {}: {e}", name(kind))))
    }

    /// The `[retention]` cleanup: once at start, then every hour, by age and then by size.
    /// Only what it removed is audited, so a quiet hour leaves no record.
    pub(crate) fn spawn_retention(self: &Arc<Self>) {
        let weak: Weak<Self> = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tick.tick().await;
                let Some(admin) = weak.upgrade() else { return };
                let _ = tokio::task::spawn_blocking(move || admin.apply_retention()).await;
            }
        });
    }

    /// One `[retention]` pass: by age, then by size.
    fn apply_retention(&self) {
        let keep = self.config().retention;
        for (kind, days, mb) in [
            (LogKind::Audit, keep.audit_days, keep.audit_max_mb),
            (LogKind::Server, keep.log_days, keep.log_max_mb),
        ] {
            if days > 0 {
                self.auto_pruned(kind, format!("keep {days}d"), self.prune(kind, days));
            }
            if mb > 0 {
                let r = retention::prune_to_size(self.data_dir(), kind, u64::from(mb) << 20)
                    .map_err(|e| AdminError::Internal(e.to_string()));
                self.auto_pruned(kind, format!("keep {mb} MB"), r);
            }
        }
    }

    pub fn retention(&self) -> RetentionConfig {
        self.config().retention
    }

    /// Changes `[retention]` while running: saved to config.toml, the server log file size
    /// applies from the next line, and a cleanup runs at once with the new limits.
    pub async fn set_retention(
        &self,
        r: RetentionConfig,
        by: &str,
    ) -> AdminResult<RetentionConfig> {
        if r.log_file_max_mb > 0 && r.log_max_mb > 0 && r.log_file_max_mb > r.log_max_mb {
            return Err(AdminError::Invalid(
                "log_file_max_mb must not be larger than log_max_mb".into(),
            ));
        }
        {
            // Config writers take this lock, so a port change and this do not undo each other.
            let _guard = self.port_change.lock().await;
            let mut cfg = self.config();
            cfg.retention = r.clone();
            cfg.save(&self.dir)
                .map_err(|e| AdminError::Internal(format!("saving config.toml: {e:#}")))?;
            *self.config.write().expect("config lock poisoned") = cfg;
        }
        retention::set_server_log_file_max(u64::from(r.log_file_max_mb) << 20);
        tracing::info!(target: "audit", user = %by, peer = "admin", op = "retention-set", path = %format!(
            "audit {}d/{}MB, server {}d/{}MB, file {}MB",
            r.audit_days, r.audit_max_mb, r.log_days, r.log_max_mb, r.log_file_max_mb
        ));
        // A handful of file removals: quick enough to do here.
        self.apply_retention();
        Ok(r)
    }
}

impl AdminService {
    fn auto_pruned(&self, kind: LogKind, rule: String, r: AdminResult<PruneResult>) {
        match r {
            Ok(r) if r.files > 0 => {
                tracing::info!(target: "audit", user = "", peer = "retention", op = "log-prune", path = %format!("{} {rule}: {} files", name(kind), r.files));
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("log cleanup ({}): {e}", name(kind)),
        }
    }
}

fn name(kind: LogKind) -> &'static str {
    match kind {
        LogKind::Audit => "audit log",
        LogKind::Server => "server log",
    }
}
