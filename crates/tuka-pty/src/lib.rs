//! Platform PTY driver for the desktop's local terminal and the daemon's remote terminal.
pub mod shell;
#[derive(Clone, Copy, Debug)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
    pub pixel_width: u16,
    pub pixel_height: u16,
}
use anyhow::{Result, ensure};
use std::{
    io::{Read, Write},
    path::Path,
};
#[cfg(windows)]
mod windows;
#[cfg(unix)]
pub use unix::Process;
#[cfg(windows)]
pub use windows::{Process, check_runtime};
pub struct Pipes {
    pub process: Process,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
}

#[cfg(unix)]
mod unix {
    use super::*;
    use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
    fn size(s: Size) -> PtySize {
        PtySize {
            rows: s.rows,
            cols: s.cols,
            pixel_width: s.pixel_width,
            pixel_height: s.pixel_height,
        }
    }
    use std::{
        fs::File,
        io,
        os::fd::{AsRawFd, BorrowedFd},
        sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        },
    };
    // Duplicated descriptors share O_NONBLOCK. Unlike portable-pty's UnixMasterWriter,
    // dropping this writer cannot inject a newline and execute an unfinished command.
    struct Stream(File, Arc<AtomicBool>);
    impl Stream {
        fn ready(&self, events: i16) -> io::Result<bool> {
            let mut p = libc::pollfd {
                fd: self.0.as_raw_fd(),
                events,
                revents: 0,
            };
            loop {
                let stopped = self.1.load(Ordering::Acquire);
                if stopped && events == libc::POLLOUT {
                    return Ok(false);
                }
                let n = unsafe { libc::poll(&mut p, 1, if stopped { 0 } else { 100 }) };
                if n < 0 {
                    return Err(io::Error::last_os_error());
                }
                if n > 0 {
                    return Ok(true);
                }
                if stopped {
                    return Ok(false);
                }
            }
        }
    }
    impl Read for Stream {
        fn read(&mut self, b: &mut [u8]) -> io::Result<usize> {
            if self.ready(libc::POLLIN)? {
                self.0.read(b)
            } else {
                Ok(0)
            }
        }
    }
    impl Write for Stream {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            if self.ready(libc::POLLOUT)? {
                self.0.write(b)
            } else {
                Ok(0)
            }
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    pub struct Process {
        stopped: Arc<AtomicBool>,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
        pid: i32,
        done: bool,
    }
    impl Process {
        pub fn spawn(dir: &Path, exe: &Path, args: &[&str], s: Size) -> Result<Pipes> {
            ensure!(shell::directory(dir)? == dir, "启动目录已改变");
            let pair = native_pty_system().openpty(size(s))?;
            let stopped = Arc::new(AtomicBool::new(false));
            let fd = pair
                .master
                .as_raw_fd()
                .ok_or_else(|| anyhow::anyhow!("PTY fd"))?;
            // master owns fd until both independent CLOEXEC duplicates have been created.
            let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
            let reader = Box::new(Stream(
                File::from(borrowed.try_clone_to_owned()?),
                stopped.clone(),
            ));
            let writer = Box::new(Stream(
                File::from(borrowed.try_clone_to_owned()?),
                stopped.clone(),
            ));
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            ensure!(
                flags >= 0
                    && unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } == 0,
                "PTY IO"
            );
            // portable-pty falls back to HOME for a vanished cwd. Verify inode equality before exec.
            // No user text is interpolated into the fixed guard.
            let mut cmd = CommandBuilder::new("/bin/sh");
            cmd.env_clear();
            for (k, v) in shell::environment(exe) {
                cmd.env(k, v)
            }
            cmd.cwd(dir);
            cmd.args([
                "-c",
                r#"[ . -ef "$1" ] || exit 125; shift; exec "$@""#,
                "tuka-cwd",
            ]);
            cmd.arg(dir);
            cmd.arg(exe);
            cmd.args(args);
            let child = pair.slave.spawn_command(cmd)?;
            drop(pair.slave);
            let pid = child.process_id().unwrap() as i32;
            Ok(Pipes {
                reader,
                writer,
                process: Self {
                    stopped,
                    master: pair.master,
                    child,
                    pid,
                    done: false,
                },
            })
        }
        pub fn resize(&self, s: Size) -> Result<()> {
            self.master.resize(size(s))
        }
        pub fn poll(&mut self) -> Result<Option<u32>> {
            let code = self.child.try_wait()?.map(|x| x.exit_code());
            self.done |= code.is_some();
            Ok(code)
        }
        pub fn has_foreground_job(&self) -> bool {
            if self.done {
                return false;
            }
            self.master
                .process_group_leader()
                .is_none_or(|g| g <= 1 || g != self.pid)
        }
        pub fn terminate(&mut self, force: bool) {
            if self.done {
                return;
            }
            // Until wait reaps the direct child its PID cannot be reused. tcgetpgrp is scoped to this PTY.
            unsafe {
                let sig = if force { libc::SIGKILL } else { libc::SIGHUP };
                if let Some(group) = self
                    .master
                    .process_group_leader()
                    .filter(|g| *g > 1 && *g != libc::getpgrp())
                {
                    libc::kill(-group, sig);
                    // Keep the session leader alive while signalling a separate foreground
                    // job. Otherwise tcgetpgrp can lose it before escalation to SIGKILL.
                    if group != self.pid && !force {
                        return;
                    }
                }
                if self.pid > 1 {
                    libc::kill(self.pid, sig);
                }
            }
        }
    }
    impl Drop for Process {
        fn drop(&mut self) {
            self.stopped.store(true, Ordering::Release);
            if !self.done {
                self.terminate(true);
                let _ = self.child.wait();
            }
        }
    }
}
