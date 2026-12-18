//! Audit and status for self-updates (docs/DESIGN.md §22, step 4). The detached helper
//! never writes the audit log itself: it asks the running service, and a service that
//! starts after an unreported update records it then.

use daemun_core::update::{Kind, Phase, UpdateState, UpdateSummary};

use super::AdminService;

impl AdminService {
    pub fn update_begin(&self, kind: Kind, from: &str, to: &str, sha256: &str, user: Option<&str>) {
        let op = match kind {
            Kind::Update => "update-start",
            Kind::Rollback => "update-rollback-start",
        };
        tracing::info!(target: "audit", user = user.unwrap_or(""), peer = "admin", op,
            path = %format!("{from} -> {to}"), sha256);
    }

    /// Audits a finished update once: `update-done`, `update-rollback` or `update-failed`.
    pub fn report_update(&self) {
        let path = UpdateState::path(&self.dir);
        let mut state = match UpdateState::load(&path) {
            Ok(Some(s)) if s.phase.is_finished() && !s.reported => s,
            Ok(_) => return,
            Err(e) => {
                tracing::warn!(error = %e, path = %path.display(), "cannot read the update state");
                return;
            }
        };
        let target = format!("{} -> {}", state.from, state.to);
        let error = state.error.as_deref().unwrap_or("");
        match state.phase {
            Phase::Verified => {
                tracing::info!(target: "audit", user = "", peer = "admin", op = "update-done",
                    path = %target, id = %state.id);
            }
            Phase::RolledBack => {
                tracing::warn!(target: "audit", user = "", peer = "admin", op = "update-rollback",
                    path = %target, id = %state.id, error, ok = false);
            }
            _ => {
                tracing::error!(target: "audit", user = "", peer = "admin", op = "update-failed",
                    path = %target, id = %state.id, error, ok = false);
            }
        }
        state.reported = true;
        if let Err(e) = state.save(&path) {
            tracing::warn!(error = %e, "cannot mark the update as reported");
        }
    }

    pub(crate) fn last_update(&self) -> Option<UpdateSummary> {
        UpdateState::load(&UpdateState::path(&self.dir))
            .ok()
            .flatten()
            .map(|s| s.summary())
    }
}
