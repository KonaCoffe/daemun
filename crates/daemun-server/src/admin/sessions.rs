//! Live session listing and kicking. M3 owns this file.

use daemun_core::api::{AdminResult, SessionInfo};

use super::AdminService;

impl AdminService {
    pub fn list_sessions(&self) -> Vec<SessionInfo> {
        self.state.sessions.list()
    }

    pub fn kick_session(&self, id: u64) -> AdminResult<()> {
        self.state.sessions.kick(id)
    }
}
