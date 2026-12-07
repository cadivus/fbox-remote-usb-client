//! Async bridge: map USB/IP URB and UNLINK calls onto a backend.
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Forward this completion to the host (`vhci`).
    Forward,
    /// Drop it: the URB was unlinked, or the sequence was unknown.
    Drop,
}

#[derive(Debug, Clone, Default)]
pub struct UrbBridge {
    live: HashSet<u32>,
    cancelled: HashSet<u32>,
}

impl UrbBridge {
    /// New, empty bridge.
    pub fn new() -> Self {
        Self::default()
    }

    /// A new URB submitted under `seq`; re-lives a reused sequence number.
    pub fn submit(&mut self, seq: u32) {
        self.cancelled.remove(&seq);
        self.live.insert(seq);
    }

    /// `UNLINK(seq)` — suppress any completion for it.
    pub fn unlink(&mut self, seq: u32) {
        self.live.remove(&seq);
        self.cancelled.insert(seq);
    }

    /// A completion for `seq`. `Forward` only for a live URB we submitted;
    /// `Drop` for an unlinked seq or an unknown/stale one.
    pub fn on_completion(&mut self, seq: u32) -> Decision {
        // an explicitly-unlinked seq is dropped
        if self.cancelled.remove(&seq) {
            Decision::Drop
        } else if self.live.remove(&seq) {
            // forward a URB we actually submitted
            Decision::Forward
        } else {
            // neither live nor cancelled: a stale echo
            Decision::Drop
        }
    }

    /// Is `seq` currently suppressed as unlinked?
    pub fn is_unlinked(&self, seq: u32) -> bool {
        self.cancelled.contains(&seq)
    }

    /// Number of live (submitted, uncompleted) URBs.
    pub fn live_count(&self) -> usize {
        self.live.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The headline rule: an `UNLINK`d URB's completion is dropped even
    /// though the box still replies to it.
    #[test]
    fn unlinked_urb_completion_is_dropped() {
        let mut b = UrbBridge::new();
        b.submit(10);
        b.unlink(10);
        assert_eq!(b.on_completion(10), Decision::Drop);
        assert!(!b.is_unlinked(10)); // consumed by the drop
    }

    /// The pipelined/out-of-order case: submit A then B, unlink A, and B
    /// completes *first*. B still forwards; A's late completion drops.
    #[test]
    fn pipelined_out_of_order_suppresses_only_unlinked() {
        let mut b = UrbBridge::new();
        b.submit(1); // A
        b.submit(2); // B
        b.unlink(1);
        assert_eq!(b.on_completion(2), Decision::Forward);
        assert_eq!(b.on_completion(1), Decision::Drop);
    }

    /// A first completion for an unlinked URB is dropped once; the mark is not
    /// held forever, so a later reused sequence number is not falsely dropped.
    #[test]
    fn unlined_completion_dropped_once_reuse_not_suppressed() {
        let mut b = UrbBridge::new();
        b.submit(5);
        b.unlink(5);
        assert_eq!(b.on_completion(5), Decision::Drop);
        b.submit(5);
        assert_eq!(b.on_completion(5), Decision::Forward);
    }

    /// A freshly-resubmitted sequence number re-lives and forwards.
    #[test]
    fn resubmit_relives_sequence_number() {
        let mut b = UrbBridge::new();
        b.submit(7);
        b.unlink(7);
        assert!(b.is_unlinked(7));
        b.submit(7);
        assert!(!b.is_unlinked(7));
        assert_eq!(b.on_completion(7), Decision::Forward);
    }

    /// A completion for a sequence nobody submitted is a stale echo: drop it.
    #[test]
    fn completion_unknown_seq_is_dropped() {
        let mut b = UrbBridge::new();
        assert_eq!(b.on_completion(999), Decision::Drop);
    }

    /// Live counting reflects submits, unlinks, and completions.
    #[test]
    fn live_count_tracks_submission() {
        let mut b = UrbBridge::new();
        assert_eq!(b.live_count(), 0);
        b.submit(1);
        b.submit(2);
        assert_eq!(b.live_count(), 2);
        b.on_completion(1);
        assert_eq!(b.live_count(), 1);
        b.unlink(2);
        assert_eq!(b.live_count(), 0);
    }
}
