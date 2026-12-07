//! Accepting `CONNECT`: an intercepted host is terminated with a leaf and
//! its requests served by the router's intercept routes; any other target,
//! and an intercepted host the switch turned off, is a byte tunnel. A
//! plain-HTTP request in absolute form is forwarded to its host unread.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ConnectInfo;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service, service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;

use super::ca::Authority;
use super::switch::Switch;
use super::{HOSTS, Intercepted, plain};
use crate::text::short;

/// Largest `CONNECT` head read.
const MAX_HEAD: usize = 8 * 1024;
/// How long a tunnel's far end may take to accept.
const TUNNEL_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a terminated connection checks the switch; once it is off, the
/// connection closes after the response in flight.
const SWITCH_POLL: Duration = Duration::from_secs(1);

/// What a connection needs besides its socket.
pub struct Context {
    pub authority: Authority,
    pub switch: Switch,
    /// Serves each request of a terminated connection.
    pub app: Router,
    /// Where an intercepted host's tunnel goes: `host:port` of its origin.
    pub tunnel_to: Box<dyn Fn(&'static str) -> String + Send + Sync>,
    pub head_timeout: Duration,
}

/// Serves `listener` until `stop` turns true, then has every connection
/// close: a terminated one after its current response, a tunnel at once.
/// Resolves once all have closed.
pub async fn serve(
    listener: TcpListener,
    context: Arc<Context>,
    max_connections: usize,
    mut stop: watch::Receiver<bool>,
) {
    let (open, open_marker) = watch::channel(());
    let slots = Arc::new(Semaphore::new(max_connections.max(1)));
    loop {
        let slot = tokio::select! {
            slot = slots.clone().acquire_owned() => slot.expect("the semaphore is never closed"),
            () = stopped(&mut stop) => break,
        };
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::warn!(%error, "intercept accept error");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            () = stopped(&mut stop) => break,
        };
        crate::server::keepalive(&stream);
        let context = context.clone();
        let stop = stop.clone();
        let marker = open_marker.clone();
        tokio::spawn(async move {
            let _marker = marker;
            let _slot = slot;
            connection(stream, peer, &context, stop).await;
        });
    }
    drop(listener);
    drop(open_marker);
    open.closed().await;
}

async fn connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    context: &Arc<Context>,
    stop: watch::Receiver<bool>,
) {
    let head = match tokio::time::timeout(context.head_timeout, read_head(&mut stream)).await {
        Ok(Ok(head)) => head,
        Ok(Err(error)) if error.kind() == std::io::ErrorKind::InvalidData => {
            let _ = stream
                .write_all(
                    b"HTTP/1.1 431 Request Header Fields Too Large\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                )
                .await;
            let _ = stream.shutdown().await;
            return;
        }
        _ => return,
    };
    let Some(target) = connect_target(&head) else {
        if let Some(forward) = plain::forward(&head) {
            return forward_plain(stream, forward, stop).await;
        }
        let _ = stream
            .write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nallow: CONNECT\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            )
            .await;
        return;
    };
    let host = target
        .strip_suffix(":443")
        .and_then(|host| HOSTS.iter().find(|known| **known == host).copied());
    match host {
        Some(host) if context.switch.intercepts(host) => {
            terminate(stream, peer, host, context, stop).await;
        }
        Some(host) => tunnel(stream, &(context.tunnel_to)(host), stop).await,
        None => tunnel(stream, target, stop).await,
    }
}

/// The request head, up to and including its blank line, read a byte at a
/// time so that nothing after it is consumed; `InvalidData` when it passes
/// [`MAX_HEAD`].
async fn read_head(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() == MAX_HEAD {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "head too large",
            ));
        }
        let mut byte = [0];
        if stream.read(&mut byte).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        head.push(byte[0]);
    }
    Ok(String::from_utf8_lossy(&head).into_owned())
}

/// `host:port` of a `CONNECT` request line.
fn connect_target(head: &str) -> Option<&str> {
    let mut words = head.lines().next()?.split(' ');
    match (words.next(), words.next(), words.next()) {
        (Some("CONNECT"), Some(target), Some(version)) if version.starts_with("HTTP/1.") => {
            target.rsplit_once(':')?.1.parse::<u16>().ok()?;
            Some(target)
        }
        _ => None,
    }
}

async fn tunnel(mut stream: TcpStream, target: &str, stop: watch::Receiver<bool>) {
    let Some(far) = dial(&mut stream, target).await else {
        return;
    };
    if stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    splice(stream, far, stop).await;
}

/// Sends `forward`'s head to its host, then copies both ways; what follows
/// the head, a body included, is not read.
async fn forward_plain(
    mut stream: TcpStream,
    forward: plain::Forward,
    stop: watch::Receiver<bool>,
) {
    let Some(mut far) = dial(&mut stream, &forward.target).await else {
        return;
    };
    if far.write_all(forward.head.as_bytes()).await.is_err() {
        return;
    }
    splice(stream, far, stop).await;
}

/// A connection to `target`, or `None` after answering the client 502 or 504.
async fn dial(stream: &mut TcpStream, target: &str) -> Option<TcpStream> {
    match tokio::time::timeout(TUNNEL_CONNECT_TIMEOUT, TcpStream::connect(target)).await {
        Ok(Ok(far)) => Some(far),
        Ok(Err(error)) => {
            tracing::debug!(target = %short(target), %error, "tunnel target refused");
            let _ = stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\n\r\n")
                .await;
            None
        }
        Err(_) => {
            let _ = stream
                .write_all(b"HTTP/1.1 504 Gateway Timeout\r\ncontent-length: 0\r\n\r\n")
                .await;
            None
        }
    }
}

/// Copies both ways until either side closes or `stop` turns true.
async fn splice(mut stream: TcpStream, mut far: TcpStream, mut stop: watch::Receiver<bool>) {
    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut stream, &mut far) => {}
        () = stopped(&mut stop) => {}
    }
}

async fn terminate(
    mut stream: TcpStream,
    peer: SocketAddr,
    host: &'static str,
    context: &Arc<Context>,
    mut stop: watch::Receiver<bool>,
) {
    let config = match context.authority.server_config(host) {
        Some(Ok(config)) => config,
        Some(Err(error)) => {
            tracing::error!(host, %error, "cannot issue a leaf; tunnelling the connection");
            return tunnel(stream, &(context.tunnel_to)(host), stop).await;
        }
        None => unreachable!("an intercepted host has a leaf"),
    };
    if stream
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    let accepted = tokio::time::timeout(
        context.head_timeout,
        TlsAcceptor::from(config).accept(stream),
    )
    .await;
    let tls = match accepted {
        Ok(Ok(tls)) => tls,
        Ok(Err(error)) => {
            if let Some(alert) = received_alert(&error) {
                context.switch.refused(host);
                tracing::warn!(
                    host,
                    alert,
                    "the client refused the intercept certificate; tunnelling this host until restart"
                );
            } else {
                tracing::debug!(host, %error, "intercept handshake failed");
            }
            return;
        }
        Err(_) => return,
    };
    let app = TowerToHyperService::new(context.app.clone());
    let service = service_fn(move |mut request: http::Request<Incoming>| {
        request.extensions_mut().insert(ConnectInfo(peer));
        request.extensions_mut().insert(Intercepted(host));
        app.call(request)
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(context.head_timeout)
        .serve_connection(TokioIo::new(tls), service);
    tokio::pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => return,
        () = stopped(&mut stop) => connection.as_mut().graceful_shutdown(),
        () = switched_off(&context.switch, host) => connection.as_mut().graceful_shutdown(),
    }
    let _ = connection.await;
}

/// Resolves once `host` is no longer intercepted, checked every
/// [`SWITCH_POLL`].
async fn switched_off(switch: &Switch, host: &str) {
    let mut poll = tokio::time::interval(SWITCH_POLL);
    while switch.intercepts(host) {
        poll.tick().await;
    }
}

/// Resolves once `stop` turns true.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// The alert a client sent to end the handshake, by name.
fn received_alert(error: &std::io::Error) -> Option<String> {
    match error.get_ref()?.downcast_ref::<rustls::Error>()? {
        rustls::Error::AlertReceived(alert) => Some(format!("{alert:?}")),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_connect_line_with_a_port_names_a_target() {
        assert_eq!(
            connect_target("CONNECT api.anthropic.com:443 HTTP/1.1\r\n\r\n"),
            Some("api.anthropic.com:443")
        );
        assert_eq!(
            connect_target("CONNECT [::1]:8080 HTTP/1.1\r\n\r\n"),
            Some("[::1]:8080")
        );
        for head in [
            "GET / HTTP/1.1\r\n\r\n",
            "CONNECT api.anthropic.com HTTP/1.1\r\n\r\n",
            "CONNECT a:443\r\n\r\n",
            "CONNECT a:99999 HTTP/1.1\r\n\r\n",
        ] {
            assert_eq!(connect_target(head), None, "{head:?}");
        }
    }
}
