//! Public mode's accept loop: `axum::serve` with what it lacks for a server on the internet.
//!
//! * **Idle connections.** A connection with no request under way must send a byte within
//!   `read_timeout` (a fresh connection included), else it is closed. Once bytes arrive,
//!   hyper's HTTP/1 header-read timeout bounds the whole request head (slowloris). A request
//!   is under way from when hyper hands it to the router until its response body is done, so
//!   long tool calls and event streams are never cut.
//! * **A connection cap** (`max_connections`): past it, new connections wait in the kernel's
//!   listen backlog instead of being accepted.
//! * **Shutdown.** At `closing` (the start of [`super::HttpServer::shutdown`]) a connection with
//!   nothing under way is closed at once, including one half way through sending its request
//!   head, so it cannot hold the graceful shutdown for the whole stage. Bodies are read by the
//!   routes, which race shutdown themselves.
//! * Each request carries its TCP peer ([`ConnectInfo`]) for the per-client limits.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use axum::body::{Body, Bytes, HttpBody};
use axum::extract::ConnectInfo;
use hyper::body::{Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::Semaphore;
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

/// What the public accept loop enforces ([`crate::mcp::auth::Limits`]).
#[derive(Debug, Clone, Copy)]
pub struct ConnLimits {
    pub read_timeout: Duration,
    pub max_connections: usize,
}

/// Requests under way on one connection, and the reader to wake when the last one ends (so the
/// idle clock starts then).
#[derive(Default)]
struct ConnState {
    active: AtomicUsize,
    reader: Mutex<Option<Waker>>,
}

/// One request under way; dropped when its response body is done (or abandoned).
struct Active(Arc<ConnState>);

impl Active {
    fn new(state: Arc<ConnState>) -> Self {
        state.active.fetch_add(1, Ordering::SeqCst);
        Self(state)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        if self.0.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            let waker = self
                .0
                .reader
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(w) = waker {
                w.wake();
            }
        }
    }
}

/// A response body that keeps its request counted as under way until it is done.
struct Tracked {
    inner: Body,
    _active: Active,
}

impl HttpBody for Tracked {
    type Data = Bytes;
    type Error = axum::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
        Pin::new(&mut self.inner).poll_frame(cx)
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// The connection's socket, closed when it sits idle (nothing under way, nothing arriving)
/// for `timeout`, or at shutdown when idle.
struct IdleIo<T> {
    inner: T,
    state: Arc<ConnState>,
    timeout: Duration,
    deadline: Pin<Box<tokio::time::Sleep>>,
    armed: bool,
    closing: Pin<Box<WaitForCancellationFutureOwned>>,
}

impl<T> IdleIo<T> {
    fn new(inner: T, state: Arc<ConnState>, timeout: Duration, closing: CancellationToken) -> Self {
        Self {
            inner,
            state,
            timeout,
            deadline: Box::pin(tokio::time::sleep(timeout)),
            armed: false,
            closing: Box::pin(closing.cancelled_owned()),
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for IdleIo<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(r) => {
                if buf.filled().len() > before {
                    this.armed = false;
                }
                Poll::Ready(r)
            }
            Poll::Pending => {
                if this.state.active.load(Ordering::SeqCst) > 0 {
                    // A request is under way: no idle clock, but be woken when it ends.
                    this.armed = false;
                    *this
                        .state
                        .reader
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(cx.waker().clone());
                    return Poll::Pending;
                }
                if this.closing.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::ConnectionAborted,
                        "shutting down",
                    )));
                }
                if !this.armed {
                    this.armed = true;
                    let at = tokio::time::Instant::now() + this.timeout;
                    this.deadline.as_mut().reset(at);
                }
                if this.deadline.as_mut().poll(cx).is_ready() {
                    return Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "idle connection",
                    )));
                }
                Poll::Pending
            }
        }
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for IdleIo<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Serves `app` on `listener` until `shutdown`, then lets connections finish their requests
/// (the caller bounds the wait).
pub async fn serve_public(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    limits: ConnLimits,
    closing: CancellationToken,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> io::Result<()> {
    use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
    use hyper_util::server::conn::auto::Builder;
    use hyper_util::server::graceful::GracefulShutdown;
    use hyper_util::service::TowerToHyperService;

    let graceful = GracefulShutdown::new();
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(limits.read_timeout);
    builder
        .http2()
        .timer(TokioTimer::new())
        .keep_alive_interval(Some(Duration::from_secs(30)));
    let slots = Arc::new(Semaphore::new(limits.max_connections.max(1)));
    tokio::pin!(shutdown);
    loop {
        let slot = tokio::select! {
            slot = slots.clone().acquire_owned() => match slot {
                Ok(s) => s,
                Err(_) => break,
            },
            _ = &mut shutdown => break,
        };
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(e) => {
                    // Out of file descriptors and the like: back off rather than spin.
                    tracing::warn!(error = %e, "accept failed");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let state = Arc::new(ConnState::default());
        let app = app.clone();
        let per_request = state.clone();
        let service = TowerToHyperService::new(tower::service_fn(
            move |req: axum::http::Request<hyper::body::Incoming>| {
                let mut req = req.map(Body::new);
                req.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
                let active = Active::new(per_request.clone());
                let app = app.clone();
                async move {
                    let res = tower::ServiceExt::oneshot(app, req).await?;
                    Ok::<_, std::convert::Infallible>(res.map(|inner| {
                        Body::new(Tracked {
                            inner,
                            _active: active,
                        })
                    }))
                }
            },
        ));
        let io = IdleIo::new(stream, state, limits.read_timeout, closing.clone());
        let conn = builder
            .serve_connection_with_upgrades(TokioIo::new(io), service)
            .into_owned();
        let conn = graceful.watch(conn);
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                tracing::trace!(error = %e, "connection ended");
            }
            drop(slot);
        });
    }
    drop(listener);
    graceful.shutdown().await;
    Ok(())
}
