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
        sync::Arc,
    };
    // Duplicated descriptors share O_NONBLOCK. Unlike portable-pty's UnixMasterWriter,
    // dropping this writer cannot inject a newline and execute an unfinished command.
    struct Stream(File, Arc<io::PipeReader>);
    impl Stream {
        fn ready(&self, events: i16) -> io::Result<bool> {
            // Closing the sole writer produces persistent EOF/HUP for BOTH
            // waiters. Neither consumes the notification, even on a late poll.
            let mut fds = [
                libc::pollfd {
                    fd: self.0.as_raw_fd(),
                    events,
                    revents: 0,
                },
                libc::pollfd {
                    fd: self.1.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: both file descriptors remain owned for the whole wait.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                return Err(io::Error::last_os_error());
            }
            // Drain already readable output, but never initiate another write
            // after shutdown, including when both descriptors became ready.
            Ok(fds[0].revents != 0 && (events == libc::POLLIN || fds[1].revents == 0))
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
        stop: Option<io::PipeWriter>,
        master: Box<dyn MasterPty + Send>,
        child: Box<dyn Child + Send + Sync>,
        pid: i32,
        done: bool,
    }
    impl Process {
        pub fn spawn(dir: &Path, exe: &Path, args: &[&str], s: Size) -> Result<Pipes> {
            ensure!(shell::directory(dir)? == dir, "启动目录已改变");
            let pair = native_pty_system().openpty(size(s))?;
            let (stopped, stop) = io::pipe()?;
            let stopped = Arc::new(stopped);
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
            let writer = Box::new(Stream(File::from(borrowed.try_clone_to_owned()?), stopped));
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
                    stop: Some(stop),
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
            drop(self.stop.take());
            if !self.done {
                self.terminate(true);
                let _ = self.child.wait();
            }
        }
    }

    #[test]
    fn shutdown_wakes_waiters_and_preserves_only_readable_tail() {
        use std::{os::fd::OwnedFd, os::unix::net::UnixStream, sync::Barrier, thread};
        let (read, stop) = io::pipe().unwrap();
        let stopped = Arc::new(read);
        let (socket, mut peer) = UnixStream::pair().unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut late = Stream(File::from(OwnedFd::from(socket)), stopped.clone());
        let start = Arc::new(Barrier::new(3));
        let waiters = (0..2)
            .map(|_| {
                let start = start.clone();
                let stream = Stream(late.0.try_clone().unwrap(), stopped.clone());
                thread::spawn(move || {
                    start.wait();
                    stream.ready(libc::POLLIN).unwrap()
                })
            })
            .collect::<Vec<_>>();
        start.wait();
        drop(stop);
        for waiter in waiters {
            assert!(!waiter.join().unwrap());
        }
        peer.write_all(b"tail").unwrap();
        assert_eq!(late.write(b"x").unwrap(), 0);
        let mut bytes = Vec::new();
        late.read_to_end(&mut bytes).unwrap();
        assert_eq!(bytes, b"tail");
    }
}
