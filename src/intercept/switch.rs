//! The kill switch: whether a `CONNECT` to an intercepted host is terminated
//! or tunnelled. Set by hand through a file in the CA directory, which every
//! `CONNECT` reads, or on its own for a host whose client refused the leaf.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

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
    tunnel_file: PathBuf,
    /// Hosts whose client refused the leaf, tunnelled until the router
    /// restarts.
    refused: Mutex<HashSet<String>>,
}

impl Switch {
    pub fn new(ca_dir: PathBuf) -> Self {
        Self {
            tunnel_file: ca_dir.join(TUNNEL_FILE),
            refused: Mutex::new(HashSet::new()),
        }
    }

    /// Whether `host` is terminated rather than tunnelled.
    pub fn intercepts(&self, host: &str) -> bool {
        !self.tunnel_file.exists() && !self.lock().contains(host)
    }

    /// Tunnels `host` from now on.
    pub fn refused(&self, host: &str) {
        self.lock().insert(host.to_owned());
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.refused
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}
