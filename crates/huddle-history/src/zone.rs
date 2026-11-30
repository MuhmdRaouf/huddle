//! The UTC offsets of the reader's zone across a range, so days and buckets follow its calendar
//! on both sides of a daylight-saving change.

const MINUTE_MS: i64 = 60_000;

/// The offsets a zone uses over time. Each change is in force from its `from_ms` until the next
/// one; the first is also in force before its own `from_ms`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    /// `(from_ms, offset_ms east of UTC)`, ascending by `from_ms`, never empty.
    changes: Vec<(u64, i64)>,
}

impl Zone {
    /// One offset, `offset_min` minutes east of UTC, for every time.
    pub fn fixed(offset_min: i32) -> Zone {
        Zone {
            changes: vec![(0, i64::from(offset_min) * MINUTE_MS)],
        }
    }

    /// The zone of `(from_ms, offset_min)` changes; `None` when the list is empty or its
    /// `from_ms` are not strictly ascending.
    pub fn changes(changes: &[(u64, i32)]) -> Option<Zone> {
        let ascending = changes.windows(2).all(|pair| pair[0].0 < pair[1].0);
        (!changes.is_empty() && ascending).then(|| Zone {
            changes: changes
                .iter()
                .map(|(from_ms, offset_min)| (*from_ms, i64::from(*offset_min) * MINUTE_MS))
                .collect(),
        })
    }

    /// The offset in force at `at_ms`, in milliseconds east of UTC.
    pub(crate) fn offset_at(&self, at_ms: u64) -> i64 {
        let later = self
            .changes
            .partition_point(|(from_ms, _)| *from_ms <= at_ms);
        self.changes
            .get(later.saturating_sub(1))
            .map_or(0, |(_, offset)| *offset)
    }

    /// The local day number of `at_ms`: days since the epoch on the zone's calendar.
    pub(crate) fn day(&self, at_ms: i64) -> i64 {
        let at = u64::try_from(at_ms).unwrap_or(0);
        at_ms
            .saturating_add(self.offset_at(at))
            .div_euclid(86_400_000)
    }

    /// The start of the `width_ms` bucket holding `at_ms`. A bucket is a stretch of local time,
    /// and it starts where that local start falls, under the offset in force there: a day that
    /// holds a change stays one bucket, and the hour a change repeats is two.
    pub(crate) fn bucket_start(&self, at_ms: u64, width_ms: u64) -> u64 {
        let width = i64::try_from(width_ms.max(1)).unwrap_or(i64::MAX);
        let at = i64::try_from(at_ms).unwrap_or(i64::MAX);
        let local = at.saturating_add(self.offset_at(at_ms)).div_euclid(width) * width;
        let row_offset = self.offset_at(at_ms);
        let guess = u64::try_from(local.saturating_sub(row_offset)).unwrap_or(0);
        u64::try_from(local.saturating_sub(self.offset_at(guess))).unwrap_or(0)
    }
}

impl From<i32> for Zone {
    fn from(offset_min: i32) -> Zone {
        Zone::fixed(offset_min)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: u64 = 3_600_000;
    const DAY: u64 = 86_400_000;
    /// 2026-03-29 01:00 UTC: Berlin moves from +60 to +120.
    const SPRING: u64 = 1_774_746_000_000;
    /// 2026-10-25 01:00 UTC: Berlin moves from +120 back to +60.
    const AUTUMN: u64 = 1_792_890_000_000;

    fn berlin() -> Zone {
        Zone::changes(&[(0, 60), (SPRING, 120), (AUTUMN, 60)]).expect("zone")
    }

    #[test]
    fn s43_a_fixed_zone_keeps_the_single_offset_grid() {
        let zone = Zone::fixed(120);
        let at = 10 * DAY + 23 * HOUR;
        assert_eq!(zone.bucket_start(at, DAY), 10 * DAY + 22 * HOUR);
        assert_eq!(zone.day(at as i64), 11);
    }

    #[test]
    fn s43_the_spring_day_is_one_day_bucket_starting_at_local_midnight() {
        let zone = berlin();
        let before = SPRING - HOUR / 2; // 01:30 local, +60
        let after = SPRING + HOUR; // 04:00 local, +120
        let midnight = SPRING - 2 * HOUR; // 2026-03-28 23:00 UTC
        assert_eq!(zone.bucket_start(before, DAY), midnight);
        assert_eq!(zone.bucket_start(after, DAY), midnight);
        assert_eq!(zone.day(before as i64), zone.day(after as i64));
    }

    #[test]
    fn s43_the_repeated_autumn_hour_is_two_hour_buckets() {
        let zone = berlin();
        let first = AUTUMN - HOUR / 2; // 02:30 local, +120
        let second = AUTUMN + HOUR / 2; // 02:30 local again, +60
        assert_eq!(zone.bucket_start(first, HOUR), AUTUMN - HOUR);
        assert_eq!(zone.bucket_start(second, HOUR), AUTUMN);
        let midnight = AUTUMN - 3 * HOUR; // 2026-10-24 22:00 UTC
        assert_eq!(zone.bucket_start(first, DAY), midnight);
        assert_eq!(zone.bucket_start(second, DAY), midnight);
    }

    #[test]
    fn s43_changes_must_ascend_and_be_present() {
        assert_eq!(Zone::changes(&[]), None);
        assert_eq!(Zone::changes(&[(5, 60), (5, 120)]), None);
        assert_eq!(Zone::changes(&[(9, 60), (5, 120)]), None);
        let one = Zone::changes(&[(7, 60)]).expect("one change");
        assert_eq!(
            one.offset_at(0),
            60 * MINUTE_MS,
            "the first change also holds before it"
        );
    }
}
