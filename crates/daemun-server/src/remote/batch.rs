//! Requests that wait together go out once (docs/DESIGN.md §16.6).
//!
//! Many accounts following the same remote log ask the same thing at the same moment. A
//! request that comes while an identical one is still waiting for a connection joins it,
//! and all of them get its answer. A request joins only one that has not been sent yet,
//! so the answer was read after every member asked: none is older than asking alone.
//! When connections are free nothing waits and nothing is shared.

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tokio::sync::watch;

use crate::fs::{FsError, FsResult};

/// Where a batch is, as its members see it.
enum Answer<T> {
    Waiting,
    Done(FsResult<T>),
    /// The leader was dropped (its request cancelled) before it had an answer.
    Gone,
}

pub struct Batch<T> {
    sent: AtomicBool,
    tx: watch::Sender<Answer<T>>,
}

impl<T> Batch<T> {
    /// Marks the request as going out: no one joins it from now on. Call it once the
    /// connection is in hand, right before the command.
    pub fn send(&self) {
        self.sent.store(true, Ordering::Release);
    }
}

pub struct Batches<K, T> {
    waiting: Mutex<HashMap<K, Arc<Batch<T>>>>,
}

impl<K: Eq + Hash + Clone, T: Clone> Batches<K, T> {
    pub fn new() -> Self {
        Self {
            waiting: Mutex::new(HashMap::new()),
        }
    }

    /// Runs `work` for `key`, or joins a batch for the same key that has not gone out.
    /// `work` must call [`Batch::send`] when it starts talking to the server.
    pub async fn run<F, Fut>(&self, key: K, work: F) -> FsResult<T>
    where
        F: FnOnce(Arc<Batch<T>>) -> Fut,
        Fut: Future<Output = FsResult<T>>,
    {
        let (batch, lead) = {
            let mut waiting = self.waiting.lock().expect("batch lock");
            match waiting.get(&key) {
                Some(b) if !b.sent.load(Ordering::Acquire) => (b.clone(), false),
                _ => {
                    let b = Arc::new(Batch {
                        sent: AtomicBool::new(false),
                        tx: watch::channel(Answer::Waiting).0,
                    });
                    waiting.insert(key.clone(), b.clone());
                    (b, true)
                }
            }
        };
        if !lead {
            let mut rx = batch.tx.subscribe();
            if let Ok(a) = rx.wait_for(|a| !matches!(a, Answer::Waiting)).await
                && let Answer::Done(out) = &*a
            {
                return copy(out);
            }
            // The leader was dropped before answering: ask alone.
            let own = Arc::new(Batch {
                sent: AtomicBool::new(true),
                tx: watch::channel(Answer::Waiting).0,
            });
            return work(own).await;
        }
        let mut lead = Leader {
            batches: self,
            key: Some(key),
            batch: batch.clone(),
        };
        let out = work(batch.clone()).await;
        lead.finish(Answer::Done(copy(&out)));
        out
    }

    #[cfg(test)]
    fn waiting(&self) -> usize {
        self.waiting.lock().expect("batch lock").len()
    }
}

/// Takes the leader's batch off the waiting list, also when its future is dropped.
struct Leader<'a, K: Eq + Hash, T> {
    batches: &'a Batches<K, T>,
    key: Option<K>,
    batch: Arc<Batch<T>>,
}

impl<K: Eq + Hash, T> Leader<'_, K, T> {
    /// Takes the batch off the list, so later requests start their own, then answers.
    fn finish(&mut self, answer: Answer<T>) {
        if let Some(key) = self.key.take() {
            let mut waiting = self.batches.waiting.lock().expect("batch lock");
            if waiting
                .get(&key)
                .is_some_and(|b| Arc::ptr_eq(b, &self.batch))
            {
                waiting.remove(&key);
            }
            drop(waiting);
            self.batch.tx.send_replace(answer);
        }
    }
}

impl<K: Eq + Hash, T> Drop for Leader<'_, K, T> {
    fn drop(&mut self) {
        self.finish(Answer::Gone);
    }
}

fn copy<T: Clone>(r: &FsResult<T>) -> FsResult<T> {
    match r {
        Ok(v) => Ok(v.clone()),
        Err(e) => Err(match e {
            FsError::NotFound => FsError::NotFound,
            FsError::Denied(s) => FsError::Denied(s.clone()),
            FsError::Exists => FsError::Exists,
            FsError::InvalidName => FsError::InvalidName,
            FsError::QuotaExceeded => FsError::QuotaExceeded,
            FsError::Failure(s) => FsError::Failure(s.clone()),
            FsError::Io(e) => FsError::Io(std::io::Error::new(e.kind(), e.to_string())),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::time::Duration;
    use tokio::sync::Semaphore;

    /// Ten requests behind a busy connection go out as one; a request after the
    /// answer goes out again.
    #[tokio::test]
    async fn waiting_requests_share_one_answer() {
        let batches = Arc::new(Batches::<&str, u32>::new());
        let conn = Arc::new(Semaphore::new(0));
        let sent = Arc::new(AtomicUsize::new(0));
        let ask = |b: Arc<Batches<&'static str, u32>>| {
            let (conn, sent) = (conn.clone(), sent.clone());
            async move {
                b.run("log", |batch| async move {
                    let _c = conn.acquire().await.unwrap();
                    batch.send();
                    Ok(sent.fetch_add(1, Ordering::SeqCst) as u32 + 7)
                })
                .await
            }
        };
        let tasks: Vec<_> = (0..10)
            .map(|_| tokio::spawn(ask(batches.clone())))
            .collect();
        tokio::time::sleep(Duration::from_millis(50)).await;
        conn.add_permits(1);
        for t in tasks {
            assert_eq!(t.await.unwrap().unwrap(), 7);
        }
        assert_eq!(sent.load(Ordering::SeqCst), 1);
        assert_eq!(batches.waiting(), 0);
        assert_eq!(ask(batches.clone()).await.unwrap(), 8);
    }

    /// A request that comes once the command is out does not take its (older) answer.
    #[tokio::test]
    async fn a_request_after_sending_goes_out_again() {
        let batches = Arc::new(Batches::<&str, u32>::new());
        let gate = Arc::new(Semaphore::new(0));
        let (b, g) = (batches.clone(), gate.clone());
        let first = tokio::spawn(async move {
            b.run("log", |batch| async move {
                batch.send();
                let _ = g.acquire().await.unwrap();
                Ok(1)
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = batches.run("log", |batch| async move {
            batch.send();
            Ok(2)
        });
        assert_eq!(second.await.unwrap(), 2);
        gate.add_permits(1);
        assert_eq!(first.await.unwrap().unwrap(), 1);
    }

    /// Members get the leader's error; a dropped leader leaves them to ask alone.
    #[tokio::test]
    async fn errors_are_shared_and_a_dropped_leader_is_survived() {
        let batches = Arc::new(Batches::<&str, u32>::new());
        let gate = Arc::new(Semaphore::new(0));
        let (b, g) = (batches.clone(), gate.clone());
        let leader = tokio::spawn(async move {
            b.run("log", |_batch| async move {
                let _ = g.acquire().await.unwrap();
                Err(FsError::NotFound)
            })
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let member = batches.run("log", |_| async { Ok(5) });
        gate.add_permits(1);
        assert!(matches!(member.await, Err(FsError::NotFound)));
        assert!(matches!(leader.await.unwrap(), Err(FsError::NotFound)));

        let b = batches.clone();
        let leader = tokio::spawn(async move {
            b.run("log", |_| std::future::pending::<FsResult<u32>>())
                .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        let member = tokio::spawn({
            let b = batches.clone();
            async move { b.run("log", |_| async { Ok(9) }).await }
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        leader.abort();
        assert_eq!(member.await.unwrap().unwrap(), 9);
        assert_eq!(batches.waiting(), 0);
    }
}
