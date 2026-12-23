//! Bounded out-of-band notification delivery queue (capacity 64).
//!
//! When saturated, drops the oldest `info` event so `warn` and `critical`
//! alerts are preserved. Never blocks callers or sleeps blindly.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::webhook::deliver_with_retry;
use super::{
    DeliveryOutcome, NotificationChannel, NotificationChannelKind, NotificationEvent,
    NotificationRetryConfig, NotificationSeverity, build_receipt, storage,
};

pub const QUEUE_CAPACITY: usize = 64;

pub struct QueuedDelivery {
    pub channel: Arc<dyn NotificationChannel>,
    pub event: NotificationEvent,
    pub timeout: Duration,
    pub retry: NotificationRetryConfig,
    pub recorded_utc: String,
}

#[derive(Default)]
struct QueueState {
    items: VecDeque<QueuedDelivery>,
    dropped_info: u64,
    dropped_non_info: u64,
    in_flight: usize,
    closed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnqueueResult {
    Queued,
    DroppedIncomingInfo,
    Closed,
}

pub struct NotificationQueue {
    inner: Arc<(Mutex<QueueState>, Condvar)>,
    cancel_tx: mpsc::SyncSender<()>,
    worker: Option<JoinHandle<()>>,
}

impl NotificationQueue {
    pub fn spawn(state_dir: Option<PathBuf>) -> Self {
        let inner = Arc::new((Mutex::new(QueueState::default()), Condvar::new()));
        let (cancel_tx, cancel_rx) = mpsc::sync_channel::<()>(1);
        let worker_inner = Arc::clone(&inner);
        let worker = thread::Builder::new()
            .name("keel-notify-q".into())
            .spawn(move || {
                let (lock, cvar) = &*worker_inner;
                loop {
                    let task = {
                        let Ok(mut guard) = lock.lock() else {
                            break;
                        };
                        while guard.items.is_empty() && !guard.closed {
                            guard = match cvar.wait(guard) {
                                Ok(g) => g,
                                Err(_) => return,
                            };
                        }
                        if let Some(item) = guard.items.pop_front() {
                            guard.in_flight += 1;
                            Some(item)
                        } else if guard.closed {
                            None
                        } else {
                            continue;
                        }
                    };
                    let Some(item) = task else {
                        break;
                    };
                    let started = Instant::now();
                    let (outcome, attempts) =
                        if item.channel.kind() == NotificationChannelKind::Webhook {
                            deliver_with_retry(
                                item.channel.as_ref(),
                                &item.event,
                                item.timeout,
                                &item.retry,
                                &cancel_rx,
                            )
                        } else {
                            let res = item.channel.deliver(&item.event, item.timeout);
                            let n = if matches!(res, DeliveryOutcome::Skipped { .. }) {
                                0
                            } else {
                                1
                            };
                            (res, n)
                        };
                    let elapsed_ms = started.elapsed().as_millis() as u64;
                    if let Some(dir) = &state_dir {
                        let receipt = build_receipt(
                            &item.event,
                            item.channel.id(),
                            outcome.outcome_label(),
                            outcome.http_status(),
                            attempts,
                            elapsed_ms,
                            &item.recorded_utc,
                        );
                        let _ = storage::append_receipts(dir, &[receipt]);
                    }
                    if let Ok(mut guard) = lock.lock() {
                        guard.in_flight = guard.in_flight.saturating_sub(1);
                        cvar.notify_all();
                    }
                }
            })
            .ok();
        Self {
            inner,
            cancel_tx,
            worker,
        }
    }

    pub fn enqueue(&self, item: QueuedDelivery) -> EnqueueResult {
        let (lock, cvar) = &*self.inner;
        let Ok(mut guard) = lock.lock() else {
            return EnqueueResult::Closed;
        };
        if guard.closed {
            return EnqueueResult::Closed;
        }
        if guard.items.len() >= QUEUE_CAPACITY {
            if let Some(pos) = guard
                .items
                .iter()
                .position(|q| q.event.severity == NotificationSeverity::Info)
            {
                guard.items.remove(pos);
                guard.dropped_info = guard.dropped_info.saturating_add(1);
            } else if item.event.severity == NotificationSeverity::Info {
                guard.dropped_info = guard.dropped_info.saturating_add(1);
                return EnqueueResult::DroppedIncomingInfo;
            } else {
                // Queue is full of warn/critical; shed the oldest item to make room.
                guard.items.pop_front();
                guard.dropped_non_info = guard.dropped_non_info.saturating_add(1);
            }
        }
        guard.items.push_back(item);
        cvar.notify_one();
        EnqueueResult::Queued
    }

    pub fn dropped_info(&self) -> u64 {
        self.inner.0.lock().map(|g| g.dropped_info).unwrap_or(0)
    }

    pub fn pending(&self) -> usize {
        self.inner
            .0
            .lock()
            .map(|g| g.items.len() + g.in_flight)
            .unwrap_or(0)
    }

    pub fn flush(&self, timeout: Duration) -> bool {
        let (lock, cvar) = &*self.inner;
        let deadline = Instant::now() + timeout;
        let Ok(mut guard) = lock.lock() else {
            return false;
        };
        while !guard.items.is_empty() || guard.in_flight > 0 {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return false;
            }
            let (next, _) = match cvar.wait_timeout(guard, remaining) {
                Ok(pair) => pair,
                Err(_) => return false,
            };
            guard = next;
        }
        true
    }

    pub fn shutdown(&mut self) {
        let _ = self.cancel_tx.try_send(());
        let (lock, cvar) = &*self.inner;
        if let Ok(mut guard) = lock.lock() {
            guard.closed = true;
            cvar.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for NotificationQueue {
    fn drop(&mut self) {
        self.shutdown();
    }
}
