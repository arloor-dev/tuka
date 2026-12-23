use super::{emulator::Size, shell};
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
pub use windows::Process;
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
            pixel_width: s.cols * s.width,
            pixel_height: s.rows * s.height,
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
#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::emulator::TEST_SIZE;
    use std::{
        io::BufRead,
        thread,
        time::{Duration, Instant},
    };
    #[test]
    #[ignore]
    fn fixture() {
        assert!(
            std::env::current_dir()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("tuka 终端")
        );
        assert_eq!(std::env::var("TERM_PROGRAM").unwrap(), "ghostty");
        assert!(std::env::var_os("TUKA_BENCH_VERIFY").is_none());
        println!("READY");
        for line in std::io::stdin().lock().lines() {
            match line.unwrap().trim() {
                "stress" => {
                    let mut out = std::io::stdout().lock();
                    for i in 0..100000 {
                        writeln!(out, "\x1b[32m终端 {i}\x1b[0m").unwrap()
                    }
                    writeln!(out, "STRESS-END").unwrap()
                }
                "ping" => println!("ACK"),
                #[cfg(target_os = "macos")]
                "sentinel" => {
                    std::fs::File::create_new("sentinel-fired").unwrap();
                    println!("FIRED");
                }
                #[cfg(target_os = "macos")]
                "block" => {
                    unsafe {
                        let mut attrs = std::mem::zeroed();
                        assert_eq!(libc::tcgetattr(0, &mut attrs), 0);
                        libc::cfmakeraw(&mut attrs);
                        assert_eq!(libc::tcsetattr(0, libc::TCSANOW, &attrs), 0);
                    }
                    println!("BLOCKED");
                    thread::sleep(Duration::from_millis(500));
                    return;
                }
                "toggle" => println!("\x1b[?2004h\x1b[?2004lTOGGLED"),
                "size" => {
                    #[cfg(unix)]
                    unsafe {
                        let mut w: libc::winsize = std::mem::zeroed();
                        assert_eq!(libc::ioctl(1, libc::TIOCGWINSZ, &mut w), 0);
                        println!("WIDTH{}", w.ws_col)
                    }
                    #[cfg(windows)]
                    unsafe {
                        use windows_sys::Win32::System::Console::*;
                        let mut i = CONSOLE_SCREEN_BUFFER_INFO::default();
                        assert_ne!(
                            GetConsoleScreenBufferInfo(GetStdHandle(STD_OUTPUT_HANDLE), &mut i),
                            0
                        );
                        println!("WIDTH{}", i.dwSize.X)
                    }
                }
                "exit" => {
                    println!("TAIL");
                    return;
                }
                #[cfg(target_os = "macos")]
                name @ ("vim" | "less" | "bc") => {
                    use std::os::unix::process::CommandExt;
                    let (exe, args): (_, &[&str]) = match name {
                        "vim" => (
                            "/usr/bin/vim",
                            &["-Nu", "NONE", "-i", "NONE", "-n", "-R", "-Z", "sample.txt"],
                        ),
                        "less" => ("/usr/bin/less", &["sample.txt"]),
                        _ => ("/usr/bin/bc", &[]),
                    };
                    // Never read personal startup files or write history to the user's HOME.
                    let err = std::process::Command::new(exe)
                        .args(args)
                        .env_clear()
                        .env("HOME", std::env::current_dir().unwrap())
                        .env("PATH", "/usr/bin:/bin")
                        .env("TERM", "xterm-256color")
                        .env("LANG", "en_US.UTF-8")
                        .env("LESSSECURE", "1")
                        .env("LESSHISTFILE", "-")
                        .exec();
                    panic!("fixture exec: {err}");
                }
                #[cfg(target_os = "macos")]
                "foreground" => {
                    use std::os::unix::process::CommandExt;
                    let mut job = std::process::Command::new("/bin/sleep");
                    job.arg("20");
                    // Model a job-control shell waiting on a separate foreground job.
                    // Only async-signal-safe operations between fork and exec.
                    unsafe {
                        job.pre_exec(|| {
                            if libc::signal(libc::SIGTTOU, libc::SIG_IGN) == libc::SIG_ERR
                                || libc::signal(libc::SIGHUP, libc::SIG_IGN) == libc::SIG_ERR
                                || libc::setpgid(0, 0) != 0
                                || libc::tcsetpgrp(0, libc::getpid()) != 0
                            {
                                return Err(std::io::Error::last_os_error());
                            }
                            Ok(())
                        });
                    }
                    let mut child = job.spawn().unwrap();
                    assert_eq!(unsafe { libc::tcgetpgrp(0) }, child.id() as i32);
                    println!("FG{}END", child.id());
                    child.wait().unwrap();
                }
                "child" => {
                    let mut c = std::process::Command::new(std::env::current_exe().unwrap())
                        .args([
                            "--exact",
                            "terminal::pty::tests::sleeper",
                            "--ignored",
                            "--nocapture",
                        ])
                        .spawn()
                        .unwrap();
                    println!("PID{}END", c.id());
                    let _ = c.wait();
                }
                _ => (),
            }
        }
    }
    #[test]
    #[ignore]
    fn sleeper() {
        thread::sleep(Duration::from_secs(20))
    }
    // Only fixed, profile-free programs in a disposable empty directory. No daemon,
    // user commands or arbitrary executable supplied by an environment variable.
    #[test]
    fn profile_free_platform_shell() {
        let dir = std::env::temp_dir().join(format!("tuka 终端 shell {}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        #[cfg(windows)]
        let shells = {
            let mut paths = vec![
                shell::executable().unwrap(),
                std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe"),
            ];
            paths.dedup();
            paths
        };
        #[cfg(unix)]
        let shells = [std::path::PathBuf::from("/bin/zsh")];
        for exe in shells {
            #[cfg(windows)]
            let args = [
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "[Console]::WriteLine('SHELL-'+$env:TERM_PROGRAM);exit 17",
            ];
            #[cfg(unix)]
            let args = ["-dfc", "echo SHELL-$TERM_PROGRAM; exit 17"];
            let Pipes {
                mut process,
                mut reader,
                mut writer,
            } = Process::spawn(&dir, &exe, &args, TEST_SIZE).unwrap();
            let capture = thread::spawn(move || {
                let mut bytes = [0; 4096];
                let mut emulator = crate::terminal::emulator::Emulator::new(TEST_SIZE);
                let mut matched = false;
                while let Ok(n) = reader.read(&mut bytes) {
                    if n == 0 {
                        break;
                    }
                    let reply = emulator.feed(&bytes[..n]);
                    if !reply.is_empty() {
                        let _ = writer.write_all(&reply);
                    }
                    matched |= emulator
                        .term
                        .snapshot()
                        .cells
                        .into_iter()
                        .map(|cell| cell.c)
                        .collect::<String>()
                        .contains("SHELL-ghostty");
                }
                matched
            });
            let start = Instant::now();
            loop {
                if let Some(code) = process.poll().unwrap() {
                    assert_eq!(code, 17);
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(30));
                thread::sleep(Duration::from_millis(10));
            }
            drop(process);
            assert!(capture.join().unwrap());
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn native_round_trip() {
        let path = std::env::temp_dir().join(format!("tuka 终端 {}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let dir = path.canonicalize().unwrap();
        let exe = std::env::current_exe().unwrap();
        let args = [
            "--exact",
            "terminal::pty::tests::fixture",
            "--ignored",
            "--nocapture",
        ];
        for stop in [false, true] {
            let Pipes {
                mut process,
                mut reader,
                mut writer,
            } = Process::spawn(&dir, &exe, &args, TEST_SIZE).unwrap();
            let (tx, rx) = std::sync::mpsc::channel();
            let h = thread::spawn(move || {
                let mut buf = [0; 4096];
                while let Ok(n) = reader.read(&mut buf) {
                    if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            });
            let mut em = crate::terminal::emulator::Emulator::new(TEST_SIZE);
            let launch = Instant::now();
            let mut until = |marker: &str, writer: &mut Box<dyn Write + Send>| {
                let mut out = Vec::new();
                while !String::from_utf8_lossy(&out).contains(marker) {
                    // Cold starts of a freshly linked Windows debug test binary can take
                    // several seconds. Only startup gets the stress fixture's launch budget.
                    let limit = if cfg!(windows) && marker == "READY" {
                        40
                    } else {
                        6
                    };
                    let bytes = rx
                        .recv_timeout(Duration::from_secs(limit))
                        .unwrap_or_else(|e| {
                            panic!(
                                "missing {marker}: {e}; fixture bytes {} queries {}",
                                out.len(),
                                out.windows(3).filter(|x| *x == b"\x1b[c").count()
                            )
                        });
                    let reply = em.feed(&bytes);
                    if !reply.is_empty() {
                        writer.write_all(&reply).unwrap()
                    }
                    out.extend(bytes)
                }
                String::from_utf8_lossy(&out).to_string()
            };
            until("READY", &mut writer);
            eprintln!("fixture startup {:?}", launch.elapsed());
            process
                .resize(Size {
                    cols: 83,
                    ..TEST_SIZE
                })
                .unwrap();
            thread::sleep(Duration::from_millis(100));
            writer.write_all(b"size\r").unwrap();
            until("WIDTH83", &mut writer);
            let mut pid = 0;
            if stop {
                writer.write_all(b"child\r").unwrap();
                let s = until("END", &mut writer);
                pid = s
                    .split_once("PID")
                    .unwrap()
                    .1
                    .split_once("END")
                    .unwrap()
                    .0
                    .parse::<u32>()
                    .unwrap();
                process.terminate(false)
            } else {
                writer.write_all(b"exit\r").unwrap();
                until("TAIL", &mut writer);
            }
            let start = Instant::now();
            let code = loop {
                if let Some(c) = process.poll().unwrap() {
                    break c;
                }
                assert!(start.elapsed() < Duration::from_secs(3));
                thread::sleep(Duration::from_millis(10))
            };
            if !stop {
                assert_eq!(code, 0)
            }
            drop((writer, process));
            while rx.recv_timeout(Duration::from_secs(3)).is_ok() {}
            assert!(
                h.is_finished()
                    || matches!(
                        rx.recv_timeout(Duration::from_millis(100)),
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
                    )
            );
            h.join().unwrap();
            if stop {
                thread::sleep(Duration::from_millis(300));
                #[cfg(unix)]
                assert_eq!(unsafe { libc::kill(pid as _, 0) }, -1);
                #[cfg(windows)]
                unsafe {
                    use windows_sys::Win32::{Foundation::*, System::Threading::*};
                    let h = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
                    if !h.is_null() {
                        assert_eq!(WaitForSingleObject(h, 1000), WAIT_OBJECT_0);
                        CloseHandle(h);
                    }
                }
            }
        }
        std::fs::remove_dir(&dir).unwrap();
        assert!(Process::spawn(&dir, &exe, &args, TEST_SIZE).is_err());
    }
}
