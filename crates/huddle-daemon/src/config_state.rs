//! What the router knows about `config.toml` being broken. The daemon owns one and hands it to
//! the reload poll and the prunes; nothing is deleted while it holds a fault.

use std::sync::RwLock;

use huddle_config::fault::Fault;

/// How the router runs while the file is broken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The file was broken when the router started: Claude models only, no provider lane, no
    /// capture, no dashboard host.
    Reduced,
    /// The file broke while the router ran: it keeps the settings of its last good read.
    LastGood,
}

/// A fault and the mode it put the router in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub fault: Fault,
    pub mode: Mode,
}

impl Broken {
    /// The one log line for this fault: the file, the parser's position and what the router does
    /// meanwhile. Never a byte of the file.
    pub fn log_line(&self) -> String {
        let meanwhile = match self.mode {
            Mode::Reduced => "serving Claude models only, capturing nothing and deleting nothing",
            Mode::LastGood => "keeping the last good settings and deleting nothing",
        };
        format!(
            "huddle-router: {}: fix it; {meanwhile} until it parses",
            self.fault
        )
    }
}

/// What one read of the file changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Nothing worth a log line.
    Same,
    /// A new fault, or the same file broken at a new place.
    Broke(Broken),
    /// The file parses again after a fault. `left_reduced` is set when the router started on
    /// the broken file, so its provider lanes are still to be built.
    Fixed { left_reduced: bool },
}

/// The fault the last read of `config.toml` found, if any.
#[derive(Debug, Default)]
pub struct ConfigState {
    broken: RwLock<Option<Broken>>,
}

impl ConfigState {
    /// The state of a router whose first read found `fault`: reduced mode when it holds one.
    pub fn at_start(fault: Option<Fault>) -> ConfigState {
        ConfigState {
            broken: RwLock::new(fault.map(|fault| Broken {
                fault,
                mode: Mode::Reduced,
            })),
        }
    }

    /// The fault now, with its mode.
    pub fn broken(&self) -> Option<Broken> {
        self.broken
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Whether a prune may delete: only while the file parses.
    pub fn deletes_allowed(&self) -> bool {
        self.broken().is_none()
    }

    /// Whether the router runs in reduced mode now.
    pub fn reduced(&self) -> bool {
        self.broken()
            .is_some_and(|broken| broken.mode == Mode::Reduced)
    }

    /// Takes one read's answer. A router in reduced mode stays in it until the file parses; a
    /// router that was fine keeps its last good settings while the file is broken.
    pub fn apply(&self, fault: Option<Fault>) -> Change {
        // A poisoned lock still holds a whole value.
        let mut broken = self.broken.write().unwrap_or_else(|e| e.into_inner());
        match (broken.take(), fault) {
            (None, None) => Change::Same,
            (Some(was), None) => Change::Fixed {
                left_reduced: was.mode == Mode::Reduced,
            },
            (was, Some(fault)) => {
                let mode = was.as_ref().map_or(Mode::LastGood, |was| was.mode);
                let now = Broken { fault, mode };
                let change = if was.as_ref() == Some(&now) {
                    Change::Same
                } else {
                    Change::Broke(now.clone())
                };
                *broken = Some(now);
                change
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use huddle_config::fault::Position;

    fn fault(line: usize) -> Fault {
        Fault {
            file: "config.toml",
            position: Some(Position { line, column: 1 }),
        }
    }

    #[test]
    fn s89_a_start_on_a_broken_file_is_reduced_until_it_parses() {
        let state = ConfigState::at_start(Some(fault(3)));
        assert!(state.reduced());
        assert!(!state.deletes_allowed());
        assert_eq!(state.apply(Some(fault(3))), Change::Same);
        assert!(matches!(
            state.apply(Some(fault(4))),
            Change::Broke(Broken {
                mode: Mode::Reduced,
                ..
            })
        ));
        assert_eq!(state.apply(None), Change::Fixed { left_reduced: true });
        assert!(!state.reduced());
        assert!(state.deletes_allowed());
    }

    #[test]
    fn s89_a_break_while_running_keeps_the_last_good_settings() {
        let state = ConfigState::at_start(None);
        assert_eq!(state.apply(None), Change::Same);
        let Change::Broke(broken) = state.apply(Some(fault(2))) else {
            panic!("want a break");
        };
        assert_eq!(broken.mode, Mode::LastGood);
        assert!(!state.reduced());
        assert!(!state.deletes_allowed());
        assert_eq!(
            state.apply(None),
            Change::Fixed {
                left_reduced: false
            }
        );
    }

    #[test]
    fn s89_the_log_line_names_the_file_and_position_only() {
        let line = Broken {
            fault: fault(3),
            mode: Mode::Reduced,
        }
        .log_line();
        assert_eq!(
            line,
            "huddle-router: config.toml does not parse (line 3, column 1): fix it; serving Claude models only, capturing nothing and deleting nothing until it parses"
        );
    }
}
