//! huddle-router: dial.
//!
//! The shared TCP dial: DNS inside a deadline, then the resolved addresses raced the way RFC 8305
//! describes (IPv6 first, families alternating, the next attempt started after a short stagger or
//! at once when the earlier one fails), each attempt inside its own deadline.

use std::future::Future;
use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;

use tokio::net::{TcpStream, lookup_host};
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout};

pub const DNS_DEADLINE: Duration = Duration::from_secs(5);
pub const ATTEMPT_DEADLINE: Duration = Duration::from_secs(5);
/// The TLS handshake of one upstream dial, a pre-dial or a request, once the socket is open.
pub const TLS_DEADLINE: Duration = Duration::from_secs(5);
/// The wait for an upstream proxy's answer to CONNECT: twice a direct connect, since the proxy
/// dials the target itself.
pub const CONNECT_ANSWER_DEADLINE: Duration = Duration::from_secs(10);
pub const STAGGER: Duration = Duration::from_millis(250);

/// A boxed future, the return type of a resolver.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

/// Why a dial ended: the last attempt's error and the address that attempt dialled.
#[derive(Debug)]
pub struct DialFailure {
    pub error: io::Error,
    pub last: Option<SocketAddr>,
}

/// IPv6 first, then the families alternating; the order inside a family is kept.
pub fn interleave(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let (v6, v4): (Vec<_>, Vec<_>) = addrs.into_iter().partition(SocketAddr::is_ipv6);
    let mut v6 = v6.into_iter();
    let mut v4 = v4.into_iter();
    let mut out = Vec::new();
    loop {
        let (six, four) = (v6.next(), v4.next());
        if six.is_none() && four.is_none() {
            return out;
        }
        out.extend(six);
        out.extend(four);
    }
}

/// One finished attempt: the address it dialled and how it ended.
type Attempt = (SocketAddr, io::Result<TcpStream>);

/// Starts an attempt per address, the next after `stagger` without a connection or at once when
/// an earlier one fails; the first success wins and the rest are dropped. Each attempt ends at
/// `attempt`. When every attempt fails, the failure carries the last error.
pub async fn race<C, F>(
    addrs: Vec<SocketAddr>,
    stagger: Duration,
    attempt: Duration,
    connect: C,
) -> Result<(TcpStream, SocketAddr), DialFailure>
where
    C: Fn(SocketAddr) -> F,
    F: Future<Output = io::Result<TcpStream>> + Send + 'static,
{
    let mut remaining = addrs.into_iter();
    let mut running: JoinSet<Attempt> = JoinSet::new();
    let mut failure = DialFailure {
        error: io::Error::new(ErrorKind::NotFound, "the host has no address"),
        last: None,
    };
    let mut start = |running: &mut JoinSet<Attempt>, failure: &mut DialFailure| {
        let Some(addr) = remaining.next() else {
            return false;
        };
        // A failed attempt overwrites this with its own address; it stands only when an attempt
        // ends in a `JoinError`, which names no address.
        failure.last = Some(addr);
        let dialling = connect(addr);
        running.spawn(async move {
            let ended = match timeout(attempt, dialling).await {
                Ok(ended) => ended,
                Err(_) => Err(io::Error::new(
                    ErrorKind::TimedOut,
                    "the connect attempt timed out",
                )),
            };
            (addr, ended)
        });
        true
    };
    start(&mut running, &mut failure);
    while !running.is_empty() {
        let step = tokio::select! {
            joined = running.join_next() => Some(joined),
            () = sleep(stagger) => None,
        };
        match step {
            None => {
                start(&mut running, &mut failure);
            }
            Some(Some(Ok((addr, Ok(tcp))))) => return Ok((tcp, addr)),
            Some(Some(Ok((failed, Err(error))))) => {
                failure.error = error;
                failure.last = Some(failed);
                start(&mut running, &mut failure);
            }
            Some(Some(Err(joined))) => {
                failure.error = io::Error::other(joined);
                start(&mut running, &mut failure);
            }
            Some(None) => {}
        }
    }
    Err(failure)
}

/// The addresses of `host`, resolved inside `DNS_DEADLINE`.
pub async fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    match timeout(DNS_DEADLINE, lookup_host((host, port))).await {
        Ok(found) => Ok(found?.collect()),
        Err(_) => Err(io::Error::new(
            ErrorKind::TimedOut,
            "the DNS lookup timed out",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;
    use tokio::net::TcpListener;

    #[test]
    fn x166_the_connect_answer_deadline_is_ten_seconds() {
        assert_eq!(CONNECT_ANSWER_DEADLINE, Duration::from_secs(10));
    }

    /// A race that outlives a few seconds is a failure, never a hang.
    async fn bounded<T>(fut: impl Future<Output = T>) -> T {
        tokio::time::timeout(Duration::from_secs(3), fut)
            .await
            .expect("the race ended within 3 s")
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().expect("addr")
    }

    #[test]
    fn x4_interleave_puts_ipv6_first_and_alternates() {
        let out = interleave(vec![
            addr("1.1.1.1:80"),
            addr("2.2.2.2:80"),
            addr("[2001:db8::1]:80"),
            addr("[2001:db8::2]:80"),
            addr("[2001:db8::3]:80"),
        ]);
        assert_eq!(
            out,
            vec![
                addr("[2001:db8::1]:80"),
                addr("1.1.1.1:80"),
                addr("[2001:db8::2]:80"),
                addr("2.2.2.2:80"),
                addr("[2001:db8::3]:80"),
            ]
        );
        assert_eq!(
            interleave(vec![addr("1.1.1.1:80"), addr("2.2.2.2:80")]),
            vec![addr("1.1.1.1:80"), addr("2.2.2.2:80")]
        );
    }

    #[tokio::test]
    async fn x4_a_black_hole_first_address_loses_to_the_second_in_under_a_second() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let live = listener.local_addr().expect("addr");
        let hole = addr("192.0.2.1:80");
        let started = Instant::now();
        let (_tcp, peer) = bounded(race(
            vec![hole, live],
            Duration::from_millis(50),
            Duration::from_secs(5),
            move |a| async move {
                if a == hole {
                    std::future::pending::<()>().await;
                }
                TcpStream::connect(a).await
            },
        ))
        .await
        .expect("the second address connects");
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(peer, live);
    }

    #[tokio::test]
    async fn x4_an_attempt_that_never_connects_ends_at_its_deadline() {
        let started = Instant::now();
        let failure = bounded(race(
            vec![addr("192.0.2.1:80"), addr("192.0.2.2:80")],
            Duration::from_millis(20),
            Duration::from_millis(100),
            |_| async {
                std::future::pending::<()>().await;
                Err(io::Error::other("never"))
            },
        ))
        .await
        .expect_err("nothing connects");
        assert_eq!(failure.error.kind(), ErrorKind::TimedOut);
        assert_eq!(failure.last, Some(addr("192.0.2.2:80")));
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn x4_a_failed_first_address_starts_the_next_at_once() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let live = listener.local_addr().expect("addr");
        let dead = addr("192.0.2.1:80");
        let started = Instant::now();
        let (_tcp, peer) = bounded(race(
            vec![dead, live],
            Duration::from_secs(5),
            Duration::from_secs(5),
            move |a| async move {
                if a == dead {
                    return Err(io::Error::from(ErrorKind::ConnectionRefused));
                }
                TcpStream::connect(a).await
            },
        ))
        .await
        .expect("the second address connects");
        assert!(started.elapsed() < Duration::from_millis(500));
        assert_eq!(peer, live);
    }
}
