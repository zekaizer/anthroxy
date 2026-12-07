//! HTTP ingress: authentication, model discovery and the proxy handler.

mod accept;
mod auth;
mod buffered;
mod error;
mod handlers;
mod ping;
pub mod relay;
pub(crate) mod request_id;
mod routes;
pub(crate) mod shutdown;
mod state;

use std::net::SocketAddr;

use axum::Router;
use tokio::net::TcpListener;

use crate::config::Config;

pub(crate) use accept::keepalive;
pub use auth::ClientToken;
pub use error::RouterError;
pub use request_id::RequestId;
pub use state::{
    AppState, Loaded, Loader, ReloadEvent, ReloadOutcome, ReloadReport, ReloadTrigger, Snapshot,
};

/// How often expired body-log entries are swept.
const PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

/// How long a stop waits, once past its grace period, for connections to
/// close and again for records to be written.
const AFTER_CUT: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum ServerBuildError {
    #[error(transparent)]
    Backend(#[from] crate::upstream::BackendBuildError),
    #[error(transparent)]
    Client(#[from] crate::upstream::ClientBuildError),
    #[error("server.token: {0}")]
    Token(#[from] crate::config::EnvSecretError),
    #[error("cannot open body log directory {dir}: {source}")]
    BodyLog {
        dir: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("cannot open statistics directory {dir}: {source}")]
    Stats {
        dir: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("intercept: {0}")]
    Intercept(#[from] crate::intercept::ca::CaError),
    #[error("cannot listen on {addr}: {source}")]
    Listen {
        addr: SocketAddr,
        #[source]
        source: std::io::Error,
    },
}

/// How long a connection may take to send a request head, idle time before
/// it included. hyper's own default, which `axum::serve` leaves inactive.
const HEAD_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Connections served at once; the next one waits for a slot, so a crowd of
/// idle sockets cannot use up the process's descriptors.
const MAX_CONNECTIONS: usize = 1024;

/// How long a request body may take to arrive whole once its head has.
pub(crate) const BODY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// A router bound to `server.listen`, ready to serve.
pub struct Server {
    listener: TcpListener,
    app: Router,
    state: AppState,
    /// The intercepting listener, its CA and the CA's directory.
    intercept: Option<(
        TcpListener,
        crate::intercept::ca::Authority,
        std::path::PathBuf,
    )>,
    head_timeout: std::time::Duration,
    max_connections: usize,
}

impl Server {
    /// Builds the first snapshot from `config` and binds `server.listen`.
    pub async fn bind(config: &Config) -> Result<Self, ServerBuildError> {
        let listen = config.server.listen;
        let state = AppState::new(Snapshot::from_config(config)?, listen);
        let bind = |addr: SocketAddr| async move {
            TcpListener::bind(addr)
                .await
                .map_err(|source| ServerBuildError::Listen { addr, source })
        };
        let intercept = match &config.intercept {
            Some(intercept) => {
                let authority = crate::intercept::ca::Authority::load(&intercept.ca_dir)?;
                Some((
                    bind(intercept.listen).await?,
                    authority,
                    intercept.ca_dir.clone(),
                ))
            }
            None => None,
        };
        let listener = bind(listen).await?;
        Ok(Self {
            listener,
            app: routes::build(state.clone()),
            state,
            intercept,
            head_timeout: HEAD_TIMEOUT,
            max_connections: MAX_CONNECTIONS,
        })
    }

    /// Replaces the 30 seconds a connection has to send each request head.
    pub fn with_head_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.head_timeout = timeout;
        self
    }

    /// Replaces the number of connections served at once.
    pub fn with_max_connections(mut self, limit: usize) -> Self {
        self.max_connections = limit;
        self
    }

    /// Replaces the time a request body has to arrive whole.
    pub fn with_body_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.state.body_timeout = timeout;
        self.app = routes::build(self.state.clone());
        self
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.listener
            .local_addr()
            .expect("bound listener has an address")
    }

    /// The address the intercepting listener is bound to, when there is one.
    pub fn intercept_addr(&self) -> Option<SocketAddr> {
        self.intercept.as_ref().map(|(listener, ..)| {
            listener
                .local_addr()
                .expect("bound listener has an address")
        })
    }

    /// Handle for reloading and for reading the current snapshot.
    pub fn state(&self) -> AppState {
        self.state.clone()
    }

    /// Serves until `shutdown` resolves, then gives in-flight requests up to
    /// `grace` to finish. Past it they are cut ([`AppState::cut_in_flight`]).
    /// Returns once connections closed and the records of every exchange
    /// were written, each wait bounded by `AFTER_CUT`. Body-log pruning runs
    /// alongside on whichever snapshot is current and stops with the server.
    pub async fn serve(
        self,
        shutdown: impl std::future::Future<Output = ()> + Send + 'static,
        grace: std::time::Duration,
    ) {
        let pruner = tokio::spawn(prune_loop(self.state.clone()));
        let (stopping, stopped) = tokio::sync::watch::channel(false);
        tokio::spawn(async move {
            shutdown.await;
            stopping.send_replace(true);
        });
        let until_stop = |mut stopped: tokio::sync::watch::Receiver<bool>| async move {
            let _ = stopped.wait_for(|stop| *stop).await;
        };
        let intercept = match self.intercept {
            Some((listener, authority, ca_dir)) => {
                let state = self.state.clone();
                let context = crate::intercept::listener::Context {
                    authority,
                    switch: crate::intercept::switch::Switch::new(ca_dir),
                    app: routes::build_intercept(self.state.clone()),
                    tunnel_to: Box::new(move |host| {
                        let origin = crate::intercept::origin(
                            state.snapshot().config.intercept.as_ref(),
                            host,
                        );
                        reqwest::Url::parse(&origin)
                            .ok()
                            .and_then(|url| {
                                Some(format!(
                                    "{}:{}",
                                    url.host_str()?,
                                    url.port_or_known_default()?
                                ))
                            })
                            .unwrap_or_else(|| format!("{host}:443"))
                    }),
                    head_timeout: self.head_timeout,
                };
                Some(crate::intercept::listener::serve(
                    listener,
                    std::sync::Arc::new(context),
                    self.max_connections,
                    stopped.clone(),
                ))
            }
            None => None,
        };
        let main = accept::serve(
            self.listener,
            self.app,
            self.head_timeout,
            self.max_connections,
            until_stop(stopped.clone()),
        );
        let drained = async move {
            match intercept {
                Some(intercept) => {
                    tokio::join!(main, intercept);
                }
                None => main.await,
            }
        };
        let deadline = async move {
            until_stop(stopped).await;
            tokio::time::sleep(grace).await;
        };
        tokio::pin!(drained);
        tokio::select! {
            () = &mut drained => {}
            () = deadline => {
                tracing::warn!(
                    in_flight = self.state.activity.in_flight().len(),
                    grace_ms = grace.as_millis() as u64,
                    "cutting requests still in flight"
                );
                self.state.cut_in_flight();
                if tokio::time::timeout(AFTER_CUT, drained).await.is_err() {
                    tracing::warn!("connections still open after the cut");
                }
            }
        }
        pruner.abort();
        if tokio::time::timeout(AFTER_CUT, crate::private_fs::settled())
            .await
            .is_err()
        {
            tracing::warn!("stopping before every record was written");
        }
    }
}

/// The sweeps walk directories synchronously, so they run on the blocking
/// pool rather than a worker thread.
async fn prune_loop(state: AppState) {
    loop {
        let snapshot = state.snapshot();
        let (body_log, stats) = (snapshot.body_log.clone(), snapshot.stats.clone());
        drop(snapshot);
        let _ = tokio::task::spawn_blocking(move || {
            let now = jiff::Timestamp::now();
            if let Some(log) = body_log {
                let removed = log.prune(now);
                if removed > 0 {
                    tracing::info!(removed, dir = %log.root().display(), "pruned body log entries");
                }
            }
            if let Some(stats) = stats {
                let removed = stats.prune(now);
                if removed > 0 {
                    tracing::info!(removed, dir = %stats.dir().display(), "pruned statistics files");
                }
            }
        })
        .await;
        tokio::time::sleep(PRUNE_INTERVAL).await;
    }
}
