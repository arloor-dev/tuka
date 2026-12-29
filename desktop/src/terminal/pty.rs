use super::emulator::Size;
#[cfg(test)]
use super::shell;
#[cfg(test)]
use std::io::{Read, Write};
use std::path::Path;
pub(super) use tuka_pty::Pipes;
use tuka_pty::Process;

impl From<Size> for tuka_pty::Size {
    fn from(s: Size) -> Self {
        Self {
            cols: s.cols,
            rows: s.rows,
            pixel_width: s.cols.saturating_mul(s.width),
            pixel_height: s.rows.saturating_mul(s.height),
        }
    }
}

pub(super) fn spawn(dir: &Path, exe: &Path, args: &[&str], size: Size) -> anyhow::Result<Pipes> {
    #[cfg(all(windows, test))]
    return Process::spawn_with_runtime(
        dir,
        exe,
        args,
        size.into(),
        &Path::new(env!("OUT_DIR")).join("vt"),
    );
    #[cfg(not(all(windows, test)))]
    Process::spawn(dir, exe, args, size.into())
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
            } = spawn(&dir, &exe, &args, TEST_SIZE).unwrap();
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
            } = spawn(&dir, &exe, &args, TEST_SIZE).unwrap();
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
                .resize(
                    Size {
                        cols: 83,
                        ..TEST_SIZE
                    }
                    .into(),
                )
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
        assert!(spawn(&dir, &exe, &args, TEST_SIZE).is_err());
    }
}
