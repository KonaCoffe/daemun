//! How much one client may take of the SSH listener: connections open at once, in all and
//! per address, and failed logins per address (docs/DESIGN.md §15.2). The per-connection
//! attempt limit alone is no limit: a client opens as many connections as it likes.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use daemun_core::config::Config;

/// Addresses remembered for failed logins before the expired ones are dropped.
const FAILURES_KEPT: usize = 10_000;

pub struct Limits {
    max_total: usize,
    max_per_ip: usize,
    pub login_timeout: Duration,
    /// Wrong passwords one connection may send; 0 for no limit.
    pub max_attempts: usize,
    max_failures: usize,
    window: Duration,
    open: Mutex<Open>,
    failures: Mutex<HashMap<IpAddr, Failures>>,
}

#[derive(Default)]
struct Open {
    total: usize,
    by_ip: HashMap<IpAddr, usize>,
}

struct Failures {
    count: usize,
    since: Instant,
}

/// One admitted connection; gives its place back when dropped.
pub struct Admitted {
    limits: Arc<Limits>,
    ip: IpAddr,
}

impl Drop for Admitted {
    fn drop(&mut self) {
        let mut open = self.limits.open.lock().expect("limits lock");
        open.total = open.total.saturating_sub(1);
        if let Some(n) = open.by_ip.get_mut(&self.ip) {
            *n -= 1;
            if *n == 0 {
                open.by_ip.remove(&self.ip);
            }
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::new(&Config::default())
    }
}

impl Limits {
    pub fn new(cfg: &Config) -> Self {
        Self {
            max_total: cfg.server.max_connections,
            max_per_ip: cfg.server.max_connections_per_ip,
            login_timeout: Duration::from_secs(cfg.server.login_timeout_secs.max(1)),
            max_attempts: cfg.auth.max_attempts_per_conn,
            max_failures: cfg.auth.max_failures_per_ip,
            window: Duration::from_secs(cfg.auth.failure_window_secs),
            open: Mutex::default(),
            failures: Mutex::default(),
        }
    }

    /// A place for a new connection from `ip`, or `None` when it would pass a limit.
    pub fn admit(self: &Arc<Self>, ip: IpAddr) -> Option<Admitted> {
        let mut open = self.open.lock().expect("limits lock");
        let mine = open.by_ip.get(&ip).copied().unwrap_or(0);
        if self.max_total > 0 && open.total >= self.max_total
            || self.max_per_ip > 0 && mine >= self.max_per_ip
        {
            return None;
        }
        open.total += 1;
        *open.by_ip.entry(ip).or_default() += 1;
        Some(Admitted {
            limits: self.clone(),
            ip,
        })
    }

    /// Whether `ip` failed too often lately: its logins are then refused without a hash.
    pub fn blocked(&self, ip: IpAddr) -> bool {
        if self.max_failures == 0 {
            return false;
        }
        let failures = self.failures.lock().expect("limits lock");
        failures
            .get(&ip)
            .is_some_and(|f| f.count >= self.max_failures && f.since.elapsed() < self.window)
    }

    pub fn failed(&self, ip: IpAddr) {
        if self.max_failures == 0 {
            return;
        }
        let mut failures = self.failures.lock().expect("limits lock");
        if failures.len() >= FAILURES_KEPT {
            failures.retain(|_, f| f.since.elapsed() < self.window);
        }
        let f = failures.entry(ip).or_insert(Failures {
            count: 0,
            since: Instant::now(),
        });
        if f.since.elapsed() >= self.window {
            *f = Failures {
                count: 0,
                since: Instant::now(),
            };
        }
        f.count += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits(total: usize, per_ip: usize, failures: usize) -> Arc<Limits> {
        let mut cfg = Config::default();
        cfg.server.max_connections = total;
        cfg.server.max_connections_per_ip = per_ip;
        cfg.auth.max_failures_per_ip = failures;
        Arc::new(Limits::new(&cfg))
    }

    #[test]
    fn connections_are_limited_in_all_and_per_address() {
        let l = limits(3, 2, 0);
        let (a, b): (IpAddr, IpAddr) = ("10.0.0.1".parse().unwrap(), "10.0.0.2".parse().unwrap());
        let a1 = l.admit(a).unwrap();
        let _a2 = l.admit(a).unwrap();
        assert!(l.admit(a).is_none(), "per address");
        let _b1 = l.admit(b).unwrap();
        assert!(l.admit(b).is_none(), "in all");
        drop(a1);
        assert!(
            l.admit(b).is_some(),
            "a closed connection gives its place back"
        );
    }

    #[test]
    fn an_address_that_fails_too_often_is_refused() {
        let l = limits(0, 0, 3);
        let (a, b): (IpAddr, IpAddr) = ("10.0.0.1".parse().unwrap(), "10.0.0.2".parse().unwrap());
        for _ in 0..3 {
            assert!(!l.blocked(a));
            l.failed(a);
        }
        assert!(l.blocked(a));
        assert!(!l.blocked(b), "other addresses are not");
        assert!(!limits(0, 0, 0).blocked(a), "0 turns it off");
    }
}
