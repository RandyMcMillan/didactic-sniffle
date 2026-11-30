//! Worker-pool task orchestrator for pool jobs: payout-leg signing and
//! audit anchoring (plan P1: the pool itself; real cryptography lands
//! in `jobs::crypto` at P2, payout/audit builders at P4).
//!
//! Ported from the toy orchestrator sketch (toy_coordinator_v2.rs) with
//! the simulation layer removed: the queue, worker lifecycle, stats,
//! and shutdown are real; task *execution* is stubbed until the crypto
//! phases land. The design notes on the toy's bugs apply here: results
//! travel on a bounded channel, shutdown always joins, and stats are
//! per-task atomic updates.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, Sender, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

pub mod anchor_spec;
pub mod audit;
pub mod crypto;
pub mod entity;
pub mod memo;
pub mod payout;
pub mod sealed;
pub mod submit;
pub mod submit_spec;
pub mod trail;
pub mod wiring;

/// Core's `MAX_OP_RETURN_RELAY` policy limit: the maximum payload an
/// OP_RETURN output carries under standardness rules. The audit anchor
/// is size-gated by this from day one so oversized records fail loudly
/// at task time instead of at serialization.
pub const MAX_OP_RETURN_PAYLOAD: usize = 80;

#[derive(Debug, Clone)]
pub enum TaskType {
    /// Sign one miner's payout leg (P2 signs for real; P1 validates the
    /// request shape only).
    PayoutSign {
        miner: String,
        address: String,
        amount_sats: u64,
    },
    /// Anchor an audit record of pool state (the window's scores/split
    /// hashes and chain tip) in an OP_RETURN-sized payload.
    AuditAnchor {
        window: u64,
        metadata_payload: String,
    },
}

#[derive(Debug, Clone)]
pub struct Task {
    pub id: u64,
    pub payload: TaskType,
}

#[derive(Debug, Clone)]
pub struct TaskResult {
    pub task_id: u64,
    pub worker_id: usize,
    pub success: bool,
    pub output_summary: String,
}

#[derive(Debug)]
enum Command {
    Process(Task),
    Shutdown,
}

#[derive(Debug, Default)]
pub struct PoolStats {
    pub tasks_processed: AtomicU64,
    pub tasks_failed: AtomicU64,
    pub active_workers: AtomicU64,
}

/// A fixed-size pool of worker threads consuming tasks from one queue.
/// Clone-free: submit via `&self`, collect via `poll_results`, retire
/// via `shutdown` (joins every worker).
pub struct Pool {
    sender: Sender<Command>,
    workers: Vec<JoinHandle<()>>,
    results: Receiver<TaskResult>,
    stats: Arc<PoolStats>,
    running: Arc<std::sync::atomic::AtomicBool>,
}

impl Pool {
    pub fn new(num_workers: usize) -> Self {
        let (sender, queue) = std::sync::mpsc::channel::<Command>();
        // Bounded: a flooded results channel must apply backpressure to
        // senders, not grow without limit like the toy's unbounded one.
        let (res_tx, results) = sync_channel::<TaskResult>(1024);
        let queue = Arc::new(std::sync::Mutex::new(queue));
        let stats = Arc::new(PoolStats::default());
        let running = Arc::new(std::sync::atomic::AtomicBool::new(true));

        let mut workers = Vec::with_capacity(num_workers);
        for worker_id in 0..num_workers.max(1) {
            let queue = Arc::clone(&queue);
            let res_tx: SyncSender<TaskResult> = res_tx.clone();
            let stats = Arc::clone(&stats);
            let running = Arc::clone(&running);
            workers.push(std::thread::spawn(move || {
                stats.active_workers.fetch_add(1, Ordering::SeqCst);
                loop {
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    let command = match queue.lock() {
                        Ok(rx) => rx.recv(),
                        Err(_) => break,
                    };
                    match command {
                        Ok(Command::Process(task)) => {
                            let (success, summary) = execute(task.payload);
                            if success {
                                stats
                                    .tasks_processed
                                    .fetch_add(1, Ordering::SeqCst);
                            } else {
                                stats
                                    .tasks_failed
                                    .fetch_add(1, Ordering::SeqCst);
                            }
                            let result = TaskResult {
                                task_id: task.id,
                                worker_id,
                                success,
                                output_summary: summary,
                            };
                            if res_tx.try_send(result).is_err() {
                                // Results full: the consumer is gone or
                                // drowning. Drop the result rather than
                                // block a worker forever.
                                stats
                                    .tasks_failed
                                    .fetch_add(1, Ordering::SeqCst);
                            }
                        }
                        Ok(Command::Shutdown) => break,
                        Err(_) => break,
                    }
                }
                stats.active_workers.fetch_sub(1, Ordering::SeqCst);
            }));
        }

        Self {
            sender,
            workers,
            results,
            stats,
            running,
        }
    }

    pub fn submit(&self, task: Task) -> Result<(), &'static str> {
        if !self.running.load(Ordering::Acquire) {
            return Err("pool is shut down");
        }
        self.sender
            .send(Command::Process(task))
            .map_err(|_| "queue closed")
    }

    pub fn poll_results(&self) -> Vec<TaskResult> {
        let mut out = Vec::new();
        while let Ok(r) = self.results.try_recv() {
            out.push(r);
        }
        out
    }

    pub fn stats(&self) -> &PoolStats {
        &self.stats
    }

    /// Flag the pool down, signal every worker, and join them all.
    /// Idempotent; takes `&mut self` so a shut pool cannot accept work.
    pub fn shutdown(&mut self) {
        self.running.store(false, Ordering::Release);
        for _ in 0..self.workers.len() {
            let _ = self.sender.send(Command::Shutdown);
        }
        for w in self.workers.drain(..) {
            let _ = w.join();
        }
    }
}

/// Stub execution (P1): validate task shape; real work arrives with the
/// crypto phases.
fn execute(payload: TaskType) -> (bool, String) {
    match payload {
        TaskType::PayoutSign {
            miner,
            address,
            amount_sats,
        } => {
            if amount_sats == 0 {
                return (false, format!("payout for {miner}: zero amount"));
            }
            if address.is_empty() {
                return (false, format!("payout for {miner}: empty address"));
            }
            (
                true,
                format!("payout leg queued for {miner} ({amount_sats} sats to {address})"),
            )
        }
        TaskType::AuditAnchor {
            window,
            metadata_payload,
        } => {
            let len = metadata_payload.len();
            if len > MAX_OP_RETURN_PAYLOAD {
                return (
                    false,
                    format!("audit anchor window {window}: {len} bytes exceeds {MAX_OP_RETURN_PAYLOAD}"),
                );
            }
            (
                true,
                format!(
                    "audit anchor accepted for window {window} ({len} bytes)"
                ),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn collect_all(pool: &Pool, expect: usize) -> Vec<TaskResult> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut all = Vec::new();
        while Instant::now() < deadline {
            all.extend(pool.poll_results());
            if all.len() >= expect {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        all
    }

    #[test]
    fn processes_all_tasks_across_workers() {
        let mut pool = Pool::new(3);
        let n: usize = 30;
        for id in 0..n {
            let task = Task {
                id: id as u64,
                payload: TaskType::AuditAnchor {
                    window: id as u64,
                    metadata_payload: format!("window {id}"),
                },
            };
            pool.submit(task).unwrap();
        }
        let results = collect_all(&pool, n);
        assert_eq!(results.len(), n);
        assert!(results.iter().all(|r| r.success));
        assert_eq!(
            pool.stats().tasks_processed.load(Ordering::SeqCst) as usize,
            n
        );
        pool.shutdown();
    }

    #[test]
    fn oversized_audit_anchor_fails() {
        let mut pool = Pool::new(1);
        pool.submit(Task {
            id: 1,
            payload: TaskType::AuditAnchor {
                window: 1,
                metadata_payload: "x".repeat(MAX_OP_RETURN_PAYLOAD + 1),
            },
        })
        .unwrap();
        let results = collect_all(&pool, 1);
        assert_eq!(results.len(), 1);
        assert!(!results[0].success);
        assert_eq!(pool.stats().tasks_failed.load(Ordering::SeqCst), 1);
        pool.shutdown();
    }

    #[test]
    fn zero_amount_payout_fails() {
        let mut pool = Pool::new(1);
        pool.submit(Task {
            id: 1,
            payload: TaskType::PayoutSign {
                miner: "miner-1".into(),
                address: "tb1qexample".into(),
                amount_sats: 0,
            },
        })
        .unwrap();
        let results = collect_all(&pool, 1);
        assert!(!results[0].success);
        pool.shutdown();
    }

    #[test]
    fn shutdown_joins_every_worker() {
        let mut pool = Pool::new(4);
        pool.submit(Task {
            id: 1,
            payload: TaskType::AuditAnchor {
                window: 1,
                metadata_payload: "ok".into(),
            },
        })
        .unwrap();
        pool.shutdown();
        assert_eq!(pool.stats().active_workers.load(Ordering::SeqCst), 0);
        assert!(pool
            .submit(Task {
                id: 2,
                payload: TaskType::AuditAnchor {
                    window: 2,
                    metadata_payload: "late".into(),
                },
            })
            .is_err());
    }
}
