//! The bytes the capture path may hold in flight.

use std::sync::atomic::{AtomicU64, Ordering};

/// A shared byte allowance: the tap takes bytes before it sends them and the recorder gives
/// them back once it has used the message.
pub struct Budget {
    limit: u64,
    used: AtomicU64,
}

impl Budget {
    pub fn new(limit: u64) -> Budget {
        Budget {
            limit,
            used: AtomicU64::new(0),
        }
    }

    /// Reserves `bytes`; false, with nothing reserved, when they would pass the limit.
    pub fn take(&self, bytes: u64) -> bool {
        self.used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                used.checked_add(bytes).filter(|&total| total <= self.limit)
            })
            .is_ok()
    }

    /// Gives back `bytes` taken earlier.
    pub fn release(&self, bytes: u64) {
        let _ = self
            .used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |used| {
                Some(used.saturating_sub(bytes))
            });
    }

    /// The bytes taken and not yet released.
    pub fn used(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_take_past_the_limit_reserves_nothing() {
        let budget = Budget::new(10);
        assert!(budget.take(6));
        assert!(!budget.take(5));
        assert_eq!(budget.used(), 6);
        assert!(budget.take(4));
    }

    #[test]
    fn release_makes_room_and_never_goes_below_zero() {
        let budget = Budget::new(10);
        assert!(budget.take(10));
        budget.release(4);
        assert!(budget.take(4));
        budget.release(100);
        assert_eq!(budget.used(), 0);
    }
}
