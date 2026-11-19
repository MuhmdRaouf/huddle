//! huddle-daemon: capture boot. Each daemon start takes the next number of a counter kept in a
//! 0600 file; a capture id is that number in its high half, so two processes of one home never
//! share an id.

use std::fs;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use huddle_config::paths::Paths;
use huddle_history::History;

/// Bumps the counter and answers this start's boot number. `None` when the number cannot be
/// stored: one line says so and the router then gives no ids.
pub fn start(paths: &Paths, db: &Path, log: &dyn Fn(String)) -> Option<u32> {
    match next_boot(&paths.capture_boot, db) {
        Ok(boot) => Some(boot),
        Err(reason) => {
            log(format!("huddle-router: capture ids off: {reason}"));
            None
        }
    }
}

/// How long a start waits for another start's read-increase-write to finish.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Whether the lock waits on after `error`: a busy or interrupted attempt is retried until
/// the deadline, any other error ends the wait.
pub fn waits_on(error: &std::io::Error, now: Instant, deadline: Instant) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
    ) && now < deadline
}

/// The counter plus one, written before it is returned. A missing or unreadable file starts from
/// the highest boot any stored capture id holds, so a deleted file never reuses a boot. The
/// read, increase and write run under an exclusive lock, so two starts never take one number.
fn next_boot(file: &Path, db: &Path) -> Result<u32, String> {
    let _lock = lock(file).map_err(|error| format!("the boot counter is locked: {error}"))?;
    let previous = match fs::read_to_string(file)
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
    {
        Some(previous) => previous,
        None => highest_stored_boot(db),
    };
    let boot = previous
        .checked_add(1)
        .ok_or_else(|| "the boot counter is spent".to_owned())?;
    write_counter(file, boot)
        .map_err(|error| format!("the boot counter cannot be written: {error}"))?;
    Ok(boot)
}

fn highest_stored_boot(db: &Path) -> u32 {
    let highest = History::open_existing(db)
        .ok()
        .and_then(|history| history.max_capture().ok().flatten());
    highest.map_or(0, |id| u32::try_from(id >> 32).unwrap_or(u32::MAX))
}

/// Write to a temp file, fsync it, rename it over the counter.
fn write_counter(file: &Path, boot: u32) -> std::io::Result<()> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let temp = file.with_extension("tmp");
    let mut out = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    out.write_all(format!("{boot}\n").as_bytes())?;
    out.sync_all()?;
    fs::rename(&temp, file)?;
    if let Some(dir) = file.parent() {
        fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

/// An exclusive `flock` on a file beside the counter, held until the guard drops. The kernel
/// frees it when the process dies, so a crashed start never blocks the next one.
fn lock(file: &Path) -> std::io::Result<fs::File> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(file.with_extension("lock"))?;
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        // SAFETY: the descriptor is open for the life of `lock`.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(lock);
        }
        let error = std::io::Error::last_os_error();
        if !waits_on(&error, Instant::now(), deadline) {
            return Err(error);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}
