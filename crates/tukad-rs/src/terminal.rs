//! Remote terminal V2. A PTY lives independently of its single attached
//! reader. Input retries are ordered across network disconnects.
mod process;
mod ring;
mod stream;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio_util::sync::CancellationToken;
use tuka_pty::{Pipes, Process, Size as PtySize};
use tuka_runtime::{Error, Result};
use uuid::Uuid;

pub const MAX_LIVE: usize = 16;
pub const MAX_INPUT: usize = 65548;
const ORPHAN: Duration = Duration::from_secs(90);
const DETACH: Duration = Duration::from_secs(1800);
const WRITE: Duration = Duration::from_secs(2);
const GRACE: Duration = Duration::from_millis(700);

#[derive(Default)]
struct Pool {
    enabled: bool,
    epoch: u64,
    starting: HashMap<String, CancellationToken>,
    live: HashMap<String, Arc<Terminal>>,
    exited: VecDeque<(Instant, usize, Arc<Terminal>)>,
}
pub struct Manager {
    pool: Mutex<Pool>,
}
// Counts against MAX_LIVE until atomically published or completely rolled back.
struct Opening {
    owner: Arc<Manager>,
    id: String,
    epoch: u64,
    published: bool,
}
impl Drop for Opening {
    fn drop(&mut self) {
        if self.published {
            return;
        }
        let done = self.owner.pool.lock().unwrap().starting.remove(&self.id);
        if let Some(done) = done {
            done.cancel();
        }
    }
}
struct State {
    process: Option<Process>,
    info: Value,
    output: ring::Ring,
    attached: Option<Uuid>,
    orphan: Option<Instant>,
    escalate: Option<Instant>,
    generation: u64,
    reason: Option<&'static str>,
    exit: Option<Value>,
}
struct Writer {
    pipe: Box<dyn Write + Send>,
    last: Option<(u64, u64, [u8; 32])>,
}
pub struct Terminal {
    id: String,
    state: Mutex<State>,
    writer: Arc<AsyncMutex<Writer>>,
    wake: watch::Sender<()>,
    done: CancellationToken,
}
#[derive(Debug, PartialEq, Eq)]
pub enum InputError {
    Closed,
    Generation,
    Sequence,
    Timeout,
    Size,
}

impl Manager {
    pub fn new(enabled: bool) -> Arc<Self> {
        Arc::new(Self {
            pool: Mutex::new(Pool {
                enabled,
                ..Default::default()
            }),
        })
    }
    pub fn enabled(&self) -> bool {
        self.pool.lock().unwrap().enabled
    }
    pub fn enable(&self) {
        self.pool.lock().unwrap().enabled = true;
    }
    pub fn list(&self) -> Vec<Value> {
        let mut list: Vec<_> = self
            .pool
            .lock()
            .unwrap()
            .live
            .values()
            .map(|t| t.info())
            .collect();
        list.sort_by(|a, b| a["createdAt"].as_str().cmp(&b["createdAt"].as_str()));
        list
    }
    pub fn get(&self, id: &str, allow_exit: bool) -> Option<Arc<Terminal>> {
        let mut pool = self.pool.lock().unwrap();
        pool.exited.retain(|(until, _, _)| *until > Instant::now());
        if let Some(t) = pool.live.get(id) {
            return Some(t.clone());
        }
        if allow_exit {
            return pool
                .exited
                .iter()
                .find(|(_, _, t)| t.id == id)
                .map(|v| v.2.clone());
        }
        None
    }
    fn reserve(self: &Arc<Self>) -> Result<Opening> {
        let mut pool = self.pool.lock().map_err(|_| Error::Storage)?;
        if !pool.enabled {
            return Err(Error::Denied);
        }
        if pool.live.len() + pool.starting.len() >= MAX_LIVE {
            return Err(Error::RateLimit(None));
        }
        let id = Uuid::new_v4().to_string();
        pool.starting.insert(id.clone(), CancellationToken::new());
        Ok(Opening {
            owner: self.clone(),
            id,
            epoch: pool.epoch,
            published: false,
        })
    }
    pub fn create(
        self: &Arc<Self>,
        cwd: &Path,
        size: PtySize,
        cancelled: CancellationToken,
    ) -> Result<Value> {
        let opening = self.reserve()?;
        if cwd.canonicalize().as_deref().ok() != Some(cwd) {
            return Err(Error::Input);
        }
        if cancelled.is_cancelled() || self.pool.lock().unwrap().epoch != opening.epoch {
            return Err(Error::Denied);
        }
        let (pipes, shell) = process::spawn(cwd, size)?;
        opening.publish(cwd, size, pipes, shell, cancelled)
    }
}
impl Opening {
    fn publish(
        mut self,
        cwd: &Path,
        size: PtySize,
        pipes: Pipes,
        shell: String,
        cancelled: CancellationToken,
    ) -> Result<Value> {
        let Pipes {
            process,
            mut reader,
            writer,
        } = pipes;
        let id = &self.id;
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            p => p,
        };
        let info = json!({"id":id,"status":"running","shell":shell,"cwd":cwd,"busy":false,"platform":platform,"cols":size.cols,
            "rows":size.rows,"createdAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos,true)});
        let t = Arc::new(Terminal {
            id: self.id.clone(),
            state: Mutex::new(State {
                process: Some(process),
                info: info.clone(),
                output: Default::default(),
                attached: None,
                orphan: Some(Instant::now() + ORPHAN),
                escalate: None,
                generation: 0,
                reason: None,
                exit: None,
            }),
            writer: Arc::new(AsyncMutex::new(Writer {
                pipe: writer,
                last: None,
            })),
            wake: watch::channel(()).0,
            done: CancellationToken::new(),
        });
        // Drain even rejected starts: closing ConPTY can wait for the reader.
        let dest = t.clone();
        let read = tokio::task::spawn_blocking(move || {
            let mut buf = [0u8; 32 << 10];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Err(e)
                        if matches!(
                            e.kind(),
                            std::io::ErrorKind::Interrupted | std::io::ErrorKind::WouldBlock
                        ) =>
                    {
                        continue;
                    }
                    Err(_) => break,
                    Ok(n) => {
                        dest.state.lock().unwrap().output.append(&buf[..n]);
                        dest.notify();
                    }
                }
            }
        });
        let mut pool = self.owner.pool.lock().unwrap();
        if pool.epoch != self.epoch || !pool.enabled || cancelled.is_cancelled() {
            drop(pool);
            t.stop("closed", true);
            tokio::spawn(async move {
                t.run(Weak::new(), read).await;
                drop(self);
            });
            return Err(Error::Denied);
        }
        pool.starting.remove(id);
        pool.live.insert(id.clone(), t.clone());
        self.published = true;
        drop(pool);
        tokio::spawn(t.run(Arc::downgrade(&self.owner), read));
        Ok(info)
    }
}
impl Manager {
    fn completed(self: &Arc<Self>, term: &Arc<Terminal>, reason: &str, cost: usize) {
        let mut pool = self.pool.lock().unwrap();
        pool.live.remove(&term.id);
        if pool.enabled && reason == "exited" {
            while pool.exited.len() >= MAX_LIVE
                || cost + pool.exited.iter().map(|x| x.1).sum::<usize>() > 32 << 20
            {
                pool.exited.pop_front();
            }
            pool.exited
                .push_back((Instant::now() + ORPHAN, cost, term.clone()));
            let owner = Arc::downgrade(self);
            tokio::spawn(async move {
                tokio::time::sleep(ORPHAN).await;
                if let Some(owner) = owner.upgrade() {
                    owner
                        .pool
                        .lock()
                        .unwrap()
                        .exited
                        .retain(|(until, _, _)| *until > Instant::now());
                }
            });
        }
    }
    pub fn disable(&self) {
        let mut pool = self.pool.lock().unwrap();
        pool.enabled = false;
        pool.epoch += 1;
        pool.exited.clear();
        for t in pool.live.values() {
            t.stop("daemon_shutdown", false)
        }
    }
    pub async fn shutdown(&self) {
        self.disable();
        let (live, pending) = {
            let pool = self.pool.lock().unwrap();
            (
                pool.live.values().cloned().collect::<Vec<_>>(),
                pool.starting.values().cloned().collect::<Vec<_>>(),
            )
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        for t in &live {
            if tokio::time::timeout_at(deadline, t.done.cancelled())
                .await
                .is_err()
            {
                t.stop("daemon_shutdown", true)
            }
        }
        for done in pending {
            if tokio::time::timeout_at(deadline, done.cancelled())
                .await
                .is_err()
            {
                break; // Late spawns still fail the epoch check and self-reap.
            }
        }
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        if let Ok(pool) = self.pool.get_mut() {
            for t in pool.live.values() {
                t.stop("daemon_shutdown", true);
            }
        }
    }
}
impl State {
    fn stop(&mut self, reason: &'static str, force: bool) {
        let Some(proc) = self.process.as_mut() else {
            return;
        };
        if self.reason.is_some() && !force {
            return;
        }
        self.reason.get_or_insert(reason);
        self.info["status"] = json!("closing");
        self.orphan = None;
        self.escalate = (!force).then(|| Instant::now() + GRACE);
        proc.terminate(force);
    }
}
impl Terminal {
    fn notify(&self) {
        self.wake.send_replace(());
    }
    pub fn info(&self) -> Value {
        self.state.lock().unwrap().info.clone()
    }
    pub fn resize(&self, size: PtySize) -> Result<()> {
        let mut s = self.state.lock().unwrap();
        if s.reason.is_some() {
            return Err(Error::Conflict);
        }
        s.process
            .as_ref()
            .ok_or(Error::Conflict)?
            .resize(size)
            .map_err(|_| Error::Conflict)?;
        s.info["cols"] = json!(size.cols);
        s.info["rows"] = json!(size.rows);
        Ok(())
    }
    fn stop(&self, reason: &'static str, force: bool) {
        self.state.lock().unwrap().stop(reason, force);
        self.notify()
    }
    pub fn close(&self, force: bool) {
        self.stop("closed", force)
    }
    async fn run(self: Arc<Self>, owner: Weak<Manager>, reader: tokio::task::JoinHandle<()>) {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut check = Instant::now();
        let (status, reason, process) = loop {
            tick.tick().await;
            let now = Instant::now();
            let mut s = self.state.lock().unwrap();
            if s.orphan.is_some_and(|deadline| deadline <= now) {
                s.stop("closed", false);
                self.notify()
            }
            if s.escalate.is_some_and(|deadline| deadline <= now) {
                s.stop("closed", true)
            }
            if let Some(code) = s.process.as_mut().unwrap().poll().unwrap_or(Some(1)) {
                let reason = *s.reason.get_or_insert("exited");
                break (code, reason, s.process.take().unwrap());
            }
            if now >= check && s.reason.is_none() {
                check = now + Duration::from_millis(250);
                let busy = s.process.as_ref().unwrap().has_foreground_job();
                if s.info["busy"] != busy {
                    s.info["busy"] = json!(busy);
                    self.notify()
                }
            }
        };
        // ConPTY may synchronously flush on close. Keep the reader running
        // and do not hold the state mutex while it drains.
        let _ = tokio::task::spawn_blocking(move || drop(process)).await;
        let _ = reader.await;
        let cost = {
            let mut s = self.state.lock().unwrap();
            s.info["status"] = json!("exited");
            s.info["busy"] = json!(false);
            s.exit = Some(json!({"exitCode":status,"reason":reason}));
            s.output.cost()
        };
        self.notify();
        if let Some(owner) = owner.upgrade() {
            owner.completed(&self, reason, cost)
        }
        self.done.cancel();
    }
    pub async fn input(
        self: &Arc<Self>,
        data: Vec<u8>,
        seq: Option<u64>,
        generation: u64,
    ) -> std::result::Result<(), InputError> {
        if data.len() > MAX_INPUT {
            return Err(InputError::Size);
        }
        let deadline = tokio::time::Instant::now() + WRITE;
        let mut writer = tokio::time::timeout_at(deadline, self.writer.clone().lock_owned())
            .await
            .map_err(|_| InputError::Timeout)?;
        {
            let s = self.state.lock().unwrap();
            if s.reason.is_some() {
                return Err(InputError::Closed);
            }
            if generation != s.generation {
                return Err(InputError::Generation);
            }
        }
        let stamp = seq.map(|n| (generation, n, <[u8; 32]>::from(Sha256::digest(&data))));
        if let (Some(n), Some((g, last, _))) = (seq, writer.last)
            && g == generation
        {
            if n == last {
                return if stamp == writer.last {
                    Ok(())
                } else {
                    Err(InputError::Sequence)
                };
            }
            if last.checked_add(1) != Some(n) {
                return Err(InputError::Sequence);
            }
        }
        // Once admitted, the write owns its deadline even if HTTP disconnects.
        // A partial write cannot be retried: close the terminal instead.
        let t = self.clone();
        tokio::spawn(async move {
            let terminal = t.clone();
            let task = tokio::task::spawn_blocking(move || {
                if let Err(e) = writer.pipe.write_all(&data) {
                    // Do not release the sequence lock while a retry could still
                    // append a second copy of an already written prefix.
                    terminal.close(true);
                    return Err(e);
                }
                if stamp.is_some() {
                    writer.last = stamp
                }
                Ok::<_, std::io::Error>(())
            });
            match tokio::time::timeout_at(deadline, task).await {
                Ok(Ok(Ok(()))) => Ok(()),
                Ok(_) => {
                    t.close(true);
                    Err(InputError::Closed)
                }
                Err(_) => {
                    t.close(true);
                    Err(InputError::Timeout)
                }
            }
        })
        .await
        .map_err(|_| InputError::Closed)?
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    const SIZE: PtySize = PtySize {
        cols: 80,
        rows: 24,
        pixel_width: 0,
        pixel_height: 0,
    };

    fn start(slot: Opening, cancel: CancellationToken) -> Result<Value> {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let pipes = Process::spawn(&dir, Path::new("/bin/cat"), &[], SIZE).unwrap();
        slot.publish(&dir, SIZE, pipes, "cat".into(), cancel)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn terminal_openings_overlap_and_reap_stale_starts() {
        let manager = Manager::new(true);
        let (ready, wait) = tokio::sync::oneshot::channel();
        let (resume, paused) = tokio::sync::oneshot::channel();
        let m = manager.clone();
        let slow = tokio::task::spawn_blocking(move || {
            let slot = m.reserve().unwrap();
            let dir = std::env::temp_dir().canonicalize().unwrap();
            let pipes = Process::spawn(&dir, Path::new("/bin/cat"), &[], SIZE).unwrap();
            ready.send(slot.id.clone()).unwrap();
            paused.blocking_recv().unwrap();
            slot.publish(&dir, SIZE, pipes, "cat".into(), CancellationToken::new())
        });
        let slow_id = wait.await.unwrap();
        let m = manager.clone();
        let fast = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::task::spawn_blocking(move || {
                start(m.reserve().unwrap(), CancellationToken::new()).unwrap()
            }),
        )
        .await
        .unwrap()
        .unwrap();
        let id = fast["id"].as_str().unwrap();
        assert_ne!(slow_id, id);
        assert_eq!(manager.list().len(), 1);
        let t = manager.get(id, false).unwrap();
        t.resize(SIZE).unwrap();
        let slots: Vec<_> = (2..MAX_LIVE).map(|_| manager.reserve().unwrap()).collect();
        assert!(matches!(manager.reserve(), Err(Error::RateLimit(_))));
        drop(slots);
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(matches!(
            start(manager.reserve().unwrap(), cancel),
            Err(Error::Denied)
        ));
        manager.disable();
        manager.enable();
        resume.send(()).unwrap();
        assert!(matches!(slow.await.unwrap(), Err(Error::Denied)));
        assert!(manager.get(&slow_id, true).is_none());
        manager.shutdown().await;
        assert!(manager.pool.lock().unwrap().starting.is_empty());
        assert!(manager.list().is_empty());
        assert!(t.done.is_cancelled());
    }

    #[tokio::test]
    async fn terminal_shutdown_waits_for_unpublished_openings() {
        let m = Manager::new(true);
        assert!(matches!(
            m.create(Path::new(""), SIZE, CancellationToken::new()),
            Err(Error::Input)
        ));
        assert!(m.pool.lock().unwrap().starting.is_empty());
        let slot = m.reserve().unwrap();
        let shutdown = m.shutdown();
        tokio::pin!(shutdown);
        assert!(futures_util::poll!(&mut shutdown).is_pending());
        assert!(!m.enabled());
        assert!(matches!(m.reserve(), Err(Error::Denied)));
        drop(slot);
        tokio::time::timeout(Duration::from_secs(1), shutdown)
            .await
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn terminal_input_retries_match_exact_bytes() {
        let m = Manager::new(true);
        let info = start(m.reserve().unwrap(), CancellationToken::new()).unwrap();
        let t = m.get(info["id"].as_str().unwrap(), false).unwrap();
        let mut stream = t.attach(0).unwrap();
        let send = |data: &str, n| t.input(data.as_bytes().to_vec(), n, 0);
        send("first\n", Some(7)).await.unwrap();
        send("first\n", Some(7)).await.unwrap();
        assert_eq!(send("other\n", Some(7)).await, Err(InputError::Sequence));
        assert_eq!(send("gap\n", Some(9)).await, Err(InputError::Sequence));
        send("legacy\n", None).await.unwrap();
        send("last\n", Some(8)).await.unwrap();
        let text = tokio::time::timeout(Duration::from_secs(3), async {
            let mut out = Vec::new();
            loop {
                let frame = stream.next().await.unwrap();
                if frame.0 == 1 {
                    out.extend(frame.2);
                }
                // PTY line discipline echoes each line once and cat repeats it.
                let text = String::from_utf8_lossy(&out);
                if text.matches("last").count() == 2 {
                    break text.into_owned();
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(text.matches("first").count(), 2);
        assert_eq!(text.matches("legacy").count(), 2);
        assert!(!text.contains("other"));
        t.state.lock().unwrap().generation = 1;
        assert_eq!(send("old", Some(9)).await, Err(InputError::Generation));
        t.input(b"new\n".to_vec(), Some(19), 1).await.unwrap();
        m.shutdown().await;
    }
}
