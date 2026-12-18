//! Audit queries for the console and CLI. M2 owns this file.

use daemun_core::api::{AdminResult, AuditEntry, AuditQuery};

use super::AdminService;

impl AdminService {
    pub fn query_audit(&self, q: &AuditQuery) -> AdminResult<Vec<AuditEntry>> {
        self.audit.query(q)
    }
}
