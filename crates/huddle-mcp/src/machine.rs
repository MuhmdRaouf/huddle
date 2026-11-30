//! What a tool reads from this machine: the history database, the provider setup and the
//! running router's state. A key is only ever tested for presence.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use huddle_catalog::models::models_for;
use huddle_catalog::providers::providers;
use huddle_config::env::Env;
use huddle_config::models_file::chosen;
use huddle_config::paths::Paths;
use huddle_config::providers_file::read_enabled;
use huddle_history::{History, ScanBudget};
use huddle_keystore::port::{Keystore, platform_default};
use serde_json::Value;

const STATE_PATH: &str = "/huddle-router/state";
const STATE_WITHIN: Duration = Duration::from_secs(2);
/// A state answer that waits for the providers' quota asks.
const QUOTA_WITHIN: Duration = Duration::from_secs(10);
const STATE_MAX_BYTES: usize = 8 * 1024 * 1024;

/// The state a server is started with: where the files are and which port the router uses.
#[derive(Clone)]
pub struct Machine {
    pub binary: PathBuf,
    pub paths: Paths,
    pub env: Env,
    pub port: u16,
    /// The scan threads this process's history reads share.
    pub scan: ScanBudget,
}

/// One provider as setup left it. Holds no key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSetup {
    pub id: &'static str,
    pub display: &'static str,
    /// The command prefix, such as `/huddle:zai:`.
    pub slash: &'static str,
    pub lane: bool,
    pub key_present: bool,
    /// The chosen models' Claude Code ids, or the newest built-in one when none is chosen.
    pub models: Vec<String>,
    /// The ids among them whose agent file exists.
    pub agents: Vec<String>,
}

impl Machine {
    /// The history database for reading, or none when there is no database yet.
    pub fn open_history(&self) -> Option<History> {
        let db = self.paths.state_dir.join("huddle.db");
        db.is_file()
            .then(|| History::open_read(&db, &self.scan).ok())
            .flatten()
    }

    /// The five providers: lane in `providers.toml`, whether a key exists, the chosen models and
    /// their agent files. An unreadable `models.toml` reads as no choice.
    pub fn provider_setups(&self) -> Vec<ProviderSetup> {
        self.provider_setups_in(platform_default(&self.paths).as_ref())
    }

    /// `provider_setups` against the given key store.
    fn provider_setups_in(&self, store: &dyn Keystore) -> Vec<ProviderSetup> {
        let known: Vec<&str> = providers().iter().map(|p| p.id).collect();
        let enabled = read_enabled(&self.paths.config_dir, &known).unwrap_or_default();
        let agents_dir = self.paths.claude_dir.join("agents");
        providers()
            .iter()
            .map(|provider| {
                let env_key = provider
                    .key_env
                    .iter()
                    .any(|name| self.env.get(name).is_some_and(|v| !v.trim().is_empty()));
                let picked = chosen(&self.paths.config_dir, provider.id).ok().flatten();
                let wanted = models_for(provider, picked.as_deref());
                let agents = wanted
                    .iter()
                    .filter(|m| agents_dir.join(format!("{}.md", m.id)).is_file())
                    .map(|m| m.id.clone())
                    .collect();
                let models = wanted.into_iter().map(|m| m.claude_id).collect();
                ProviderSetup {
                    id: provider.id,
                    display: provider.display,
                    slash: provider.slash,
                    lane: enabled.iter().any(|id| id == provider.id),
                    key_present: env_key || matches!(store.has(provider.id), Ok(true)),
                    models,
                    agents,
                }
            })
            .collect()
    }

    /// The router's dashboard state as JSON, or none when the router does not answer in time.
    pub fn router_state(&self) -> Option<Value> {
        self.state_at(STATE_PATH, STATE_WITHIN)
    }

    /// The state after the router refreshed its provider quotas: the ask counts as a viewer.
    pub fn router_state_with_quota(&self) -> Option<Value> {
        self.state_at(&format!("{STATE_PATH}?quota=refresh"), QUOTA_WITHIN)
    }

    fn state_at(&self, target: &str, within: Duration) -> Option<Value> {
        let address = SocketAddr::from(([127, 0, 0, 1], self.port));
        let mut stream = TcpStream::connect_timeout(&address, STATE_WITHIN).ok()?;
        stream.set_read_timeout(Some(within)).ok()?;
        stream.set_write_timeout(Some(within)).ok()?;
        let request = format!(
            "GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n",
            self.port
        );
        stream.write_all(request.as_bytes()).ok()?;
        let mut answer = Vec::new();
        stream
            .take(STATE_MAX_BYTES as u64)
            .read_to_end(&mut answer)
            .ok()?;
        let text = std::str::from_utf8(&answer).ok()?;
        let (head, body) = text.split_once("\r\n\r\n")?;
        head.starts_with("HTTP/1.1 200")
            .then(|| serde_json::from_str(body).ok())
            .flatten()
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    use super::*;

    /// An empty temp home, unique to this process and test, removed when the test ends.
    pub struct TempHome(PathBuf);

    impl TempHome {
        pub fn new(name: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let path = std::env::temp_dir().join(format!(
                "huddle-mcp-{name}-{}-{n}-{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl std::ops::Deref for TempHome {
        type Target = std::path::Path;

        fn deref(&self) -> &Self::Target {
            &self.0
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A machine whose folders all sit under `home`, with the router on `port`.
    pub fn machine(home: &std::path::Path, port: u16) -> Machine {
        let home_text = home.display().to_string();
        let env = Env::with(&[("HOME", home_text.as_str())]);
        Machine {
            binary: PathBuf::from("/bin/huddle"),
            paths: Paths::from_env(&env).unwrap(),
            env,
            port,
            scan: ScanBudget::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{TempHome, machine};
    use huddle_config::models_file::set_chosen;
    use huddle_keystore::port::{Keystore, KeystoreError, SecretString};

    fn kimi(home: &std::path::Path) -> super::ProviderSetup {
        machine(home, 1)
            .provider_setups()
            .into_iter()
            .find(|p| p.id == "kimi")
            .unwrap()
    }

    #[test]
    fn x233_the_providers_tool_lists_the_chosen_models() {
        let home = TempHome::new("x233-chosen");
        let m = machine(&home, 1);
        let ids = vec!["kimi-x9-made-up".to_string(), "kimi-k3".to_string()];
        set_chosen(&m.paths.config_dir, "kimi", &ids).unwrap();
        let agents = m.paths.claude_dir.join("agents");
        std::fs::create_dir_all(&agents).unwrap();
        std::fs::write(agents.join("kimi-x9-made-up.md"), "x").unwrap();
        let setup = kimi(&home);
        assert_eq!(setup.models, ids);
        assert_eq!(setup.agents, vec!["kimi-x9-made-up".to_string()]);
    }

    /// A store that holds a key for every provider and fails the test when a key is read.
    struct OnlyHas;

    impl Keystore for OnlyHas {
        fn get(&self, provider: &str) -> Result<Option<SecretString>, KeystoreError> {
            panic!("the key of {provider} was read");
        }
        fn has(&self, _provider: &str) -> Result<bool, KeystoreError> {
            Ok(true)
        }
        fn set(&self, _provider: &str, _key: &SecretString) -> Result<(), KeystoreError> {
            Ok(())
        }
        fn delete(&self, _provider: &str) -> Result<(), KeystoreError> {
            Ok(())
        }
    }

    #[test]
    fn s19_the_providers_tool_tests_a_key_for_presence_without_reading_it() {
        let home = TempHome::new("s19-has");
        let setups = machine(&home, 1).provider_setups_in(&OnlyHas);
        assert!(setups.iter().all(|setup| setup.key_present));
    }

    #[test]
    fn x233_no_choice_lists_the_newest() {
        let home = TempHome::new("x233-newest");
        let setup = kimi(&home);
        assert_eq!(setup.models, vec!["kimi-k3.1-pro".to_string()]);
        assert!(setup.agents.is_empty());
    }
}
