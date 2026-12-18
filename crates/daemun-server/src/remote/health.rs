//! Connection state of a remote share and when it may try again (docs/DESIGN.md §20).
//!
//! Only connecting, logging in and checks change the state; an operation that fails on one
//! file (not found, denied) says nothing about the server. While a share is down every
//! operation fails at once, except one that is let through when the next try is due.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use daemun_core::api::{Event, HealthState, ShareHealth};
use daemun_core::remote::{HealthOpts, Reconnect};
use tokio::sync::broadcast;

use crate::fs::{FsError, FsResult};

pub struct Health {
    share: String,
    opts: HealthOpts,
    inner: Mutex<Inner>,
    events: Option<broadcast::Sender<Event>>,
    /// A background check of this share is running.
    checking: AtomicBool,
}

struct Inner {
    state: HealthState,
    error: Option<String>,
    since: SystemTime,
    next_try: Option<(Instant, SystemTime)>,
    /// Wait before the next try; doubles on each failure, up to `retry_max`.
    delay: Duration,
    /// One operation is trying to reconnect; the others fail at once meanwhile.
    attempting: bool,
    checked: Option<SystemTime>,
    last_probe: Instant,
}

fn unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Refusals that trying again cannot fix: the SFTP host key is unconfirmed or changed.
fn needs_trust(e: &FsError) -> bool {
    matches!(e, FsError::Denied(m) if m.starts_with("the remote host key"))
}

impl Health {
    pub fn new(
        share: &str,
        opts: HealthOpts,
        events: Option<broadcast::Sender<Event>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            share: share.to_string(),
            opts,
            inner: Mutex::new(Inner {
                state: HealthState::Idle,
                error: None,
                since: SystemTime::now(),
                next_try: None,
                delay: opts.retry_delay.into(),
                attempting: false,
                checked: None,
                last_probe: Instant::now(),
            }),
            events,
            checking: AtomicBool::new(false),
        })
    }

    pub fn share(&self) -> &str {
        &self.share
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().expect("health lock poisoned")
    }

    pub fn snapshot(&self) -> ShareHealth {
        Self::view(&self.lock())
    }

    fn view(i: &Inner) -> ShareHealth {
        ShareHealth {
            state: i.state,
            error: i.error.clone(),
            since_unix: Some(unix(i.since)),
            next_try_unix: i.next_try.map(|(_, wall)| unix(wall)),
            checked_unix: i.checked.map(unix),
        }
    }

    fn emit(&self, i: &Inner) {
        if let Some(tx) = &self.events {
            let _ = tx.send(Event::ShareHealth {
                name: self.share.clone(),
                health: Self::view(i),
            });
        }
    }

    fn set_state(&self, i: &mut Inner, state: HealthState) {
        if i.state != state {
            i.state = state;
            i.since = SystemTime::now();
        }
    }

    fn unavailable(&self, i: &Inner) -> FsError {
        let why = i.error.as_deref().unwrap_or("not connected");
        let msg = match i.state {
            HealthState::Disabled => format!(
                "remote share '{}' is off after a failure ({why}); reconnect it from the console",
                self.share
            ),
            HealthState::NeedsTrust => why.to_string(),
            _ => match i.next_try {
                Some((at, _)) => format!(
                    "remote share '{}' is unavailable ({why}); trying again in {}s",
                    self.share,
                    at.saturating_duration_since(Instant::now())
                        .as_secs()
                        .max(1)
                ),
                None => format!("remote share '{}' is unavailable ({why})", self.share),
            },
        };
        FsError::Failure(msg)
    }

    /// Called before connecting. Fails at once while the share is down, unless this caller
    /// is the one let through to try again (`Ticket::single`).
    pub fn enter(self: &Arc<Self>) -> FsResult<Ticket> {
        let mut i = self.lock();
        let due = match i.state {
            HealthState::Idle | HealthState::Connected => {
                return Ok(Ticket::new(self, false));
            }
            HealthState::NeedsTrust | HealthState::Disabled => false,
            HealthState::Failed | HealthState::Connecting => {
                !i.attempting && i.next_try.is_none_or(|(at, _)| Instant::now() >= at)
            }
        };
        if !due {
            return Err(self.unavailable(&i));
        }
        i.attempting = true;
        self.set_state(&mut i, HealthState::Connecting);
        self.emit(&i);
        Ok(Ticket::new(self, true))
    }

    fn succeeded(&self, single: bool) {
        let mut i = self.lock();
        if single {
            i.attempting = false;
        }
        i.checked = Some(SystemTime::now());
        i.last_probe = Instant::now();
        if i.state == HealthState::Connected {
            return;
        }
        self.set_state(&mut i, HealthState::Connected);
        i.error = None;
        i.next_try = None;
        i.delay = self.opts.retry_delay.into();
        tracing::info!(share = %self.share, "remote share connected");
        self.emit(&i);
    }

    fn failed(&self, single: bool, e: &FsError) {
        let mut i = self.lock();
        if single {
            i.attempting = false;
        } else if matches!(i.state, HealthState::Failed | HealthState::Connecting) {
            return; // another operation already recorded this outage
        }
        let floor: Duration = self.opts.retry_delay.into();
        let first = !matches!(i.state, HealthState::Failed | HealthState::Connecting);
        i.error = Some(e.to_string());
        if needs_trust(e) {
            self.set_state(&mut i, HealthState::NeedsTrust);
            i.next_try = None;
        } else if self.opts.reconnect == Reconnect::Manual {
            self.set_state(&mut i, HealthState::Disabled);
            i.next_try = None;
        } else {
            i.delay = if first {
                floor
            } else {
                (i.delay * 2).min(self.opts.retry_max.into()).max(floor)
            };
            i.next_try = Some((Instant::now() + i.delay, SystemTime::now() + i.delay));
            self.set_state(&mut i, HealthState::Failed);
        }
        let state = match i.state {
            HealthState::NeedsTrust => "needs-trust",
            HealthState::Disabled => "disabled (reconnect=manual)",
            _ => "failed",
        };
        match i.next_try {
            Some(_) => {
                tracing::warn!(share = %self.share, state, error = %e, retry_in_secs = i.delay.as_secs(), "remote share unavailable")
            }
            None => {
                tracing::warn!(share = %self.share, state, error = %e, "remote share unavailable")
            }
        }
        self.emit(&i);
    }

    /// "Reconnect now": forgets the wait, so the next caller tries at once.
    pub fn reset(&self) {
        let mut i = self.lock();
        i.attempting = false;
        i.delay = self.opts.retry_delay.into();
        if !matches!(i.state, HealthState::Idle | HealthState::Connected) {
            i.next_try = None;
            self.set_state(&mut i, HealthState::Failed);
        }
    }

    /// The share is down, may reconnect by itself, and its wait is over.
    pub fn retry_due(&self) -> bool {
        let i = self.lock();
        i.state == HealthState::Failed
            && !i.attempting
            && i.next_try.is_some_and(|(at, _)| Instant::now() >= at)
    }

    /// The share is up and its open connections are due for a check. Marks the check as
    /// started, so it is not due again until the next interval.
    pub fn take_probe(&self) -> bool {
        let interval: Duration = self.opts.health_interval.into();
        let mut i = self.lock();
        if interval.is_zero()
            || i.state != HealthState::Connected
            || i.last_probe.elapsed() < interval
        {
            return false;
        }
        i.last_probe = Instant::now();
        true
    }

    /// An open connection answered a check.
    pub fn probed(&self) {
        self.lock().checked = Some(SystemTime::now());
    }

    /// Runs `f` unless a check of this share is already running.
    pub async fn exclusive(&self, f: impl AsyncFnOnce()) {
        if self.checking.swap(true, Ordering::AcqRel) {
            return;
        }
        struct Clear<'a>(&'a AtomicBool);
        impl Drop for Clear<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _clear = Clear(&self.checking);
        f().await;
    }
}

/// Permission to connect, settled with the outcome. Dropped unsettled (the operation was
/// cancelled), it lets the next caller try.
pub struct Ticket {
    health: Arc<Health>,
    single: bool,
    settled: bool,
}

impl Ticket {
    fn new(health: &Arc<Health>, single: bool) -> Self {
        Self {
            health: health.clone(),
            single,
            settled: false,
        }
    }

    /// This caller is the one trying again after a failure: one attempt, no retries.
    pub fn single(&self) -> bool {
        self.single
    }

    /// For a caller that passed while the share was up and then waited (for a free
    /// connection): if another operation has since found it down, fail now instead of
    /// trying the dead server with retries.
    pub fn recheck(self) -> FsResult<Self> {
        if self.single {
            return Ok(self);
        }
        let i = self.health.lock();
        if matches!(i.state, HealthState::Idle | HealthState::Connected) {
            drop(i);
            return Ok(self);
        }
        Err(self.health.unavailable(&i))
    }

    pub fn ok(mut self) {
        self.settled = true;
        self.health.succeeded(self.single);
    }

    pub fn fail(mut self, e: &FsError) {
        self.settled = true;
        self.health.failed(self.single, e);
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        if self.settled || !self.single {
            return;
        }
        let mut i = self.health.lock();
        i.attempting = false;
        if i.state == HealthState::Connecting {
            i.state = HealthState::Failed;
            self.health.emit(&i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daemun_core::dur::Dur;

    fn opts(reconnect: Reconnect) -> HealthOpts {
        HealthOpts {
            reconnect,
            retry_delay: Dur::secs(0),
            retry_max: Dur::secs(0),
            health_interval: Dur::secs(60),
        }
    }

    #[test]
    fn a_failure_fails_others_fast_and_lets_one_retry() {
        let h = Health::new("nas", opts(Reconnect::Auto), None);
        h.enter().unwrap().fail(&FsError::Failure("refused".into()));
        assert_eq!(h.snapshot().state, HealthState::Failed);
        let retry = h.enter().unwrap();
        assert!(retry.single());
        let err = h.enter().err().unwrap().to_string();
        assert!(err.contains("unavailable (refused)"), "{err}");
        retry.ok();
        assert_eq!(h.snapshot().state, HealthState::Connected);
        assert!(!h.enter().unwrap().single());
    }

    #[test]
    fn callers_that_waited_fail_once_the_share_is_down() {
        let h = Health::new("nas", opts(Reconnect::Auto), None);
        let waiting = h.enter().unwrap();
        h.enter().unwrap().fail(&FsError::Failure("refused".into()));
        assert!(waiting.recheck().is_err());
        let retry = h.enter().unwrap();
        assert!(retry.recheck().is_ok(), "the one let through still tries");
    }

    #[test]
    fn a_dropped_retry_lets_the_next_caller_try() {
        let h = Health::new("nas", opts(Reconnect::Auto), None);
        h.enter().unwrap().fail(&FsError::Failure("x".into()));
        drop(h.enter().unwrap());
        assert!(h.enter().unwrap().single());
    }

    #[test]
    fn manual_and_untrusted_keys_wait_for_an_admin() {
        let h = Health::new("nas", opts(Reconnect::Manual), None);
        h.enter().unwrap().fail(&FsError::Failure("x".into()));
        assert_eq!(h.snapshot().state, HealthState::Disabled);
        assert!(h.enter().is_err() && !h.retry_due());
        h.reset();
        assert!(h.enter().unwrap().single());

        let h = Health::new("box", opts(Reconnect::Auto), None);
        let e = FsError::Denied("the remote host key changed: trusted a, offered b".into());
        h.enter().unwrap().fail(&e);
        assert_eq!(h.snapshot().state, HealthState::NeedsTrust);
        assert!(h.enter().is_err() && !h.retry_due());
    }

    #[test]
    fn waits_double_up_to_the_limit() {
        let mut o = opts(Reconnect::Auto);
        o.retry_delay = Dur::secs(2);
        o.retry_max = Dur::secs(5);
        let h = Health::new("nas", o, None);
        h.enter().unwrap().fail(&FsError::Failure("x".into()));
        assert_eq!(h.lock().delay, Duration::from_secs(2));
        for want in [4, 5, 5] {
            h.lock().next_try = None;
            h.enter().unwrap().fail(&FsError::Failure("x".into()));
            assert_eq!(h.lock().delay, Duration::from_secs(want));
        }
    }
}
