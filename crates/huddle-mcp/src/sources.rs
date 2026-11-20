use std::path::PathBuf;
use std::sync::Arc;

use huddle_history::History;
use serde_json::Value;

use crate::machine::{Machine, ProviderSetup};

/// Takes one permit of the process's history limit, waiting for it, and returns the permit: the
/// read it covers ends when the permit is dropped.
pub type HistoryPermit = Arc<dyn Fn() -> Box<dyn Send> + Send + Sync>;

/// Where a tool reads its data. Tools never touch the disk or the router themselves.
pub trait Sources: Send {
    /// Whether the router answered its health probe when these sources were picked.
    fn router_up(&self) -> bool;
    /// Waits for the right to run one history read, and returns it; the read ends when the
    /// returned value is dropped. Blocks the calling thread. Sources with no limit return at once.
    fn history_permit(&self) -> Box<dyn Send>;
    /// The path of the running binary.
    fn binary_path(&self) -> PathBuf;
    /// The request history, or none when there is no database.
    fn open_history(&self) -> Option<History>;
    /// The router's live state; none while the router is down.
    fn router_state(&self) -> Option<Value>;
    /// The router's live state after it refreshed the provider quotas; the plain state when
    /// the sources cannot ask.
    fn router_quota_state(&self) -> Option<Value> {
        self.router_state()
    }
    /// The five providers as setup left them.
    fn provider_setups(&self) -> Vec<ProviderSetup>;
    /// The folder that holds the router's log files.
    fn state_dir(&self) -> PathBuf;
}

/// Reads state files only. Used while the router is down.
pub struct DiskSources {
    pub machine: Machine,
}

impl Sources for DiskSources {
    fn router_up(&self) -> bool {
        false
    }

    fn history_permit(&self) -> Box<dyn Send> {
        // The stdio `huddle mcp` is its own process with no other history reader, so it holds no limit.
        Box::new(())
    }

    fn binary_path(&self) -> PathBuf {
        self.machine.binary.clone()
    }

    fn open_history(&self) -> Option<History> {
        self.machine.open_history()
    }

    fn router_state(&self) -> Option<Value> {
        None
    }

    fn provider_setups(&self) -> Vec<ProviderSetup> {
        self.machine.provider_setups()
    }

    fn state_dir(&self) -> PathBuf {
        self.machine.paths.state_dir.clone()
    }
}

/// Reads state files and asks the live router for what only it holds.
pub struct RouterSources {
    pub machine: Machine,
    /// The history limit this process shares with its other history readers; none for no limit.
    pub history_permit: Option<HistoryPermit>,
}

impl Sources for RouterSources {
    fn router_up(&self) -> bool {
        true
    }

    fn history_permit(&self) -> Box<dyn Send> {
        self.history_permit
            .as_ref()
            .map_or_else(|| Box::new(()) as Box<dyn Send>, |take| take())
    }

    fn binary_path(&self) -> PathBuf {
        self.machine.binary.clone()
    }

    fn open_history(&self) -> Option<History> {
        self.machine.open_history()
    }

    fn router_state(&self) -> Option<Value> {
        self.machine.router_state()
    }

    fn router_quota_state(&self) -> Option<Value> {
        self.machine.router_state_with_quota()
    }

    fn provider_setups(&self) -> Vec<ProviderSetup> {
        self.machine.provider_setups()
    }

    fn state_dir(&self) -> PathBuf {
        self.machine.paths.state_dir.clone()
    }
}

/// The router's sources while it answers, the disk's otherwise.
pub fn pick(router_answers: bool, machine: Machine) -> Box<dyn Sources> {
    if router_answers {
        Box::new(RouterSources {
            machine,
            history_permit: None,
        })
    } else {
        Box::new(DiskSources { machine })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machine::fixtures::machine;

    #[test]
    fn pick_follows_the_health_answer() {
        let home = std::env::temp_dir().join("huddle-mcp-pick-unused");
        assert!(pick(true, machine(&home, 1)).router_up());
        assert!(!pick(false, machine(&home, 1)).router_up());
    }
}
