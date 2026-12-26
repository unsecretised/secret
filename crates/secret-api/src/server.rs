//! Accepts connections. Like `axum::serve`, but nobody can keep one for long
//! without asking for something, nor take them all.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, watch};
use tower::ServiceExt;

/// How long a request may take to arrive, without its body, and how long a
/// connection may rest. Longer than the 90 seconds that Cloudflare's tunnel
/// keeps one, which could otherwise use one just as it closes.
const REST: Duration = Duration::from_secs(120);
/// The same for connections that never asked for anything.
const FIRST: Duration = Duration::from_secs(15);
const MAX_CONNECTIONS: usize = 8000;

/// Serves until `stop` is done, and then until all requests are, for a little
/// while.
pub async fn serve(listener: TcpListener, app: Router, stop: impl Future<Output = ()>) {
    let (stopping, _) = watch::channel(false);
    let room = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(stop);
    loop {
        let accept = async {
            let place = room.clone().acquire_owned().await;
            (place.expect("never closed"), listener.accept().await)
        };
        let (place, accepted) = tokio::select! {
            accepted = accept => accepted,
            _ = &mut stop => break,
        };
        let (socket, from) = match accepted {
            Ok(accepted) => accepted,
            Err(error) => {
                // Mostly the other side's doing. If there are too many open
                // files, it gets better with time.
                tracing::warn!(%error, "could not accept a connection");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let _ = socket.set_nodelay(true);
        let app = app.clone();
        let mut stopped = stopping.subscribe();
        tokio::spawn(async move {
            let _place = place;
            // Says nothing yet. `readable` leaves what arrives where it is.
            let first = tokio::time::timeout(FIRST, socket.readable()).await;
            if !matches!(first, Ok(Ok(()))) {
                return;
            }
            let answer = service_fn(move |request: Request<hyper::body::Incoming>| {
                let mut request = request.map(Body::new);
                request
                    .extensions_mut()
                    .insert(ConnectInfo::<SocketAddr>(from));
                let app = app.clone();
                async move { app.oneshot(request).await }
            });
            let mut http = http1::Builder::new();
            http.timer(TokioTimer::new()).header_read_timeout(REST);
            let connection = http.serve_connection(TokioIo::new(socket), answer);
            // A WebSocket leaves this, and goes on by itself.
            let mut connection = pin!(connection.with_upgrades());
            // Either fails when a client goes away, which is their right.
            let is_open = tokio::select! {
                _ = connection.as_mut() => false,
                _ = async { drop(stopped.wait_for(|s| *s).await) } => true,
            };
            if is_open {
                connection.as_mut().graceful_shutdown();
                let _: Result<(), hyper::Error> = connection.await;
            }
        });
    }
    drop(listener);
    stopping.send_replace(true);
    // Every connection holds a receiver until it ends.
    if tokio::time::timeout(Duration::from_secs(10), stopping.closed())
        .await
        .is_err()
    {
        tracing::warn!("some requests did not end in time");
    }
}

#[cfg(test)]
mod tests {
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    use super::*;

    #[tokio::test]
    async fn silent_connections_end_and_requests_are_finished() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let slow = async || {
            tokio::time::sleep(Duration::from_secs(1)).await;
            "done"
        };
        let who = async |ConnectInfo(from): ConnectInfo<SocketAddr>| from.ip().to_string();
        let app = Router::new()
            .route("/slow", get(slow))
            .route("/who", post(who));
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let server = tokio::spawn(serve(listener, app, async move {
            let _ = stopped.await;
        }));

        // Two requests over one connection.
        let mut stream = TcpStream::connect(address).await.unwrap();
        for _ in 0..2 {
            let ask = b"POST /who HTTP/1.1\r\nhost: x\r\ncontent-length: 0\r\n\r\n";
            stream.write_all(ask).await.unwrap();
            let mut answer = vec![0; 1000];
            let count = stream.read(&mut answer).await.unwrap();
            assert!(String::from_utf8_lossy(&answer[..count]).ends_with("127.0.0.1"));
        }
        let mut asking = TcpStream::connect(address).await.unwrap();
        let ask = b"GET /slow HTTP/1.1\r\nhost: x\r\n\r\n";
        asking.write_all(ask).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut silent = TcpStream::connect(address).await.unwrap();
        stop.send(()).unwrap();
        let mut answer = String::new();
        asking.read_to_string(&mut answer).await.unwrap();
        assert!(answer.ends_with("done"), "{answer}");
        // The one that rests is closed at once, not after its time.
        let closed = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut [0; 9])).await;
        assert_eq!(closed.unwrap().unwrap(), 0);
        let closed = tokio::time::timeout(Duration::from_secs(20), silent.read(&mut [0; 9])).await;
        assert!(closed.is_ok(), "a silent connection stays");
        server.await.unwrap();
    }
}
