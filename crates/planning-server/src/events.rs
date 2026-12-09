//! Bounded live event fan-out for WebSocket and SSE clients.
//!
//! `StorePatched` revisions are retained in a 1,024-entry ring so a client can
//! resume with `since_rev`. Streaming text is throttled and never persisted;
//! the durable final output arrives through `StorePatched` and the body route.

use planning_core::server_protocol::{
    AgentDiscovery, Heartbeat, RunDiagnostic, RunTextDelta, ServerEvent, StorePatched,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::broadcast;

pub const RING_CAPACITY: usize = 1024;
pub const BROADCAST_CAPACITY: usize = 2048;
const TEXT_THROTTLE: Duration = Duration::from_millis(50);

#[derive(Default)]
struct PendingText {
    task_id: u64,
    seq: u64,
    buffer: String,
    last_flush: Option<Instant>,
}

pub struct EventsHub {
    tx: broadcast::Sender<ServerEvent>,
    ring: Mutex<VecDeque<StorePatched>>,
    text: Mutex<HashMap<u64, PendingText>>,
    revision: AtomicU64,
}

impl Default for EventsHub {
    fn default() -> Self {
        Self::new()
    }
}

impl EventsHub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        Self {
            tx,
            ring: Mutex::new(VecDeque::with_capacity(RING_CAPACITY)),
            text: Mutex::new(HashMap::new()),
            revision: AtomicU64::new(0),
        }
    }

    pub fn set_revision(&self, revision: u64) {
        self.revision.store(revision, Ordering::SeqCst);
    }

    pub fn current_rev(&self) -> u64 {
        self.revision.load(Ordering::SeqCst)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<ServerEvent> {
        self.tx.subscribe()
    }

    pub fn publish(&self, event: ServerEvent) {
        let _ = self.tx.send(event);
    }

    pub fn publish_patch(&self, patch: StorePatched) {
        self.set_revision(patch.server_rev);
        {
            let mut ring = self.ring.lock().expect("event ring poisoned");
            ring.push_back(patch.clone());
            while ring.len() > RING_CAPACITY {
                ring.pop_front();
            }
        }
        let _ = self.tx.send(ServerEvent::StorePatched(patch));
    }

    /// Events a client needs before it starts receiving live updates.
    pub fn replay_since(&self, since_rev: u64) -> Vec<ServerEvent> {
        let current = self.current_rev();
        let ring = self.ring.lock().expect("event ring poisoned");
        if since_rev == current {
            return vec![];
        }
        if since_rev > current {
            return vec![ServerEvent::SnapshotRequired {
                server_rev: current,
                reason: "The requested revision is ahead of the server.".into(),
            }];
        }
        if ring.is_empty() {
            return vec![ServerEvent::SnapshotRequired {
                server_rev: current,
                reason: "The server restarted and no stored deltas remain.".into(),
            }];
        }
        let oldest = ring
            .front()
            .map(|patch| patch.server_rev)
            .unwrap_or(current);
        if since_rev.saturating_add(1) < oldest {
            return vec![ServerEvent::SnapshotRequired {
                server_rev: current,
                reason: "The requested revision was evicted from the delta ring.".into(),
            }];
        }
        ring.iter()
            .filter(|patch| patch.server_rev > since_rev)
            .cloned()
            .map(ServerEvent::StorePatched)
            .collect()
    }

    /// Throttled transient assistant text. Buffered chunks flush on the next
    /// call after the throttle window, or through [`Self::flush_text`].
    pub fn stream_text(&self, run_id: u64, task_id: u64, chunk: &str) {
        if chunk.is_empty() {
            return;
        }
        let mut pending = self.text.lock().expect("text throttle poisoned");
        let entry = pending.entry(run_id).or_default();
        entry.task_id = task_id;
        entry.buffer.push_str(chunk);
        let now = Instant::now();
        let due = entry
            .last_flush
            .is_none_or(|last| now.duration_since(last) >= TEXT_THROTTLE);
        if due {
            Self::flush_entry(&self.tx, run_id, entry, now);
        }
    }

    fn flush_entry(
        tx: &broadcast::Sender<ServerEvent>,
        run_id: u64,
        entry: &mut PendingText,
        now: Instant,
    ) {
        if entry.buffer.is_empty() {
            entry.last_flush = Some(now);
            return;
        }
        entry.seq = entry.seq.saturating_add(1);
        let delta = RunTextDelta {
            run_id,
            task_id: entry.task_id,
            seq: entry.seq,
            chunk: std::mem::take(&mut entry.buffer),
        };
        entry.last_flush = Some(now);
        let _ = tx.send(ServerEvent::RunTextDelta(delta));
    }

    pub fn flush_run_text(&self, run_id: u64) {
        let mut pending = self.text.lock().expect("text throttle poisoned");
        if let Some(entry) = pending.get_mut(&run_id) {
            Self::flush_entry(&self.tx, run_id, entry, Instant::now());
        }
    }

    /// Drop buffered state only after a run has finished so its sequence
    /// numbers stay monotonic across intermediate flushes.
    pub fn finish_run_text(&self, run_id: u64) {
        let mut pending = self.text.lock().expect("text throttle poisoned");
        pending.remove(&run_id);
    }

    pub fn flush_text(&self) {
        let mut pending = self.text.lock().expect("text throttle poisoned");
        let now = Instant::now();
        for (run_id, entry) in pending.iter_mut() {
            Self::flush_entry(&self.tx, *run_id, entry, now);
        }
    }

    pub fn diagnostic(&self, run_id: u64, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        let _ = self.tx.send(ServerEvent::RunDiagnostic(RunDiagnostic {
            run_id,
            line: line.to_string(),
        }));
    }

    pub fn heartbeat(&self) {
        let _ = self.tx.send(ServerEvent::Heartbeat(Heartbeat {
            server_rev: self.current_rev(),
            ts_ms: chrono::Utc::now().timestamp_millis(),
        }));
    }

    pub fn agent_discovery(&self, discovery: AgentDiscovery) {
        let _ = self.tx.send(ServerEvent::AgentDiscoveryUpdated(discovery));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use planning_core::server_protocol::ServerEvent;

    fn text_sequences(receiver: &mut broadcast::Receiver<ServerEvent>) -> Vec<u64> {
        let mut sequences = Vec::new();
        loop {
            match receiver.try_recv() {
                Ok(ServerEvent::RunTextDelta(delta)) => sequences.push(delta.seq),
                Ok(_) => {}
                Err(broadcast::error::TryRecvError::Empty) => break,
                Err(broadcast::error::TryRecvError::Closed) => break,
                Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            }
        }
        sequences
    }

    #[test]
    fn text_sequence_survives_intermediate_flushes() {
        let hub = EventsHub::new();
        let mut receiver = hub.subscribe();

        hub.stream_text(7, 3, "first");
        // Flushing an empty buffer must not drop the run's sequence state.
        hub.flush_text();
        hub.stream_text(7, 3, "second");
        hub.flush_run_text(7);

        assert_eq!(text_sequences(&mut receiver), vec![1, 2]);

        // Only finishing the run resets the sequence.
        hub.finish_run_text(7);
        hub.stream_text(7, 3, "next run");
        assert_eq!(text_sequences(&mut receiver), vec![1]);
    }
}
