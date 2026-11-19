//! huddle-router: trace.
//!
//! Where an upstream attempt stood and how it got there: the phase it reached, the peer it
//! dialled, whether the socket was pooled, and the time each finished phase took. The log lines
//! that name a failure are built from it.

use std::net::SocketAddr;

/// The step of an upstream attempt a failure or an answer belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Dns,
    Connect,
    Tls,
    Send,
    /// The request body stopped moving: see `Side` for who went quiet.
    Upload,
    Headers,
    Body,
}

impl Phase {
    pub fn as_str(&self) -> &'static str {
        match self {
            Phase::Dns => "dns",
            Phase::Connect => "connect",
            Phase::Tls => "tls",
            Phase::Send => "send",
            Phase::Upload => "upload",
            Phase::Headers => "headers",
            Phase::Body => "body",
        }
    }

    /// What to check when an attempt ends in this phase.
    pub fn hint(&self) -> &'static str {
        match self {
            Phase::Dns => "check the DNS resolver or the VPN",
            Phase::Connect => "check the network, the firewall or the VPN",
            Phase::Tls => "check for a filtering proxy or an antivirus that rewrites TLS",
            Phase::Upload => "an upload stopped moving: check the client's link or the upstream",
            Phase::Send | Phase::Headers | Phase::Body => "Anthropic's side is not answering",
        }
    }
}

/// Which end of an upload went quiet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    /// The client stopped sending the body to the router.
    Client,
    /// The upstream stopped accepting the body from the router.
    Upstream,
}

impl Side {
    pub fn as_str(&self) -> &'static str {
        match self {
            Side::Client => "client",
            Side::Upstream => "upstream",
        }
    }
}

/// Whether an attempt ran on a pooled socket or a fresh dial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Conn {
    Fresh,
    Reused,
}

impl Conn {
    pub fn as_str(&self) -> &'static str {
        match self {
            Conn::Fresh => "fresh",
            Conn::Reused => "reused",
        }
    }
}

/// The address family of a dialled peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    V4,
    V6,
}

impl Family {
    pub fn of(address: SocketAddr) -> Family {
        match address {
            SocketAddr::V4(_) => Family::V4,
            SocketAddr::V6(_) => Family::V6,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Family::V4 => "v4",
            Family::V6 => "v6",
        }
    }
}

/// What a dial was for: the Anthropic API, or something else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Api,
    Other,
}

impl Target {
    pub fn as_str(&self) -> &'static str {
        match self {
            Target::Api => "api",
            Target::Other => "other",
        }
    }
}

/// One attempt's phase, peer and connection, with the milliseconds each finished dial phase took.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trace {
    pub phase: Phase,
    pub peer: Option<SocketAddr>,
    pub conn: Conn,
    pub dns_ms: Option<u64>,
    pub connect_ms: Option<u64>,
    pub tls_ms: Option<u64>,
    /// The end that went quiet when the attempt ended in `Phase::Upload`.
    pub stalled: Option<Side>,
    /// What the attempt dialled; the line names it, with the peer's address family, only when set.
    pub target: Option<Target>,
}

impl Default for Trace {
    /// An attempt that ended before anything was dialled.
    fn default() -> Trace {
        Trace {
            phase: Phase::Send,
            peer: None,
            conn: Conn::Fresh,
            dns_ms: None,
            connect_ms: None,
            tls_ms: None,
            stalled: None,
            target: None,
        }
    }
}

impl Trace {
    /// The same attempt, ended in `phase`.
    pub fn at(mut self, phase: Phase) -> Trace {
        self.phase = phase;
        self
    }

    /// The same attempt, ended in the upload phase because `side` stopped moving the body.
    pub fn stalled(mut self, side: Side) -> Trace {
        self.phase = Phase::Upload;
        self.stalled = Some(side);
        self
    }

    /// The same attempt, marked as a dial for `target`.
    pub fn toward(mut self, target: Target) -> Trace {
        self.target = Some(target);
        self
    }

    /// A body that broke after the head: nothing else is known.
    pub fn body() -> Trace {
        Trace::default().at(Phase::Body)
    }

    /// The log suffix: `phase=connect peer=1.2.3.4:443 conn=fresh dns_ms=4`.
    pub fn line(&self) -> String {
        self.render(true)
    }

    /// The log suffix with the peer's address left out; `family=` still names its family.
    pub fn line_hiding_peer(&self) -> String {
        self.render(false)
    }

    fn render(&self, show_peer: bool) -> String {
        let shown = self.peer.filter(|_| show_peer);
        let peer = shown.map_or_else(|| "-".to_owned(), |p| p.to_string());
        let mut out = format!(
            "phase={} peer={peer} conn={}",
            self.phase.as_str(),
            self.conn.as_str()
        );
        for (name, ms) in [
            ("dns_ms", self.dns_ms),
            ("connect_ms", self.connect_ms),
            ("tls_ms", self.tls_ms),
        ] {
            if let Some(ms) = ms {
                out.push_str(&format!(" {name}={ms}"));
            }
        }
        if let Some(side) = self.stalled {
            out.push_str(&format!(" stalled={}", side.as_str()));
        }
        if let Some(target) = self.target {
            let family = self.peer.map_or("-", |p| Family::of(p).as_str());
            out.push_str(&format!(" target={} family={family}", target.as_str()));
        }
        out
    }

    /// Where it failed, for the failing line: `at connect to 1.2.3.4:443`.
    pub fn place(&self) -> String {
        match self.peer {
            Some(peer) => format!("at {} to {peer}", self.phase.as_str()),
            None => format!("at {}", self.phase.as_str()),
        }
    }

    /// The peer and the connection kind, for the recovered line: `1.2.3.4:443 (fresh)`.
    pub fn route(&self) -> String {
        let peer = self.peer.map_or_else(|| "-".to_owned(), |p| p.to_string());
        format!("{peer} ({})", self.conn.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connect_failure_lists_only_the_finished_phases() {
        let trace = Trace {
            phase: Phase::Connect,
            peer: Some("160.79.104.10:443".parse().expect("addr")),
            conn: Conn::Fresh,
            dns_ms: Some(4),
            connect_ms: None,
            tls_ms: None,
            stalled: None,
            target: None,
        };
        assert_eq!(
            trace.line(),
            "phase=connect peer=160.79.104.10:443 conn=fresh dns_ms=4"
        );
        assert_eq!(trace.place(), "at connect to 160.79.104.10:443");
    }

    #[test]
    fn an_upload_stall_names_the_side() {
        let trace = Trace::default().stalled(Side::Client);
        assert_eq!(
            trace.line(),
            "phase=upload peer=- conn=fresh stalled=client"
        );
    }

    #[test]
    fn a_dial_names_its_target_and_the_peers_family() {
        let mut trace = Trace::default().at(Phase::Connect).toward(Target::Api);
        assert_eq!(
            trace.line(),
            "phase=connect peer=- conn=fresh target=api family=-"
        );
        trace.peer = Some("[2001:db8::1]:443".parse().expect("addr"));
        assert_eq!(
            trace.line(),
            "phase=connect peer=[2001:db8::1]:443 conn=fresh target=api family=v6"
        );
    }

    #[test]
    fn no_peer_reads_as_a_dash() {
        assert_eq!(Trace::default().line(), "phase=send peer=- conn=fresh");
        assert_eq!(Trace::body().place(), "at body");
    }
}
