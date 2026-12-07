//! Accepting connections: HTTP/1.1 with a deadline on every request head,
//! closed gracefully on stop.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{Service, service_fn};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, watch};

/// Serves `app` until `stop` turns true, then has every connection close
/// after its current response, and resolves once all have closed.
///
/// A connection gets `head_timeout` for each request head, the idle time
/// before it included. HTTP/2 is not offered: telling it from HTTP/1.1 takes
/// a read that no deadline covers.
pub async fn serve(
    listener: TcpListener,
    app: Router,
    head_timeout: Duration,
    max_connections: usize,
    stop: watch::Receiver<bool>,
) {
    accept(
        listener,
        max_connections,
        stop,
        move |stream, peer, mut stop| {
            let app = app.clone();
            async move {
                let mark = move |extensions: &mut http::Extensions| {
                    extensions.insert(axum::extract::ConnectInfo(peer));
                };
                http1(stream, app, head_timeout, mark, stopped(&mut stop)).await;
            }
        },
    )
    .await;
}

/// Accepts on `listener` until `stop` turns true and runs `handle` for each
/// connection, at most `max_connections` at once; resolves once every
/// connection has closed.
pub(crate) async fn accept<H, F>(
    listener: TcpListener,
    max_connections: usize,
    mut stop: watch::Receiver<bool>,
    handle: H,
) where
    H: Fn(TcpStream, SocketAddr, watch::Receiver<bool>) -> F,
    F: Future<Output = ()> + Send + 'static,
{
    // Every connection holds a receiver; the sender sees them all go.
    let (open, open_marker) = watch::channel(());
    // At most `max_connections` served at once; the next is accepted when
    // one closes, so idle sockets cannot hold every descriptor.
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
                    accept_failed(error).await;
                    continue;
                }
            },
            () = stopped(&mut stop) => break,
        };
        keepalive(&stream);
        let connection = handle(stream, peer, stop.clone());
        let marker = open_marker.clone();
        tokio::spawn(async move {
            let _marker = marker;
            let _slot = slot;
            connection.await;
        });
    }
    drop(listener);
    drop(open_marker);
    open.closed().await;
}

/// Serves `app` on `io` as HTTP/1.1 until the connection closes, `mark`
/// adding to every request's extensions; once `close` resolves, the
/// connection closes after its current response.
pub(crate) async fn http1<I, M>(
    io: I,
    app: Router,
    head_timeout: Duration,
    mark: M,
    close: impl Future<Output = ()>,
) where
    I: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    M: Fn(&mut http::Extensions) + Clone + Send + Sync + 'static,
{
    let app = TowerToHyperService::new(app);
    let service = service_fn(move |mut request: http::Request<Incoming>| {
        mark(request.extensions_mut());
        app.call(request)
    });
    let connection = http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(head_timeout)
        .serve_connection(TokioIo::new(io), service);
    tokio::pin!(connection);
    tokio::select! {
        _ = connection.as_mut() => return,
        () = close => connection.as_mut().graceful_shutdown(),
    }
    let _ = connection.await;
}

/// Resolves once `stop` turns true.
pub(crate) async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// TCP keepalive on an accepted socket, so a peer that vanished without a
/// FIN (a host asleep, a dropped link) frees its slot within minutes instead
/// of holding it, its upstream connection and its snapshot for good.
#[cfg(target_os = "linux")]
fn keepalive(stream: &TcpStream) {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    let set = |level: libc::c_int, name: libc::c_int, value: libc::c_int| {
        // SAFETY: fd is an open socket owned by `stream`; the value is a
        // c_int with its size passed.
        unsafe {
            libc::setsockopt(
                fd,
                level,
                name,
                &value as *const libc::c_int as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        }
    };
    set(libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 60);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 10);
    set(libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 5);
}

#[cfg(not(target_os = "linux"))]
fn keepalive(_stream: &TcpStream) {}

/// A connection the peer abandoned is nothing to wait for; anything else,
/// running out of file descriptors among them, gets a pause before the next
/// accept.
async fn accept_failed(error: io::Error) {
    if matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    ) {
        return;
    }
    tracing::error!(%error, "accept error");
    tokio::time::sleep(Duration::from_secs(1)).await;
}
