//! Remote terminal V2. A PTY lives independently of its single attached
//! reader. Input retries are ordered across network disconnects.
mod process;
mod ring;
mod stream;

use serde_json::{Value, json};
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
    live: HashMap<String, Arc<Terminal>>,
    exited: VecDeque<(Instant, usize, Arc<Terminal>)>,
}
pub struct Manager {
    pool: Mutex<Pool>,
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
    last: Option<(u64, u64)>,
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
    pub fn create(self: &Arc<Self>, cwd: &Path, size: PtySize) -> Result<Value> {
        let mut pool = self.pool.lock().map_err(|_| Error::Storage)?;
        if !pool.enabled {
            return Err(Error::Denied);
        }
        if pool.live.len() >= MAX_LIVE {
            return Err(Error::RateLimit(None));
        }
        if cwd.canonicalize().as_deref().ok() != Some(cwd) {
            return Err(Error::Input);
        }
        let (
            Pipes {
                process,
                mut reader,
                writer,
            },
            shell,
        ) = process::spawn(cwd, size)?;
        let id = Uuid::new_v4().to_string();
        let platform = match std::env::consts::OS {
            "macos" => "darwin",
            p => p,
        };
        let info = json!({"id":id,"status":"running","shell":shell,"cwd":cwd,"busy":false,"platform":platform,"cols":size.cols,
            "rows":size.rows,"createdAt":chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos,true)});
        let t = Arc::new(Terminal {
            id: id.clone(),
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
        pool.live.insert(id, t.clone());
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
        tokio::spawn(t.run(Arc::downgrade(self), read));
        Ok(info)
    }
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
        pool.exited.clear();
        for t in pool.live.values() {
            t.stop("daemon_shutdown", false)
        }
    }
    pub async fn shutdown(&self) {
        self.disable();
        let live = self
            .pool
            .lock()
            .unwrap()
            .live
            .values()
            .cloned()
            .collect::<Vec<_>>();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        for t in &live {
            if tokio::time::timeout_at(deadline, t.done.cancelled())
                .await
                .is_err()
            {
                t.stop("daemon_shutdown", true)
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
        if let (Some(n), Some((g, last))) = (seq, writer.last)
            && g == generation
        {
            if n == last {
                return Ok(());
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
                if let Some(n) = seq {
                    writer.last = Some((generation, n))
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
