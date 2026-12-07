//! What the intercepting listener saw since the router started, for the
//! console: connections by what became of them, requests by where they went,
//! the last answer of each model list, and the peers that connected.

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;

/// Peers kept, the most recently seen.
const PEERS: usize = 32;

#[derive(Default)]
pub struct Monitor {
    seen: Mutex<Seen>,
}

/// What became of a connection, once its head was read or refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Connection {
    Terminated(&'static str),
    Tunnelled,
    Plain,
    /// Its peer is outside `intercept.allow`.
    Refused,
    /// Neither `CONNECT` nor plain HTTP, or a head too large.
    Rejected,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Seen {
    pub connections: Connections,
    pub requests: Requests,
    /// The last answer of each model list, by `bootstrap` or `app_start`.
    pub lists: BTreeMap<&'static str, ListSeen>,
    /// Most recently seen first.
    pub peers: Vec<Peer>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Connections {
    pub terminated: BTreeMap<&'static str, u64>,
    pub tunnelled: u64,
    pub plain: u64,
    pub refused: u64,
    pub rejected: u64,
    /// Terminated connections whose TLS handshake did not complete.
    pub handshake_failed: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Requests {
    pub routed: u64,
    pub relayed: BTreeMap<&'static str, u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ListSeen {
    pub at: jiff::Timestamp,
    #[serde(flatten)]
    pub result: ListResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ListResult {
    /// The list gained `added` rows.
    Rewritten { added: usize },
    /// A 200 that gained no row, passed through: its shape was not the one
    /// expected, or it listed every row already.
    Unchanged,
    /// Not a 200, passed through.
    Status { status: u16 },
}

#[derive(Debug, Clone, Serialize)]
pub struct Peer {
    pub ip: IpAddr,
    pub last_seen: jiff::Timestamp,
    pub connections: u64,
    pub refused: u64,
}

impl Monitor {
    pub fn connection(&self, peer: IpAddr, connection: Connection) {
        let mut seen = self.lock();
        let counts = &mut seen.connections;
        match connection {
            Connection::Terminated(host) => *counts.terminated.entry(host).or_default() += 1,
            Connection::Tunnelled => counts.tunnelled += 1,
            Connection::Plain => counts.plain += 1,
            Connection::Refused => counts.refused += 1,
            Connection::Rejected => counts.rejected += 1,
        }
        let peer = peer.to_canonical();
        let now = jiff::Timestamp::now();
        let peers = &mut seen.peers;
        let at = match peers.iter().position(|known| known.ip == peer) {
            Some(at) => at,
            None => {
                if peers.len() == PEERS {
                    peers.pop();
                }
                peers.push(Peer {
                    ip: peer,
                    last_seen: now,
                    connections: 0,
                    refused: 0,
                });
                peers.len() - 1
            }
        };
        let mut entry = peers.remove(at);
        entry.last_seen = now;
        entry.connections += 1;
        if connection == Connection::Refused {
            entry.refused += 1;
        }
        peers.insert(0, entry);
    }

    pub fn handshake_failed(&self) {
        self.lock().connections.handshake_failed += 1;
    }

    pub fn routed(&self) {
        self.lock().requests.routed += 1;
    }

    pub fn relayed(&self, host: &'static str) {
        *self.lock().requests.relayed.entry(host).or_default() += 1;
    }

    pub fn list(&self, name: &'static str, result: ListResult) {
        self.lock().lists.insert(
            name,
            ListSeen {
                at: jiff::Timestamp::now(),
                result,
            },
        );
    }

    pub fn seen(&self) -> Seen {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Seen> {
        self.seen
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_are_kept_newest_first_and_the_oldest_goes_past_the_limit() {
        let monitor = Monitor::default();
        let ip = |n: u8| IpAddr::from([10, 0, 0, n]);
        for n in 0..PEERS as u8 {
            monitor.connection(ip(n), Connection::Tunnelled);
        }
        monitor.connection(ip(0), Connection::Refused);
        monitor.connection(ip(200), Connection::Plain);

        let seen = monitor.seen();
        assert_eq!(seen.peers.len(), PEERS);
        assert_eq!(seen.peers[0].ip, ip(200));
        assert_eq!(seen.peers[1].ip, ip(0));
        assert_eq!((seen.peers[1].connections, seen.peers[1].refused), (2, 1));
        assert!(
            !seen.peers.iter().any(|peer| peer.ip == ip(1)),
            "the oldest went"
        );
        assert_eq!(seen.connections.tunnelled, PEERS as u64);
    }

    #[test]
    fn a_mapped_ipv4_peer_is_its_ipv4_address() {
        let monitor = Monitor::default();
        monitor.connection("::ffff:192.168.1.5".parse().unwrap(), Connection::Plain);
        assert_eq!(monitor.seen().peers[0].ip, IpAddr::from([192, 168, 1, 5]));
    }
}
