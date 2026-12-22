//! Where the web console listens, changed while it runs (docs/DESIGN.md §12.4). The console
//! (`daemun-web`) moves its own listener; this keeps config.toml in step.

use daemun_core::api::{AdminError, AdminResult};
use daemun_core::config::WebConfig;
use daemun_core::reason::Reason;

use super::AdminService;

impl AdminService {
    /// The console may not take the port SFTP listens on.
    pub fn check_web_port(&self, port: u16) -> AdminResult<()> {
        if port == self.status().port {
            return Err(Reason::WebPortIsSftp { port }.into());
        }
        Ok(())
    }

    /// Saves `[web]` once the console listens as it says.
    pub async fn save_web(&self, web: WebConfig, by: &str) -> AdminResult<()> {
        let url = format!("{}://{}/", web.scheme(), web.listen);
        {
            // Config writers take this lock, so a port change and this do not undo each other.
            let _guard = self.port_change.lock().await;
            let mut cfg = self.config();
            cfg.web = web;
            cfg.save(&self.dir)
                .map_err(|e| AdminError::Internal(format!("saving config.toml: {e:#}").into()))?;
            *self.config.write().expect("config lock poisoned") = cfg;
        }
        tracing::info!(target: "audit", user = %by, peer = "admin", op = "web-set", path = %url);
        Ok(())
    }
}
