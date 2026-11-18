//! Capture ids: one integer per captured request, unique across processes and restarts.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// Hands out `boot << 32 | sequence`. The daemon gives each start its own boot number, so two
/// processes of one home never share an id, and a later boot's ids are larger than every earlier
/// one. The sequence counts from 0 in this process; at `u32::MAX` the ids stop instead of wrapping.
pub struct CaptureIds {
    boot: u64,
    seq: AtomicU64,
    refused: AtomicBool,
}

impl CaptureIds {
    pub fn new(boot: u32) -> CaptureIds {
        CaptureIds {
            boot: u64::from(boot) << 32,
            seq: AtomicU64::new(0),
            refused: AtomicBool::new(false),
        }
    }

    /// The next id, or `None` once the sequence is spent.
    pub fn next(&self) -> Option<u64> {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        if seq > u64::from(u32::MAX) {
            return None;
        }
        Some(self.boot | seq)
    }

    /// True once, the first time the caller asks after the sequence ran out: the caller logs it.
    pub fn refused_first_time(&self) -> bool {
        !self.refused.swap(true, Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x102_ids_are_unique_and_rise_within_one_boot() {
        let ids = CaptureIds::new(7);
        let got: Vec<u64> = (0..1_000).filter_map(|_| ids.next()).collect();
        assert_eq!(got.len(), 1_000);
        assert!(got.windows(2).all(|pair| pair[0] < pair[1]), "{got:?}");
        assert_eq!(got[0], 7 << 32);
    }

    #[test]
    fn x102_a_later_boot_is_larger_than_every_earlier_id() {
        let early = CaptureIds::new(3);
        let last = (0..100).filter_map(|_| early.next()).max().expect("ids");
        let late = CaptureIds::new(4);
        assert!(late.next().expect("an id") > last);
    }

    #[test]
    fn x102_two_boots_never_share_an_id() {
        let (one, two) = (CaptureIds::new(1), CaptureIds::new(2));
        let mut all: Vec<u64> = (0..10_000)
            .flat_map(|_| [one.next(), two.next()])
            .flatten()
            .collect();
        assert_eq!(all.len(), 20_000);
        all.sort_unstable();
        all.dedup();
        assert_eq!(all.len(), 20_000);
    }

    #[test]
    fn x102_the_sequence_stops_at_u32_max_and_never_wraps() {
        let ids = CaptureIds::new(9);
        ids.seq.store(u64::from(u32::MAX), Ordering::Relaxed);
        assert_eq!(ids.next(), Some((9 << 32) | u64::from(u32::MAX)));
        assert_eq!(ids.next(), None);
        assert_eq!(ids.next(), None);
        assert!(ids.refused_first_time());
        assert!(!ids.refused_first_time());
    }
}
