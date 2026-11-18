//! huddle-router: telemetry.
//!
//! The three numbers that say what an upstream attempt cost the router: whether its socket was
//! pooled, how long the dial took, and how long the router held the request before the attempt
//! left. The live row and the log line carry them.

use crate::trace::{Conn, Trace};

/// How one request's first upstream attempt left: the connection kind, the dial time and the
/// router's own time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Telemetry {
    pub conn: Conn,
    /// DNS, connect and TLS time together; `None` for a reused socket.
    pub dial_ms: Option<u64>,
    /// Microseconds from the request's arrival to the first attempt leaving.
    pub router_us: Option<u64>,
}

impl Telemetry {
    /// The numbers an attempt's trace holds, with the router time the request recorded.
    pub fn of(trace: &Trace, router_us: Option<u64>) -> Telemetry {
        let dial_ms = match trace.conn {
            Conn::Reused => None,
            Conn::Fresh => Some(
                [trace.dns_ms, trace.connect_ms, trace.tls_ms]
                    .into_iter()
                    .flatten()
                    .sum(),
            ),
        };
        Telemetry {
            conn: trace.conn,
            dial_ms,
            router_us,
        }
    }

    /// The log suffix: `conn=reused dial_ms=- router_us=412`.
    pub fn line(&self) -> String {
        format!(
            "conn={} dial_ms={} router_us={}",
            self.conn.as_str(),
            number(self.dial_ms),
            number(self.router_us)
        )
    }

    /// ` router_us=412`, or nothing when the router time is unknown: the suffix of a failure
    /// line, whose trace already holds the connection kind and the dial times.
    pub fn router_suffix(&self) -> String {
        self.router_us
            .map_or_else(String::new, |us| format!(" router_us={us}"))
    }
}

fn number(value: Option<u64>) -> String {
    value.map_or_else(|| "-".to_owned(), |v| v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_dial_sums_its_finished_phases() {
        let trace = Trace {
            dns_ms: Some(3),
            connect_ms: Some(10),
            tls_ms: Some(20),
            ..Trace::default()
        };
        let telemetry = Telemetry::of(&trace, Some(412));
        assert_eq!(telemetry.dial_ms, Some(33));
        assert_eq!(telemetry.line(), "conn=fresh dial_ms=33 router_us=412");
    }

    #[test]
    fn a_reused_socket_has_no_dial_time() {
        let trace = Trace {
            conn: Conn::Reused,
            ..Trace::default()
        };
        let telemetry = Telemetry::of(&trace, None);
        assert_eq!(telemetry.line(), "conn=reused dial_ms=- router_us=-");
        assert_eq!(telemetry.router_suffix(), "");
    }
}
