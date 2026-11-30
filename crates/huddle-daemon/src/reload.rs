//! huddle-daemon: reload. The daemon's polls of providers.toml and config.toml: stat the file
//! each tick, read it when its fingerprint changed, say what should change, and log a bad file
//! once per distinct error.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, SystemTime};

use huddle_config::capture::CaptureSettings;
use huddle_config::fault::{self, Fault, Problem};
use huddle_config::providers_file::{ProvidersFileError, providers_path, read_enabled};

/// How often the daemon polls providers.toml.
pub const POLL: Duration = Duration::from_secs(2);

/// What one poll tells the daemon to do with its lanes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReloadAction {
    Keep,
    /// The enabled list changed: swap to these providers. An empty list drops every lane, so a
    /// removed provider's key is never used again; Anthropic requests keep going through.
    Swap(Vec<String>),
}

/// The providers providers.toml enables, from one read of the file; its fault when it cannot be
/// read or does not parse. A missing or empty file enables none.
pub fn providers_now(config_dir: &Path, known: &[&str]) -> Result<Vec<String>, Fault> {
    read_enabled(config_dir, known).map_err(|error| match error {
        ProvidersFileError::Invalid { fault, .. } => fault,
        // A read error names the path and the OS's reason only; it counts as a broken file.
        _ => Fault {
            file: fault::PROVIDERS_FILE,
            position: None,
            problem: Problem::Syntax,
        },
    })
}

/// Watches the router dir's providers.toml. One poll per tick: the poll stats the file first
/// and reads it once, only when its fingerprint (mtime, length) changed, so an untouched file
/// costs no read. What the read brings becomes a lane change; a file that does not parse keeps
/// the lanes and holds its fault for the caller to log.
pub struct ProvidersWatch {
    config_dir: PathBuf,
    known: Vec<&'static str>,
    /// The fingerprint the last tick saw. `new` takes it before the first read, so a provider
    /// enabled while the daemon starts changes the file after this snapshot and the first tick
    /// swaps instead of missing it.
    last: Option<Fingerprint>,
    /// Set while the file does not parse.
    fault: Option<Fault>,
}

impl ProvidersWatch {
    /// Takes the baseline fingerprint, then makes the first read, which it answers too: a
    /// provider enabled while the daemon starts changes the file after this snapshot, so the
    /// first tick swaps instead of missing it.
    pub fn new(
        config_dir: PathBuf,
        known: Vec<&'static str>,
    ) -> (ProvidersWatch, Result<Vec<String>, Fault>) {
        let baseline = fingerprint(&providers_path(&config_dir));
        let first = providers_now(&config_dir, &known);
        let watch = ProvidersWatch {
            config_dir,
            known,
            last: Some(baseline),
            fault: first.as_ref().err().cloned(),
        };
        (watch, first)
    }

    /// The fault of the last read, while the file does not parse.
    pub fn fault(&self) -> Option<Fault> {
        self.fault.clone()
    }

    /// One poll: one read when the fingerprint moved. A file that does not parse keeps the lanes
    /// and holds its fault.
    pub fn tick(&mut self) -> ReloadAction {
        let now = fingerprint(&providers_path(&self.config_dir));
        if self.last.as_ref() == Some(&now) {
            return ReloadAction::Keep;
        }
        self.last = Some(now);
        match providers_now(&self.config_dir, &self.known) {
            Ok(names) => {
                self.fault = None;
                ReloadAction::Swap(names)
            }
            Err(fault) => {
                self.fault = Some(fault);
                ReloadAction::Keep
            }
        }
    }
}

/// What one read of config.toml gives the router: the dashboard hosts, the `[capture]` table and
/// whether the file parses.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigRead {
    pub hosts: Vec<String>,
    pub capture: CaptureSettings,
    /// Set while the file does not parse; the hosts and capture are then those of the last good
    /// read (none and off when there was none).
    pub fault: Option<Fault>,
}

/// Watches config.toml: the dashboard hosts and the `[capture]` table. The poll stats the file
/// first and reads it only when its fingerprint (mtime, length) changed, so an untouched file
/// costs no read while a change applies within one poll.
pub struct ConfigWatch {
    path: PathBuf,
    /// `None` until the first read, so the first tick always reads.
    last: Option<Fingerprint>,
    /// The answer of the last read; a tick whose fingerprint matches answers it again.
    read: ConfigRead,
}

impl ConfigWatch {
    pub fn new(path: PathBuf) -> ConfigWatch {
        ConfigWatch {
            path,
            last: None,
            read: ConfigRead::default(),
        }
    }

    /// One poll. A file that does not parse (a syntax error, an unknown section or key, a wrong
    /// type, a value out of range, a host that is not a bare name) keeps the hosts and capture of
    /// the last good read and answers its fault; the caller logs the fault.
    pub fn tick(&mut self) -> ConfigRead {
        let now = fingerprint(&self.path);
        if self.last.as_ref() == Some(&now) {
            return self.read.clone();
        }
        self.last = Some(now);
        match fault::read_config(&self.path) {
            Ok(file) => {
                let file = file.unwrap_or_default();
                self.read = ConfigRead {
                    hosts: file.hosts,
                    capture: file.capture,
                    fault: None,
                };
            }
            Err(fault) => self.read.fault = Some(fault),
        }
        self.read.clone()
    }
}

/// What the router currently holds of the `[capture]` table. The flag is the one cheap read the
/// request path makes; the settings carry the limits for the upkeep.
#[derive(Default)]
pub struct CaptureState {
    enabled: AtomicBool,
    settings: RwLock<CaptureSettings>,
    /// The router's own flag, once the router exists; every poll's answer reaches it.
    router_flag: OnceLock<Arc<AtomicBool>>,
}

impl CaptureState {
    /// Whether the router stores request text now.
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// The settings of the last poll.
    pub fn settings(&self) -> CaptureSettings {
        *self.settings.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Connects the router's capture flag: it takes the current answer now and every later one.
    /// The first call wins.
    pub fn bind(&self, flag: Arc<AtomicBool>) {
        flag.store(self.enabled(), Ordering::Relaxed);
        let _ = self.router_flag.set(flag);
    }

    /// Stores a poll's settings; answers the flag it replaced.
    pub fn apply(&self, settings: CaptureSettings) -> bool {
        // A poisoned lock still holds a whole value.
        *self.settings.write().unwrap_or_else(|e| e.into_inner()) = settings;
        if let Some(flag) = self.router_flag.get() {
            flag.store(settings.enabled, Ordering::Relaxed);
        }
        self.enabled.swap(settings.enabled, Ordering::Relaxed)
    }
}

/// What a watched file must keep for its poll to skip it: that it exists, its size and its mtime.
/// A missing file has one fingerprint like any other, so a file that appears is a change too.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Fingerprint {
    exists: bool,
    len: u64,
    modified: SystemTime,
}

impl Default for Fingerprint {
    fn default() -> Fingerprint {
        Fingerprint {
            exists: false,
            len: 0,
            modified: SystemTime::UNIX_EPOCH,
        }
    }
}

fn fingerprint(path: &Path) -> Fingerprint {
    match fs::metadata(path) {
        Err(_) => Fingerprint::default(),
        Ok(meta) => Fingerprint {
            exists: true,
            len: meta.len(),
            modified: meta.modified().unwrap_or(SystemTime::UNIX_EPOCH),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_config::capture::CaptureSettings;
    use huddle_testkit::temp_home::TempHome;
    use std::{fs, path::PathBuf, thread, time::Duration};

    const KNOWN: [&str; 5] = ["zai", "kimi", "deepseek", "minimax", "qwen"];

    fn write_providers(dir: &PathBuf, text: &str) {
        fs::create_dir_all(dir).expect("mkdir");
        fs::write(dir.join("providers.toml"), text).expect("write");
        // A second write in the same mtime tick must still move the fingerprint.
        thread::sleep(Duration::from_millis(20));
    }

    #[test]
    fn the_first_tick_after_a_provider_appears_swaps() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        assert_eq!(watch.tick(), ReloadAction::Keep, "no file yet");
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
    }

    #[test]
    fn a_file_that_did_not_change_keeps_the_lanes() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        write_providers(&dir, "providers = [\"zai\"]\n");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        assert_eq!(
            watch.tick(),
            ReloadAction::Keep,
            "the baseline was taken at new"
        );
        assert_eq!(watch.tick(), ReloadAction::Keep);
    }

    #[test]
    fn enabling_a_second_provider_swaps_again() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
        write_providers(&dir, "providers = [\"zai\", \"kimi\"]\n");
        assert_eq!(
            watch.tick(),
            ReloadAction::Swap(vec!["zai".to_string(), "kimi".to_string()])
        );
    }

    #[test]
    fn s57_disabling_every_provider_swaps_to_no_lanes() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
        write_providers(&dir, "providers = []\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(Vec::new()));
    }

    #[test]
    fn s90_a_file_that_breaks_keeps_the_lanes_and_holds_its_fault() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
        write_providers(&dir, "providers = [\nFAKE-TOKEN-0000 = = 1\n");
        assert_eq!(watch.tick(), ReloadAction::Keep);
        assert_eq!(watch.tick(), ReloadAction::Keep);
        let fault = watch.fault().expect("the fault");
        assert_eq!(fault.file, "providers.toml");
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
        assert_eq!(watch.fault(), None);
    }

    #[test]
    fn s90_a_file_broken_before_the_watch_starts_holds_its_fault() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        write_providers(&dir, "providers = [");
        let watch = ProvidersWatch::new(dir, KNOWN.to_vec()).0;
        assert!(watch.fault().is_some());
    }

    #[test]
    fn s90_an_empty_or_missing_file_is_no_fault_and_drops_the_lanes() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        write_providers(&dir, "providers = [\"zai\"]\n");
        watch.tick();
        write_providers(&dir, "");
        assert_eq!(watch.tick(), ReloadAction::Swap(Vec::new()));
        assert_eq!(watch.fault(), None);
        write_providers(&dir, "providers = [\"zai\"]\n");
        watch.tick();
        fs::remove_file(providers_path(&dir)).expect("remove");
        assert_eq!(watch.tick(), ReloadAction::Swap(Vec::new()));
        assert_eq!(watch.fault(), None);
    }

    fn write_config(path: &PathBuf, text: &str) {
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, text).expect("write");
    }

    /// Takes the read bit away without touching mtime or length: only a tick that re-reads the
    /// file would notice, so an error or an empty answer after this proves the read ran.
    fn make_unreadable(path: &PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).expect("chmod");
    }

    fn make_readable_again(path: &PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o644)).expect("chmod back");
    }

    #[test]
    fn l14_an_unchanged_file_is_not_read_again() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
        let path = providers_path(&dir);
        make_unreadable(&path);
        assert_eq!(watch.tick(), ReloadAction::Keep);
        assert_eq!(watch.fault(), None, "the unchanged file was read again");
        make_readable_again(&path);
    }

    #[test]
    fn l14_a_changed_file_is_picked_up_on_the_next_tick() {
        let home = TempHome::new();
        let dir = home.root().join("router");
        let mut watch = ProvidersWatch::new(dir.clone(), KNOWN.to_vec()).0;
        write_providers(&dir, "providers = [\"zai\"]\n");
        assert_eq!(watch.tick(), ReloadAction::Swap(vec!["zai".to_string()]));
        write_providers(&dir, "providers = [\"zai\", \"kimi\"]\n");
        assert_eq!(
            watch.tick(),
            ReloadAction::Swap(vec!["zai".to_string(), "kimi".to_string()])
        );
    }

    #[test]
    fn l14_an_unchanged_hosts_file_is_not_read_again() {
        let home = TempHome::new();
        let path = home.root().join("cfg").join("config.toml");
        write_config(&path, "[dashboard]\nhosts = [\"hub.raouf.me\"]\n");
        let mut watch = ConfigWatch::new(path.clone());
        assert_eq!(watch.tick().hosts, vec!["hub.raouf.me".to_string()]);
        make_unreadable(&path);
        let skipped = watch.tick();
        assert_eq!(
            skipped.hosts,
            vec!["hub.raouf.me".to_string()],
            "the skip keeps the hosts of the last read"
        );
        assert_eq!(skipped.fault, None, "the unchanged file was read again");
        make_readable_again(&path);
    }

    #[test]
    fn the_hosts_watch_follows_the_file() {
        let home = TempHome::new();
        let path = home.root().join("cfg").join("config.toml");
        let mut watch = ConfigWatch::new(path.clone());
        assert_eq!(watch.tick(), ConfigRead::default(), "no file yet");
        write_config(&path, "[dashboard]\nhosts = [\"hub.raouf.me\"]\n");
        assert_eq!(watch.tick().hosts, vec!["hub.raouf.me".to_string()]);
        write_config(&path, "[dashboard]\nhosts = []\n");
        assert_eq!(watch.tick().hosts, Vec::<String>::new());
    }

    #[test]
    fn s92_a_host_that_is_not_a_bare_name_is_a_fault() {
        let home = TempHome::new();
        let path = home.root().join("cfg").join("config.toml");
        let mut watch = ConfigWatch::new(path.clone());
        write_config(&path, "[dashboard]\nhosts = [\"hub.raouf.me\"]\n");
        assert_eq!(watch.tick().hosts, vec!["hub.raouf.me".to_string()]);
        write_config(&path, "[dashboard]\nhosts = [\"secret marker\"]\n");
        let read = watch.tick();
        assert_eq!(
            read.hosts,
            vec!["hub.raouf.me".to_string()],
            "the last good hosts stay"
        );
        let fault = read.fault.expect("a fault");
        assert!(!fault.to_string().contains("secret marker"), "{fault}");
    }

    #[test]
    fn s89_a_file_that_breaks_keeps_the_last_good_hosts_and_capture() {
        let home = TempHome::new();
        let path = home.root().join("cfg").join("config.toml");
        let mut watch = ConfigWatch::new(path.clone());
        write_config(
            &path,
            "[dashboard]\nhosts = [\"hub.raouf.me\"]\n[capture]\nenabled = true\n",
        );
        let good = watch.tick();
        assert!(good.capture.enabled);
        write_config(&path, "[capture]\nenabled = true\nFAKE-TOKEN-0000 = = 1\n");
        let broken = watch.tick();
        assert_eq!(broken.hosts, good.hosts, "the host stays trusted");
        assert_eq!(broken.capture, good.capture, "capture stays as it was");
        let fault = broken.fault.expect("the fault");
        assert_eq!(fault.position.map(|p| p.line), Some(3));
        write_config(&path, "[capture]\nenabled = false\n");
        let fixed = watch.tick();
        assert_eq!(fixed.fault, None);
        assert!(!fixed.capture.enabled);
    }

    #[test]
    fn s89_a_file_broken_from_the_first_read_trusts_no_host_and_captures_nothing() {
        let home = TempHome::new();
        let path = home.root().join("cfg").join("config.toml");
        write_config(
            &path,
            "[dashboard]\nhosts = [\"hub.raouf.me\"]\n[capture]\nenabled = \"yes\"\n",
        );
        let mut watch = ConfigWatch::new(path.clone());
        let first = watch.tick();
        assert!(first.fault.is_some());
        assert!(first.hosts.is_empty());
        assert_eq!(first.capture, CaptureSettings::default());
    }

    #[test]
    fn x101_the_capture_watch_follows_the_file_and_skips_an_unchanged_one() {
        let home = TempHome::new();
        let path = home.root().join("cfg").join("config.toml");
        let mut watch = ConfigWatch::new(path.clone());
        assert_eq!(
            watch.tick().capture,
            CaptureSettings::default(),
            "no file yet"
        );
        write_config(&path, "[capture]\nenabled = true\nkeep_days = 3\n");
        let on = watch.tick().capture;
        assert!(on.enabled);
        assert_eq!(on.keep_days, 3);
        make_unreadable(&path);
        assert_eq!(
            watch.tick().capture,
            on,
            "an unchanged file is not read again"
        );
        make_readable_again(&path);
        write_config(&path, "[capture]\nenabled = false\n");
        assert!(!watch.tick().capture.enabled);
        write_config(&path, "[capture]\nenabled = true\n");
        assert!(watch.tick().capture.enabled);
    }

    #[test]
    fn x106_applying_capture_settings_moves_the_routers_flag_both_ways() {
        let state = CaptureState::default();
        state.apply(CaptureSettings {
            enabled: true,
            ..CaptureSettings::default()
        });
        let flag = Arc::new(AtomicBool::new(false));
        state.bind(Arc::clone(&flag));
        assert!(
            flag.load(Ordering::Relaxed),
            "binding takes the current answer"
        );
        state.apply(CaptureSettings::default());
        assert!(
            !flag.load(Ordering::Relaxed),
            "turning capture off needs no restart"
        );
        state.apply(CaptureSettings {
            enabled: true,
            ..CaptureSettings::default()
        });
        assert!(
            flag.load(Ordering::Relaxed),
            "turning capture on needs no restart"
        );
    }
}
