//! The kill switch: whether a `CONNECT` to an intercepted host is terminated
//! or tunnelled. Set by hand through a file in the CA directory, which every
//! `CONNECT` reads, or on its own for a client that refused the leaf
//! (ADR-0028).

use std::collections::{BTreeSet, HashSet};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Serialize;

/// Present in the CA directory: every host is tunnelled.
pub const TUNNEL_FILE: &str = "tunnel";

/// Turns interception on (`true`) or off for every listener using `ca_dir`.
pub fn set(ca_dir: &Path, on: bool) -> std::io::Result<()> {
    let file = ca_dir.join(TUNNEL_FILE);
    match on {
        true => match std::fs::remove_file(&file) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            other => other,
        },
        false => {
            crate::private_fs::create_dir_private(ca_dir)?;
            std::fs::write(file, b"")
        }
    }
}

/// Whether interception is on in `ca_dir`.
pub fn is_on(ca_dir: &Path) -> bool {
    !ca_dir.join(TUNNEL_FILE).exists()
}

/// The switch one listener consults.
pub struct Switch {
    ca_dir: PathBuf,
    tunnel_file: PathBuf,
    clients: Mutex<Clients>,
}

/// One host as one address reaches it. Every program on a machine shares the
/// address, so this is the finest a client can be told apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
pub struct Client {
    pub host: &'static str,
    pub peer: IpAddr,
}

impl Client {
    fn new(host: &'static str, peer: IpAddr) -> Self {
        Self {
            host,
            peer: peer.to_canonical(),
        }
    }
}

/// What clients showed of the leaf since the router started. No client is in
/// both sets.
#[derive(Default)]
struct Clients {
    /// Sent a request inside a terminated connection.
    trusted: HashSet<Client>,
    /// Refused the leaf; tunnelled.
    refused: BTreeSet<Client>,
}

impl Switch {
    pub fn new(ca_dir: PathBuf) -> Self {
        Self {
            tunnel_file: ca_dir.join(TUNNEL_FILE),
            ca_dir,
            clients: Mutex::default(),
        }
    }

    /// Whether `host` is terminated rather than tunnelled for `peer`.
    pub fn intercepts(&self, host: &'static str, peer: IpAddr) -> bool {
        self.on() && !self.lock().refused.contains(&Client::new(host, peer))
    }

    /// A request from `peer` arrived inside a terminated connection to `host`,
    /// so a program there trusts the leaf. A completed handshake does not show
    /// that: some clients check the certificate only after it.
    pub fn trusted(&self, host: &'static str, peer: IpAddr) {
        let client = Client::new(host, peer);
        let mut clients = self.lock();
        clients.refused.remove(&client);
        clients.trusted.insert(client);
    }

    /// A program at `peer` refused the leaf for `host`. Tunnels the host for
    /// that address from now on and returns `true`, unless a program there is
    /// known to trust it.
    pub fn refused(&self, host: &'static str, peer: IpAddr) -> bool {
        let client = Client::new(host, peer);
        let mut clients = self.lock();
        if clients.trusted.contains(&client) {
            return false;
        }
        clients.refused.insert(client);
        true
    }

    /// Whether the file leaves interception on.
    pub fn on(&self) -> bool {
        !self.tunnel_file.exists()
    }

    /// [`set`] for this switch's directory.
    pub fn set(&self, on: bool) -> std::io::Result<()> {
        set(&self.ca_dir, on)
    }

    /// The clients tunnelled because they refused the leaf, sorted.
    pub fn refused_clients(&self) -> Vec<Client> {
        self.lock().refused.iter().cloned().collect()
    }

    /// Terminates the refused clients' connections again.
    pub fn clear_refused(&self) {
        self.lock().refused.clear();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Clients> {
        self.clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::intercept::{API_HOST, APP_HOST};

    fn switch() -> (tempfile::TempDir, Switch) {
        let dir = tempfile::tempdir().unwrap();
        let switch = Switch::new(dir.path().to_owned());
        (dir, switch)
    }

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 168, 1, last])
    }

    #[test]
    fn a_refusal_tunnels_that_host_for_that_client_only() {
        let (_dir, switch) = switch();
        assert!(switch.refused(API_HOST, ip(1)));
        assert!(!switch.intercepts(API_HOST, ip(1)));
        assert!(switch.intercepts(API_HOST, ip(2)), "another client");
        assert!(switch.intercepts(APP_HOST, ip(1)), "another host");
    }

    #[test]
    fn a_refusal_after_a_request_from_that_client_changes_nothing() {
        let (_dir, switch) = switch();
        switch.trusted(API_HOST, ip(1));
        assert!(!switch.refused(API_HOST, ip(1)));
        assert!(switch.intercepts(API_HOST, ip(1)));
        assert!(switch.refused(APP_HOST, ip(1)), "trusted for one host only");
    }

    #[test]
    fn a_request_on_a_connection_older_than_the_refusal_undoes_it() {
        let (_dir, switch) = switch();
        switch.refused(API_HOST, ip(1));
        switch.trusted(API_HOST, ip(1));
        assert!(switch.intercepts(API_HOST, ip(1)));
        assert!(switch.refused_clients().is_empty());
    }

    #[test]
    fn a_mapped_ipv4_client_is_its_ipv4_address() {
        let (_dir, switch) = switch();
        switch.refused(API_HOST, "::ffff:192.168.1.1".parse().unwrap());
        assert!(!switch.intercepts(API_HOST, ip(1)));
        assert!(switch.intercepts(API_HOST, ip(2)));
    }
}
