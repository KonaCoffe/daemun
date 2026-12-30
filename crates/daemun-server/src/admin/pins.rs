//! `pin_renew` (docs/DESIGN.md §16.6): an FTPS share that asks for it pins whatever
//! certificate its server changes to.

use std::sync::Arc;
use std::time::Duration;

use daemun_core::api::AdminError;
use daemun_core::reason::Reason;
use daemun_core::remote::parse_pin;
use daemun_core::shares::ShareKind;

use super::AdminService;

impl AdminService {
    /// Looks for refused certificates every second. Each share's on its own, so a slow server
    /// does not hold up the others.
    pub(super) fn spawn_pin_renewal(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(service) = weak.upgrade() else {
                    return;
                };
                for (share, refused) in service.state.remotes.take_refused() {
                    let service = service.clone();
                    tokio::spawn(async move { service.renew_pin(&share, &refused).await });
                }
            }
        });
    }

    /// Pins the certificate a share refused, if the share asks for that and works with it.
    /// Says whether the share trusts it now.
    pub(super) async fn renew_pin(&self, name: &str, refused: &str) -> bool {
        let Some(share) = self.state.shares().get(name).cloned() else {
            return false;
        };
        // The first certificate is an administrator's to confirm.
        let old = match &share.kind {
            ShareKind::Ftp(f) if f.pin_renew => match &f.pin_sha256 {
                Some(pin) => pin.clone(),
                None => return false,
            },
            _ => return false,
        };
        if parse_pin(&old) == parse_pin(refused) {
            return true; // pinned meanwhile
        }
        // A certificate can be shown without holding its key, so nothing is saved until a
        // connection with it works.
        let mut kind = share.kind.clone();
        if let Err(e) = kind.trust(refused) {
            tracing::warn!(share = %name, error = %e, "changed certificate not trusted");
            return false;
        }
        if let Err(e) = crate::remote::connects(&kind).await {
            tracing::warn!(share = %name, error = %e, "changed certificate not trusted: no connection with it");
            return false;
        }
        let fingerprint = kind.fingerprint();
        let (seen, renewed) = (share.clone(), kind.clone());
        let edited = self
            .edit_shares(move |db, _| {
                let s = db.get_mut(&seen.name).map_err(|_| {
                    AdminError::from(Reason::ShareNotFound {
                        name: seen.name.clone(),
                    })
                })?;
                if s.kind != seen.kind {
                    return Err(AdminError::Internal("the share changed meanwhile".into()));
                }
                s.kind = renewed;
                Ok(())
            })
            .await;
        if let Err(e) = edited {
            // Another connection may have led to the same renewal.
            let shares = self.state.shares();
            if shares.get(name).is_some_and(|s| s.kind == kind) {
                return true;
            }
            tracing::warn!(share = %name, error = %e, "changed certificate not saved");
            return false;
        }
        tracing::info!(target: "audit", user = "", peer = "renewal", op = "share-pin-renew", path = %share.name, detail = %format!("{old} -> {refused}"));
        self.state
            .remotes
            .reconnect(&share.name, &kind, &fingerprint)
            .await;
        true
    }
}
