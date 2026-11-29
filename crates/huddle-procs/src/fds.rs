//! The open-file limit of this process and how many files it holds open.

use std::io;

/// The soft and hard `RLIMIT_NOFILE` of this process; a limit with no ceiling reads `u64::MAX`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limit {
    pub soft: u64,
    pub hard: u64,
}

/// The directory listing this platform's open descriptors.
#[cfg(target_os = "linux")]
const FD_DIR: &str = "/proc/self/fd";
#[cfg(not(target_os = "linux"))]
const FD_DIR: &str = "/dev/fd";

/// macOS refuses a soft limit above this, whatever the hard limit says.
#[cfg(target_os = "macos")]
const MACOS_OPEN_MAX: u64 = 10240;

fn from_rlim(value: libc::rlim_t) -> u64 {
    if value == libc::RLIM_INFINITY {
        u64::MAX
    } else {
        value
    }
}

fn to_rlim(value: u64) -> libc::rlim_t {
    libc::rlim_t::try_from(value).unwrap_or(libc::RLIM_INFINITY)
}

/// The current limit.
pub fn limit() -> io::Result<Limit> {
    let mut raw = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes one rlimit struct through the pointer.
    if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut raw) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Limit {
        soft: from_rlim(raw.rlim_cur),
        hard: from_rlim(raw.rlim_max),
    })
}

fn set_soft(soft: u64, hard: u64) -> io::Result<()> {
    let raw = libc::rlimit {
        rlim_cur: to_rlim(soft),
        rlim_max: to_rlim(hard),
    };
    // SAFETY: setrlimit only reads the struct through the pointer.
    if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Raises the soft limit to `target`, never past the hard limit and never below the current
/// soft limit, and returns the limit now in force. A target above what the system allows raises
/// the limit as far as it lets it.
pub fn raise_soft_limit(target: u64) -> io::Result<Limit> {
    let now = limit()?;
    let wanted = target.min(now.hard).max(now.soft);
    if wanted == now.soft {
        return Ok(now);
    }
    if let Err(error) = set_soft(wanted, now.hard) {
        retry_after_refusal(error, wanted, now)?;
    }
    limit()
}

/// macOS caps the soft limit at OPEN_MAX: one retry at that ceiling when it still raises the limit.
#[cfg(target_os = "macos")]
fn retry_after_refusal(error: io::Error, wanted: u64, now: Limit) -> io::Result<()> {
    match after_refusal(wanted, now, MACOS_OPEN_MAX) {
        AfterRefusal::Ask(retry) => set_soft(retry, now.hard),
        AfterRefusal::Keep => Ok(()),
        AfterRefusal::Refused => Err(error),
    }
}

/// What to do after the system refuses a soft limit of `wanted`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AfterRefusal {
    /// Ask once more for this lower soft limit.
    Ask(u64),
    /// The soft limit already sits at or above the system's ceiling: keep it.
    Keep,
    /// The refusal stands.
    Refused,
}

/// The next step after a refusal of `wanted`, given the limit in force and the system's ceiling.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn after_refusal(wanted: u64, now: Limit, ceiling: u64) -> AfterRefusal {
    let retry = ceiling.min(wanted);
    if retry > now.soft && retry < wanted {
        return AfterRefusal::Ask(retry);
    }
    if now.soft >= ceiling {
        return AfterRefusal::Keep;
    }
    AfterRefusal::Refused
}

/// Other platforms have no ceiling below the hard limit: the refusal stands.
#[cfg(not(target_os = "macos"))]
fn retry_after_refusal(error: io::Error, _wanted: u64, _now: Limit) -> io::Result<()> {
    Err(error)
}

/// How many files this process holds open, counted from the kernel's list of its descriptors.
/// The listing holds one descriptor for itself, which is left out.
pub fn open_count() -> io::Result<u64> {
    let mut entries = 0u64;
    for entry in std::fs::read_dir(FD_DIR)? {
        entry?;
        entries += 1;
    }
    Ok(entries.saturating_sub(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn x6_raising_the_soft_limit_never_passes_the_hard_limit() {
        let before = limit().expect("limit");
        let after = raise_soft_limit(u64::MAX).expect("raise");
        assert!(after.soft <= after.hard, "{after:?}");
        assert!(after.soft >= before.soft, "{before:?} {after:?}");
        let low = raise_soft_limit(1).expect("a lower target keeps the limit");
        assert_eq!(low.soft, after.soft, "the soft limit never drops");
    }

    #[test]
    fn x250_a_refusal_keeps_a_soft_limit_already_at_or_above_the_ceiling() {
        let ceiling = 10240;
        for soft in [ceiling, 245_760] {
            let now = Limit {
                soft,
                hard: u64::MAX,
            };
            assert_eq!(
                after_refusal(u64::MAX, now, ceiling),
                AfterRefusal::Keep,
                "{now:?}"
            );
        }
        let low = Limit {
            soft: 256,
            hard: u64::MAX,
        };
        assert_eq!(
            after_refusal(u64::MAX, low, ceiling),
            AfterRefusal::Ask(ceiling)
        );
        assert_eq!(after_refusal(4096, low, ceiling), AfterRefusal::Refused);
    }

    #[test]
    fn x6_the_open_count_grows_by_one_per_opened_file() {
        // Other tests in this process open and close files too, so a delta that is not exactly
        // three is measured again.
        let exact = (0..20).any(|_| {
            let before = open_count().expect("count");
            let files: Vec<_> = (0..3)
                .map(|_| std::fs::File::open("/dev/null").expect("open"))
                .collect();
            let during = open_count().expect("count");
            drop(files);
            during == before + 3
        });
        assert!(exact, "three opened files must add three to the count");
    }
}
