//! Shell output is bounded independently on disk and in the database.
//! Stored paths are for display. All I/O is relative to the profile's
//! task-logs capability, with names derived from the authorized task.
use super::*;
use cap_std::fs::{Dir, OpenOptions};
use std::{
    io::{self, Write},
    path::PathBuf,
    sync::{Arc, Mutex},
};
const MAX_FILE: u64 = 16 << 20;
const MAX_DISK: u64 = 256 << 20;
const STREAMS: [&str; 2] = ["stdout", "stderr"];

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Resume {
    pub file: u64,
    pub stream: u64,
}
#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct LogInfo {
    pub stdout_path: String,
    pub stderr_path: String,
    pub log_start_offset: [u64; 2],
    pub log_resumes: [Option<Vec<Resume>>; 2],
    pub stdout_log_truncated: bool,
    pub stderr_log_truncated: bool,
    pub logs_expired: bool,
}
impl LogInfo {
    pub fn path(&self, stderr: bool) -> &str {
        if stderr {
            &self.stderr_path
        } else {
            &self.stdout_path
        }
    }
    pub fn truncated(&self, stderr: bool) -> bool {
        if stderr {
            self.stderr_log_truncated
        } else {
            self.stdout_log_truncated
        }
    }
}
pub struct TaskLogs {
    root: Dir,
    base: PathBuf,
    used: Mutex<u64>,
}
#[derive(Clone, Default)]
pub struct Capture(Arc<Mutex<LogInfo>>);
impl Capture {
    pub fn info(&self) -> LogInfo {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}
pub struct Writer {
    store: Arc<TaskLogs>,
    capture: Capture,
    file: cap_std::fs::File,
    index: usize,
    at: u64,
    written: u64,
}
impl Write for Writer {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut used = self.store.used.lock().unwrap_or_else(|e| e.into_inner());
        let size = (buf.len() as u64)
            .min(MAX_DISK.saturating_sub(*used))
            .min(MAX_FILE - self.written);
        let n = if size > 0 {
            self.file.write(&buf[..size as usize]).unwrap_or(0)
        } else {
            0
        };
        *used += n as u64;
        drop(used);
        let mut info = self.capture.0.lock().unwrap_or_else(|e| e.into_inner());
        if n < buf.len() {
            if self.index == 0 {
                info.stdout_log_truncated = true
            } else {
                info.stderr_log_truncated = true
            }
        }
        if n > 0 {
            let points = &mut info.log_resumes[self.index];
            let expected = points
                .as_ref()
                .and_then(|p| p.last())
                .map_or(self.written, |v| v.stream + (self.written - v.file));
            if expected != self.at {
                points.get_or_insert_with(Vec::new).push(Resume {
                    file: self.written,
                    stream: self.at,
                });
            }
        }
        self.written += n as u64;
        self.at += buf.len() as u64;
        // Disk limits and I/O errors must not block draining the child.
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
fn directory(root: &Dir, name: &str, create: bool) -> io::Result<Dir> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    if create && !root.exists(name) {
        let mut opts = cap_std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use cap_std::fs::DirBuilderExt;
            opts.mode(0o700);
        }
        if let Err(e) = root.create_dir_with(name, &opts)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(e);
        }
    }
    if !root.symlink_metadata(name)?.is_dir() {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    root.open_dir(name)
}
impl TaskLogs {
    pub(super) fn open(profile: &Path) -> io::Result<Self> {
        let dir = Dir::open_ambient_dir(profile, cap_std::ambient_authority())?;
        let root = directory(&dir, "task-logs", true)?;
        let mut used = 0u64;
        for item in root.entries()?.flatten() {
            if !item.file_type()?.is_dir() {
                continue;
            }
            for log in item.open_dir()?.entries()?.flatten() {
                if log.file_type()?.is_file() && log.file_name().to_string_lossy().ends_with(".log")
                {
                    used = used.saturating_add(log.metadata()?.len())
                }
            }
        }
        Ok(Self {
            root,
            base: profile.join("task-logs"),
            used: Mutex::new(used),
        })
    }
    pub fn start(self: &Arc<Self>, sid: &str, id: &str) -> io::Result<(Capture, [Writer; 2])> {
        let task = uuid::Uuid::parse_str(id).map_err(|_| io::ErrorKind::InvalidInput)?;
        let dir = directory(&self.root, sid, true)?;
        let names = STREAMS.map(|key| format!("{task}.{key}.log"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let stdout = dir.open_with(&names[0], &opts)?;
        let stderr = dir.open_with(&names[1], &opts).inspect_err(|_| {
            let _ = dir.remove_file(&names[0]);
        })?;
        let [stdout_path, stderr_path] =
            names.map(|n| self.base.join(sid).join(n).to_string_lossy().into_owned());
        let capture = Capture(Arc::new(Mutex::new(LogInfo {
            stdout_path,
            stderr_path,
            ..Default::default()
        })));
        let writer = |file, index| Writer {
            store: self.clone(),
            capture: capture.clone(),
            file,
            index,
            at: 0,
            written: 0,
        };
        Ok((capture.clone(), [writer(stdout, 0), writer(stderr, 1)]))
    }
    pub fn file(&self, sid: &str, id: &str, stderr: bool) -> io::Result<std::fs::File> {
        let task = uuid::Uuid::parse_str(id).map_err(|_| io::ErrorKind::InvalidInput)?;
        let dir = directory(&self.root, sid, false)?;
        let name = format!("{task}.{}.log", STREAMS[stderr as usize]);
        let meta = dir.symlink_metadata(&name)?;
        if !meta.is_file() || meta.len() > MAX_FILE {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let f = dir.open(name)?.into_std();
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if f.metadata()?.nlink() != 1 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        Ok(f)
    }
}
impl Store {
    pub fn task_logs(&self) -> Option<Arc<TaskLogs>> {
        self.logs.clone()
    }
}
impl TaskLogs {
    fn discard(&self, sid: &str, id: &str) -> io::Result<()> {
        let Ok(task) = uuid::Uuid::parse_str(id) else {
            return Ok(());
        };
        let dir = match directory(&self.root, sid, false) {
            Ok(d) => d,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        for key in STREAMS {
            let name = format!("{task}.{key}.log");
            match dir.symlink_metadata(&name) {
                Ok(m) if m.is_file() => {
                    dir.remove_file(&name)?;
                    let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
                    *used = used.saturating_sub(m.len());
                }
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => (),
            }
        }
        let _ = self.root.remove_dir(sid);
        Ok(())
    }
}
impl Store {
    /// Reclaim expired files first, then the oldest acknowledged outputs.
    /// Keep both streams' final ring buffers under disk pressure.
    pub fn prune_task_logs(&self) -> Result<()> {
        let Some(logs) = &self.logs else {
            return Ok(());
        };
        let mut db = self.conn.lock().map_err(|_| Error::Storage)?;
        let mut pending = db
            .prepare("SELECT sid,task FROM tuka_log_gc")
            .map_err(database)?;
        let removed = pending
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?;
        drop(pending);
        for (sid, id) in removed {
            if logs.discard(&sid, &id).is_ok() {
                db.execute(
                    "DELETE FROM tuka_log_gc WHERE sid=? AND task=?",
                    params![sid, id],
                )
                .map_err(database)?;
            }
        }
        let busy =
            || *logs.used.lock().unwrap_or_else(|e| e.into_inner()) > MAX_DISK - 2 * MAX_FILE;
        if !busy() {
            return Ok(());
        }
        let mut stmt=db.prepare("SELECT json_extract(a.owner,'$.Session'),a.id FROM tuka_async_tasks a JOIN tuka_task_links l ON l.task=a.id
            WHERE a.finished>0 AND json_extract(CAST(a.body AS TEXT),'$.tool')='shell'
            AND IFNULL(json_extract(CAST(a.body AS TEXT),'$.logsExpired'),0)=0
            AND IFNULL(json_extract(CAST(a.body AS TEXT),'$.stdoutPath'),'')!=''
            ORDER BY EXISTS(SELECT 1 FROM json_each(CAST(a.body AS TEXT),'$.Notices') n WHERE IFNULL(json_extract(n.value,'$.acked'),0)=0),
            a.finished,a.id").map_err(database)?;
        let done = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(database)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(database)?;
        drop(stmt);
        for (sid, id) in done {
            if !busy() {
                break;
            }
            let tx = db.transaction().map_err(database)?;
            tx.execute("UPDATE tuka_async_tasks SET body=CAST(json_set(CAST(body AS TEXT),'$.logsExpired',json('true'),'$.stdoutPath','','$.stderrPath','') AS BLOB) WHERE id=? AND finished>0",[&id]).map_err(database)?;
            tx.execute(
                "INSERT OR IGNORE INTO tuka_log_gc(sid,task) VALUES(?,?)",
                params![sid, id],
            )
            .map_err(database)?;
            tx.commit().map_err(database)?;
            if logs.discard(&sid, &id).is_ok() {
                db.execute(
                    "DELETE FROM tuka_log_gc WHERE sid=? AND task=?",
                    params![sid, id],
                )
                .map_err(database)?;
            }
        }
        Ok(())
    }
}
