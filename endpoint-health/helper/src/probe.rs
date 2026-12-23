//! The TCP prober. One probe is bounded by [`PROBE_BUDGET`], resolve included.

use crate::endpoints::reason;
use nodeterm_plugin_wire::ReasonId;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const DNS_TIMEOUT: Duration = Duration::from_secs(3);
pub const PROBE_BUDGET: Duration = Duration::from_secs(6);
/// A handshake (resolve plus connect) this slow or slower is degraded.
pub const SLOW: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeResult {
    Up { ms: u32 },
    Degraded { ms: u32 },
    Down(ReasonId),
}

pub trait Resolve {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>>;
}

/// Runs `inner` on a detached thread and waits at most [`DNS_TIMEOUT`]. A
/// timeout is an error; the stuck thread is left to finish on its own.
pub struct BoundedResolve<R>(pub Arc<R>);

impl<R: Resolve + Send + Sync + 'static> Resolve for BoundedResolve<R> {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        let (tx, rx) = mpsc::channel();
        let inner = Arc::clone(&self.0);
        let host = host.to_owned();
        std::thread::spawn(move || {
            let _ = tx.send(inner.resolve(&host, port));
        });
        match rx.recv_timeout(DNS_TIMEOUT) {
            Ok(r) => r,
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, "dns timed out")),
        }
    }
}

struct Os;

impl Resolve for Os {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        (host, port).to_socket_addrs().map(Iterator::collect)
    }
}

/// The production resolver: `ToSocketAddrs` on a thread waited at most 3 s.
pub struct SystemResolve(BoundedResolve<Os>);

impl SystemResolve {
    pub fn new() -> Self {
        SystemResolve(BoundedResolve(Arc::new(Os)))
    }
}

impl Default for SystemResolve {
    fn default() -> Self {
        Self::new()
    }
}

impl Resolve for SystemResolve {
    fn resolve(&self, host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
        self.0.resolve(host, port)
    }
}

fn ms(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// Probe `host:port`. Up under 500 ms, Degraded at 500 ms or more, Down with
/// `dns-failed`, `refused` or `timed-out` otherwise. Resolvers should return
/// within about [`DNS_TIMEOUT`] (see [`BoundedResolve`]); the connect phase
/// always stops at [`PROBE_BUDGET`] from the start.
pub fn probe(host: &str, port: u16, resolver: &dyn Resolve) -> ProbeResult {
    let start = Instant::now();
    let addrs = match resolver.resolve(host, port) {
        Ok(a) if !a.is_empty() => a,
        _ => return ProbeResult::Down(reason("dns-failed")),
    };
    let mut last = reason("timed-out");
    for addr in addrs {
        let left = PROBE_BUDGET.saturating_sub(start.elapsed());
        if left.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT.min(left)) {
            Ok(_) => {
                let took = start.elapsed();
                return if took >= SLOW {
                    ProbeResult::Degraded { ms: ms(took) }
                } else {
                    ProbeResult::Up { ms: ms(took) }
                };
            }
            Err(e) if e.kind() == io::ErrorKind::ConnectionRefused => last = reason("refused"),
            Err(_) => last = reason("timed-out"),
        }
    }
    ProbeResult::Down(last)
}

pub fn state_of(r: &ProbeResult) -> &'static str {
    match r {
        ProbeResult::Up { .. } => "up",
        ProbeResult::Degraded { .. } => "degraded",
        ProbeResult::Down(_) => "down",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    struct Fixed(Vec<SocketAddr>, Duration);
    impl Resolve for Fixed {
        fn resolve(&self, _: &str, _: u16) -> io::Result<Vec<SocketAddr>> {
            std::thread::sleep(self.1);
            Ok(self.0.clone())
        }
    }

    fn local() -> (TcpListener, SocketAddr) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        (l, a)
    }

    #[test]
    fn probe_up_against_local_listener() {
        let (_l, a) = local();
        let r = probe("x", a.port(), &Fixed(vec![a], Duration::ZERO));
        assert!(matches!(r, ProbeResult::Up { .. }), "{r:?}");
        assert_eq!(state_of(&r), "up");
    }

    #[test]
    fn probe_refused_is_down_refused() {
        let (l, a) = local();
        drop(l);
        let r = probe("x", a.port(), &Fixed(vec![a], Duration::ZERO));
        assert_eq!(r, ProbeResult::Down(reason("refused")));
        assert_eq!(state_of(&r), "down");
    }

    #[test]
    fn resolve_failure_and_empty_are_dns_failed() {
        struct Fail;
        impl Resolve for Fail {
            fn resolve(&self, _: &str, _: u16) -> io::Result<Vec<SocketAddr>> {
                Err(io::Error::other("nope"))
            }
        }
        let want = ProbeResult::Down(reason("dns-failed"));
        assert_eq!(probe("x", 1, &Fail), want);
        assert_eq!(probe("x", 1, &Fixed(vec![], Duration::ZERO)), want);
    }

    #[test]
    fn hanging_resolver_is_down_within_budget() {
        struct Hang;
        impl Resolve for Hang {
            fn resolve(&self, _: &str, _: u16) -> io::Result<Vec<SocketAddr>> {
                std::thread::sleep(Duration::from_secs(30));
                Ok(vec![])
            }
        }
        let t = Instant::now();
        let r = probe("x", 1, &BoundedResolve(Arc::new(Hang)));
        assert_eq!(r, ProbeResult::Down(reason("dns-failed")));
        assert!(t.elapsed() < Duration::from_secs(4), "{:?}", t.elapsed());
    }

    #[test]
    fn slow_handshake_is_degraded() {
        let (_l, a) = local();
        let r = probe("x", a.port(), &Fixed(vec![a], Duration::from_millis(600)));
        assert!(
            matches!(r, ProbeResult::Degraded { ms } if ms >= 600),
            "{r:?}"
        );
        assert_eq!(state_of(&r), "degraded");
    }

    #[test]
    fn system_resolve_resolves_localhost_ip() {
        let a = SystemResolve::new().resolve("127.0.0.1", 80).unwrap();
        assert_eq!(a, vec!["127.0.0.1:80".parse().unwrap()]);
    }
}
