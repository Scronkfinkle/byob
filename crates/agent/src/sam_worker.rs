//! Asynchronous, deduplicated background worker for `wv-serve` persistent `p-SAM` calls
//! (`POST /v1/sam/seed` and `POST /v1/sam/reset`).
//!
//! Lazily spawns a single bounded `byob-sam` thread on first use so non-`wv-serve` endpoints
//! and `--wv-psam off` incur zero thread or HTTP overhead. All network work runs under
//! `catch_unwind` and errors are logged at `debug` so SAM never disrupts a turn.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash as _, Hasher as _};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const QUEUE_CAP: usize = 64;
const MAX_HASHES_PER_SESSION: usize = 256;

enum SamJob {
    Seed { llm: byob_llm::Client, session: String, text: String, clear: bool },
    Reset { llm: byob_llm::Client },
    Flush { done: SyncSender<()> },
}

#[derive(Default)]
struct SamCounters {
    seeds: AtomicU64,
    seeded_tokens: AtomicU64,
}

/// Cheaply cloneable handle to the engine's lazy `byob-sam` background worker.
#[derive(Clone, Default)]
pub(crate) struct SamHandle {
    tx: Arc<Mutex<Option<SyncSender<SamJob>>>>,
    counters: Arc<SamCounters>,
}

impl SamHandle {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// `(completed_seed_calls, total_seeded_tokens)` since the last `reset()`.
    pub(crate) fn stats(&self) -> (u64, u64) {
        (self.counters.seeds.load(Ordering::Relaxed), self.counters.seeded_tokens.load(Ordering::Relaxed))
    }

    /// Queue a non-blocking `POST /v1/sam/seed` (dual-codec seeded by `wv-serve v1.5.22+`).
    /// Returns `true` if queued onto the worker.
    pub(crate) fn seed(&self, llm: byob_llm::Client, session: String, text: String, clear: bool) -> bool {
        if session.is_empty() || text.is_empty() {
            return false;
        }
        let Some(tx) = self.ensure_worker() else {
            return false;
        };
        tx.try_send(SamJob::Seed { llm, session, text, clear }).is_ok()
    }

    /// Queue a non-blocking `POST /v1/sam/reset` when starting a fresh chat session.
    pub(crate) fn reset(&self, llm: byob_llm::Client) {
        self.counters.seeds.store(0, Ordering::Relaxed);
        self.counters.seeded_tokens.store(0, Ordering::Relaxed);
        let Some(tx) = self.ensure_worker() else {
            return;
        };
        let _ = tx.try_send(SamJob::Reset { llm });
    }

    /// Wait up to `timeout` for previously queued SAM jobs to land on `wv-serve`.
    /// No-op if no worker was ever spawned.
    pub(crate) fn flush(&self, timeout: Duration) {
        let tx = {
            let Ok(guard) = self.tx.lock() else { return };
            guard.clone()
        };
        let Some(tx) = tx else { return };
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        if tx.try_send(SamJob::Flush { done: done_tx }).is_ok() {
            match done_rx.recv_timeout(timeout) {
                Ok(()) | Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {}
            }
        }
    }

    fn ensure_worker(&self) -> Option<SyncSender<SamJob>> {
        let mut guard = self.tx.lock().ok()?;
        if let Some(tx) = guard.as_ref() {
            return Some(tx.clone());
        }
        let (tx, rx) = mpsc::sync_channel::<SamJob>(QUEUE_CAP);
        let counters = Arc::clone(&self.counters);
        let spawned = thread::Builder::new().name("byob-sam".into()).spawn(move || run_worker(rx, counters));
        match spawned {
            Ok(_) => {
                *guard = Some(tx.clone());
                Some(tx)
            }
            Err(e) => {
                log::debug!("could not spawn byob-sam worker: {e}");
                None
            }
        }
    }
}

fn content_hash(text: &str) -> u64 {
    let mut h = DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
}

fn run_worker(rx: mpsc::Receiver<SamJob>, counters: Arc<SamCounters>) {
    let mut seen: HashMap<String, HashSet<u64>> = HashMap::new();
    while let Ok(job) = rx.recv() {
        let res = catch_unwind(AssertUnwindSafe(|| match job {
            SamJob::Seed { llm, session, text, clear } => {
                if clear {
                    seen.remove(&session);
                }
                let hash = content_hash(&text);
                let entry = seen.entry(session.clone()).or_default();
                if entry.len() >= MAX_HASHES_PER_SESSION {
                    entry.clear();
                }
                if !clear && !entry.insert(hash) {
                    return;
                }
                if clear {
                    entry.insert(hash);
                }
                match llm.sam_seed(&session, &text, clear) {
                    Ok(n) => {
                        counters.seeds.fetch_add(1, Ordering::Relaxed);
                        counters.seeded_tokens.fetch_add(u64::try_from(n).unwrap_or(0), Ordering::Relaxed);
                    }
                    Err(e) => log::debug!("wv-serve sam_seed failed: {e}"),
                }
            }
            SamJob::Reset { llm } => {
                seen.clear();
                counters.seeds.store(0, Ordering::Relaxed);
                counters.seeded_tokens.store(0, Ordering::Relaxed);
                if let Err(e) = llm.sam_reset() {
                    log::debug!("wv-serve sam_reset failed: {e}");
                }
            }
            SamJob::Flush { done } => {
                let _ = done.try_send(());
            }
        }));
        if res.is_err() {
            log::debug!("byob-sam worker caught a panic; continuing");
        }
    }
}
