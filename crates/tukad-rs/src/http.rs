//! The plaintext Desktop and LAN listeners use HTTP/1. The paired relay
//! terminates TLS/HTTP2 separately, after authenticating the paired device.
use axum::Router;
use hyper::{
    rt::{Sleep, Timer},
    server::conn::http1,
};
use hyper_util::{rt::TokioIo, service::TowerToHyperService};
use std::{
    io,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, ReadBuf},
    net::{TcpListener, TcpStream, tcp::OwnedReadHalf},
    task::JoinSet,
    time::{sleep, timeout},
};
use tuka_runtime::CancellationToken;

const HEADER: Duration = Duration::from_secs(10);
const IDLE: Duration = Duration::from_secs(120);

// Hyper starts its single HTTP/1 header timer as soon as the preceding
// request finishes. A reused connection may idle for two minutes, then
// has ten seconds from the first byte to finish its headers. Neither
// limit applies to a running response stream or a request body.
#[derive(Clone)]
struct HeaderClock(Arc<Mutex<Deadline>>);
struct Deadline {
    idle: bool,
    stopping: bool,
    alarm: Pin<Box<tokio::time::Sleep>>,
}
impl Timer for HeaderClock {
    fn sleep(&self, d: Duration) -> Pin<Box<dyn Sleep>> {
        self.sleep_until(Instant::now() + d)
    }
    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Sleep>> {
        self.0.lock().unwrap().alarm.as_mut().reset(deadline.into());
        Box::pin(self.clone())
    }
    fn reset(&self, _: &mut Pin<Box<dyn Sleep>>, _: Instant) {
        let mut state = self.0.lock().unwrap();
        state.idle = true;
        state
            .alarm
            .as_mut()
            .reset(tokio::time::Instant::now() + IDLE);
    }
}
impl Sleep for HeaderClock {}
impl Future for HeaderClock {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.0.lock().unwrap();
        if state.stopping {
            Poll::Ready(())
        } else {
            state.alarm.as_mut().poll(cx)
        }
    }
}
struct Input(OwnedReadHalf, HeaderClock);
impl AsyncRead for Input {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let read = Pin::new(&mut self.0).poll_read(cx, buf);
        if buf.filled().len() > before {
            let mut state = self.1.0.lock().unwrap();
            if state.idle {
                state.idle = false;
                state
                    .alarm
                    .as_mut()
                    .reset(tokio::time::Instant::now() + HEADER);
            }
        }
        read
    }
}

async fn connection(socket: TcpStream, app: Router, stop: CancellationToken) {
    let _ = socket.set_nodelay(true);
    let clock = HeaderClock(Arc::new(Mutex::new(Deadline {
        idle: false,
        stopping: false,
        alarm: Box::pin(sleep(HEADER)),
    })));
    let (reader, writer) = socket.into_split();
    let io = TokioIo::new(tokio::io::join(Input(reader, clock.clone()), writer));
    let conn = http1::Builder::new()
        .timer(clock.clone())
        .header_read_timeout(HEADER)
        .max_buf_size(1 << 20)
        .serve_connection(io, TowerToHyperService::new(app));
    tokio::pin!(conn);
    tokio::select! {
        _=&mut conn=>(),
        _=stop.cancelled()=>{
            // No handler owns a partial header. Expire it immediately,
            // leaving the grace period for actual requests and PTY exits.
            clock.0.lock().unwrap().stopping=true;
            conn.as_mut().graceful_shutdown();
            let _=conn.await;
        }
    }
}

/// Drop the listener before draining. Keep ownership of connection tasks
/// until they finish, including incomplete requests that never enter Axum.
pub async fn serve(
    socket: TcpListener,
    app: Router,
    stop: CancellationToken,
    grace: Duration,
) -> io::Result<()> {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _=stop.cancelled()=>break,
            _=clients.join_next(),if !clients.is_empty()=>(),
            conn=socket.accept()=>match conn{
                Ok((stream,_))=>{clients.spawn(connection(stream,app.clone(),stop.clone()));}
                Err(e) if matches!(e.kind(),io::ErrorKind::ConnectionAborted|io::ErrorKind::Interrupted|io::ErrorKind::ConnectionReset)=>continue,
                Err(e) if e.raw_os_error().is_some()=>{
                    log::warn!("listener accept failed: {}",e.kind());
                    tokio::select!{_=stop.cancelled()=>break,_=sleep(Duration::from_secs(1))=>{}}
                }
                Err(e)=>return Err(e),
            }
        }
    }
    drop(socket);
    if timeout(grace, async {
        while clients.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        log::warn!(
            "closing {} stalled HTTP connections during shutdown",
            clients.len()
        );
        clients.shutdown().await;
    }
    Ok(())
}
