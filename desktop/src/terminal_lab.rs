//! Mac-only native terminal replay. Entered before production startup, never from a live window.
use super::*;
use gpui::{App, AsyncApp, Bounds, ScrollHandle, Window, WindowBounds, WindowHandle};
use std::{
    io::{Read, Write},
    path::Path,
    sync::OnceLock,
    time::Instant,
};

static HOME: OnceLock<PathBuf> = OnceLock::new();
thread_local! { static CONFIRMS: Cell<u8> = const { Cell::new(0) }; }
pub fn active() -> bool {
    HOME.get().is_some()
}
pub fn home() -> &'static Path {
    HOME.get().unwrap()
}
pub fn confirm() -> bool {
    let n = CONFIRMS.get();
    assert!(n < 2, "duplicate quit confirmation");
    CONFIRMS.set(n + 1);
    n == 1
}

pub fn dispatch() -> bool {
    if std::env::args().nth(2).as_deref() == Some("--pty-child") {
        recorder(std::env::args().nth(3).unwrap().parse().unwrap());
        return true;
    }
    let Ok(case) = std::env::var("TUKA_BENCH_VERIFY") else {
        return false;
    };
    if !matches!(case.as_str(), "pty-input" | "pty-window" | "pty-tray") {
        return false;
    }
    let dir = std::env::temp_dir().canonicalize().unwrap();
    assert_eq!(
        PathBuf::from(std::env::var_os("HOME").unwrap())
            .canonicalize()
            .unwrap(),
        dir
    );
    assert_eq!(instance::resolve_data_dir(), dir.join("data"));
    let instance::InstanceLockOutcome::Acquired(_guard) =
        instance::acquire_for_data_dir(&dir.join("data")).unwrap()
    else {
        panic!("fixture lock busy")
    };
    for name in ["A", "B 中文", "C"] {
        std::fs::create_dir(dir.join(name)).unwrap();
    }
    std::os::unix::fs::symlink(dir.join("A"), dir.join("alias")).unwrap();
    HOME.set(dir).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let _rt = rt.enter();
    gpui_platform::application()
        .with_assets(TukaAssets)
        .run(move |cx| {
            gpui_component::init(cx);
            ui::theme::init_bundled_fonts(cx);
            cx.bind_keys(app_key_bindings());
            cx.set_quit_mode(QuitMode::Explicit);
            let rt = tokio::runtime::Handle::current();
            let sidecar = SidecarManager::new_unmanaged_for_test("http://127.0.0.1:1");
            let data = instance::resolve_data_dir();
            let updater = UpdateManager::new(
                rt.clone(),
                data.clone(),
                UpdateSettings {
                    auto_check: false,
                    auto_download: false,
                    ..Default::default()
                },
            );
            cx.set_global(MainWindowHost {
                terminals: Default::default(),
                terminal_quit_pending: false,
                api: ApiClient::new(sidecar.endpoint()),
                sidecar,
                updater,
                rt,
                preferences_path: data.join("settings.json"),
                has_tray: case != "pty-input",
                opening_window: false,
                hiding_to_tray: false,
                showing_tray_hint: false,
                quitting: false,
                pending_open_updates: false,
                pending_notification_sessions: Default::default(),
                notifications: async_channel::bounded(1).0,
                main_window: None,
                app_entity: None,
                windows: window_host::Windows {
                    local_id: "A".into(),
                    ..Default::default()
                },
            });
            cx.spawn(async move |cx| {
                if case == "pty-input" {
                    input(cx).await
                } else {
                    lifecycle(cx, &case).await
                }
            })
            .detach();
        });
    true
}

// Raw mode: no echo, line editing, signal translation or shell. Only acknowledge lengths
// and exact matches. A wrong byte (including a trailing CR) fails, never gets executed.
fn recorder(id: u64) {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let cwd = std::env::current_dir().unwrap();
    assert!(cwd.starts_with(&home) && std::env::var_os("SSH_AUTH_SOCK").is_none());
    let leaf = cwd.file_name().unwrap().to_str().unwrap();
    assert!(matches!(leaf, "A" | "B 中文" | "C"));
    unsafe {
        let mut attr = std::mem::zeroed();
        assert_eq!(libc::tcgetattr(0, &mut attr), 0);
        libc::cfmakeraw(&mut attr);
        assert_eq!(libc::tcsetattr(0, libc::TCSANOW, &attr), 0);
    }
    let pid = std::process::id();
    let mut out = std::io::stdout().lock();
    write!(
        out,
        "\x1b[?2004hREADY 中文\r\nTAB {id} PID {pid}\r\n\x1b]52;c;QVBQ\x07\x1b]52;c;?\x07"
    )
    .unwrap();
    let wrapped = |len: usize| format!("\x1b[200~中{}\x1b[201~", "x".repeat(len - 3));
    let below = wrapped(65535);
    let limit = wrapped(65536);
    let expected = [
        b"\x02\x03\x04\x1a\x12\x1b\t\x1b[Z\x1b[A\x1b[B\x1b[C\x1b[D\x1b[H\x1b[F".as_slice(),
        b"\x1b[200~echo ok\x1b[201~",
        b"\x1b[200~first\nsecond\x1b[201~",
        below.as_bytes(),
        limit.as_bytes(),
    ];
    let mut probes = 0;
    let mut input = std::io::stdin().lock();
    let (mut stage, mut offset, mut seq) = (0, 0, 0u32);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(35) {
        write!(
            out,
            "\x1b]2;{id}:{pid}:{leaf}:{stage}:{offset}:{seq}\x07\r\x1b[36mSEQ {seq:08}\x1b[0m"
        )
        .unwrap();
        out.flush().unwrap();
        seq += 1;
        let mut p = libc::pollfd {
            fd: 0,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut p, 1, 80) } <= 0 {
            continue;
        }
        let mut buf = [0u8; 16384];
        let Ok(n) = input.read(&mut buf) else { break };
        if n == 0 {
            break;
        }
        if id == 3 && &buf[..n] == b"\x04" {
            write!(out, "\r\nFINAL-3\r\n").unwrap();
            out.flush().unwrap();
            std::process::exit(17);
        }
        for &byte in &buf[..n] {
            // A synthetic key has no local echo. Its unique marker must reach
            // the painted frame before the next key can be issued.
            if id == 1 && stage == 0 && offset == 0 && byte == 7 && probes < PROBES {
                probes += 1;
                write!(out, "\x1b[4;1HACK-{probes:04}\x1b[3;1H").unwrap();
                continue;
            }
            if id != 1 || expected.get(stage).and_then(|v| v.get(offset)) != Some(&byte) {
                write!(out, "\x1b]2;MISMATCH\x07").unwrap();
                out.flush().unwrap();
                std::process::exit(41);
            }
            offset += 1;
            if offset == expected[stage].len() {
                stage += 1;
                offset = 0;
                if stage == expected.len() {
                    write!(out, "\r\n{}\r\n", "x".repeat(32769)).unwrap();
                }
            }
        }
    }
}

async fn open(cx: &mut AsyncApp) -> WindowHandle<Root> {
    let slot = Rc::new(std::cell::RefCell::new(None));
    let built = slot.clone();
    let window = cx
        .update(|cx| {
            let state = cx.update_global::<MainWindowHost, _>(|h, _| {
                h.hiding_to_tray = false;
                h.windows.parked.remove("fixture")
            });
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(980.), px(951.)),
                    cx,
                ))),
                app_id: Some("dev.arloor.tuka.terminal-lab".into()),
                ..Default::default()
            };
            cx.open_window(options, move |w, cx| {
                w.set_window_title("Tuka · PTY 离线测试");
                ui::theme::apply(ThemeMode::Light, 100, Default::default(), Default::default(), w, cx);
                let app = cx.new(|cx| {
                    let mut app =
                        TukaApp::replay_workspace(Default::default(), ScrollHandle::new(), w, cx);
                    app.lab_init(state, w, cx);
                    app
                });
                *built.borrow_mut() = Some(app.clone());
                cx.new(|cx| Root::new(app, w, cx))
            })
        })
        .await
        .unwrap();
    cx.update(|cx| {
        cx.update_global::<MainWindowHost, _>(|h, _| {
            h.windows.slots.push(window_host::Slot {
                key: "fixture".into(),
                window,
                view: slot.borrow_mut().take().unwrap(),
                instance: "A".into(),
            });
            h.recent();
        });
        cx.activate(true);
    });
    window
}

fn app(cx: &App) -> Entity<TukaApp> {
    cx.global::<MainWindowHost>().app_entity.clone().unwrap()
}
fn phase(win: WindowHandle<Root>, cx: &mut AsyncApp, stage: &str) {
    println!("phase: {stage}");
    cx.update_window(win.into(), |_, w, cx| {
        let view = app(cx);
        view.update(cx, |t, cx| t.lab_phase(stage, w, cx));
    })
    .unwrap();
}
async fn pause(cx: &AsyncApp, ms: u64) {
    cx.background_executor()
        .timer(Duration::from_millis(ms))
        .await;
}
fn sessions(cx: &mut AsyncApp) -> Vec<Arc<terminal::Session>> {
    cx.update(|cx| {
        cx.global::<MainWindowHost>()
            .terminals
            .borrow()
            .tabs
            .clone()
    })
}
async fn ack(cx: &mut AsyncApp, s: &terminal::Session, stage: usize) -> (i32, u32) {
    let start = Instant::now();
    loop {
        let title = s.title();
        assert!(
            s.status().live() && start.elapsed() < Duration::from_secs(3),
            "PTY {} stage {stage} status {} recorder={title}",
            s.id,
            s.status().label()
        );
        if !title.is_empty() {
            let parts: Vec<_> = title.split(':').collect();
            assert_eq!(parts.len(), 6, "unexpected recorder input");
            assert_eq!(parts[0], s.id.to_string());
            assert_eq!(
                parts[2],
                std::path::Path::new(s.cwd())
                    .file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
            );
            let done: usize = parts[3].parse().unwrap();
            assert!(done <= stage, "unexpected write");
            if done == stage {
                assert_eq!(parts[4], "0", "unexpected partial input");
                let pid: i32 = parts[1].parse().unwrap();
                assert!(pid > 1);
                println!(
                    "recorder tab={} pid={pid} matched={stage} seq={}",
                    s.id, parts[5]
                );
                return (pid, parts[5].parse().unwrap());
            }
        }
        pause(cx, 20).await;
    }
}

fn click(w: &mut Window, cx: &mut App) {
    use gpui::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
    let position = ui::STAGE_POSITION
        .take()
        .expect("missing rendered stage button");
    w.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
}

fn drag(
    w: &mut Window,
    cx: &mut App,
    start: gpui::Point<gpui::Pixels>,
    end: gpui::Point<gpui::Pixels>,
) {
    use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PlatformInput};
    w.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position: start,
            ..Default::default()
        }),
        cx,
    );
    w.dispatch_event(
        PlatformInput::MouseDown(MouseDownEvent {
            position: start,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
    w.dispatch_event(
        PlatformInput::MouseMove(MouseMoveEvent {
            position: end,
            pressed_button: Some(MouseButton::Left),
            ..Default::default()
        }),
        cx,
    );
    w.dispatch_event(
        PlatformInput::MouseUp(MouseUpEvent {
            position: end,
            button: MouseButton::Left,
            click_count: 1,
            ..Default::default()
        }),
        cx,
    );
}

async fn resize_panel(win: WindowHandle<Root>, cx: &mut AsyncApp, follow: bool) {
    let dx = if follow { -60. } else { 42. };
    let (list, anchor, width) = cx
        .update_window(win.into(), |_, w, cx| {
            let view = app(cx).read(cx);
            let list = view.replay_list().unwrap().clone();
            let anchor = list.logical_scroll_top();
            assert_eq!(list.is_following_tail(), follow);
            let start = view.lab_divider();
            let width = view.lab_terminal_width();
            let end = gpui::point(start.x + px(dx), start.y);
            drag(w, cx, start, end);
            (list, anchor, width)
        })
        .unwrap();
    pause(cx, 180).await;
    phase(win, cx, if follow { "wider" } else { "narrower" });
    let delta = cx.update(|cx| f32::from(app(cx).read(cx).lab_terminal_width() - width));
    // The pointer starts 2 px inside the handle; dragging places its left edge at the pointer.
    assert!((delta + dx + 2.).abs() < 3., "width changed by {delta}px");
    assert_eq!(list.is_following_tail(), follow);
    if !follow {
        assert_eq!(list.logical_scroll_top(), anchor);
    }
    println!("PASS: PTY divider-{follow}");
}

const PROBES: usize = 200;
thread_local! {
    static WAIT_PAINT: std::cell::RefCell<Option<(String, tokio::sync::oneshot::Sender<Instant>)>> = const { std::cell::RefCell::new(None) };
}

pub fn painted(label: impl FnOnce(&mut String)) {
    WAIT_PAINT.with_borrow_mut(|pending| {
        if let Some((marker, _)) = pending {
            let now = Instant::now();
            let mut text = String::new();
            label(&mut text);
            if text.contains(marker.as_str()) {
                let _ = pending.take().unwrap().1.send(now);
            }
        }
    });
}

async fn input(cx: &mut AsyncApp) {
    let win = open(cx).await;
    pause(cx, 300).await;
    phase(win, cx, "routing");
    pause(cx, 200).await;
    cx.update_window(win.into(), |_, w, cx| click(w, cx))
        .unwrap();
    phase(win, cx, "code");
    let s = sessions(cx).remove(0);
    let (pid, seq) = ack(cx, &s, 0).await;
    pause(cx, 150).await;
    let now = ack(cx, &s, 0).await;
    assert!(now.0 == pid && now.1 > seq);
    phase(win, cx, "focus-grid");
    let mut samples = Vec::with_capacity(PROBES);
    for i in 1..=PROBES {
        let (tx, rx) = tokio::sync::oneshot::channel();
        WAIT_PAINT.with_borrow_mut(|p| *p = Some((format!("ACK-{i:04}"), tx)));
        let start = cx
            .update_window(win.into(), |_, w, cx| {
                let grid = app(cx).read(cx).replay_terminal_view();
                if !w.is_window_active() || !w.is_visible() {
                    eprintln!("PTY input requires a foreground window in an unlocked session.");
                    std::process::exit(2);
                }
                assert!(grid.read(cx).focus.is_focused(w));
                let key = gpui::Keystroke::parse("ctrl-g").unwrap();
                let start = Instant::now();
                w.dispatch_keystroke(key, cx);
                start
            })
            .unwrap();
        samples.push((rx.await.unwrap() - start).as_micros());
    }
    samples.sort_unstable();
    println!(
        "terminal-input-paint: n={PROBES} us={}/{}/{}",
        samples[99], samples[189], samples[197]
    );
    cx.update_window(win.into(), |_, w, cx| {
        let grid = app(cx).read(cx).replay_terminal_view();
        assert!(grid.read(cx).focus.is_focused(w));
        for key in [
            "ctrl-b",
            "ctrl-c",
            "ctrl-d",
            "ctrl-z",
            "ctrl-r",
            "escape",
            "tab",
            "shift-tab",
            "up",
            "down",
            "right",
            "left",
            "home",
            "end",
        ] {
            w.dispatch_keystroke(gpui::Keystroke::parse(key).unwrap(), cx);
            assert!(grid.read(cx).focus.is_focused(w), "lost focus on {key}");
        }
    })
    .unwrap();
    ack(cx, &s, 1).await;
    println!("PASS: PTY keys");
    for stage in ["stale", "restore", "double"] {
        phase(win, cx, stage);
        pause(cx, 150).await;
        if stage != "double" {
            ack(cx, &s, 1).await;
        }
    }
    ack(cx, &s, 2).await;
    phase(win, cx, "tool");
    pause(cx, 250).await;
    cx.update_window(win.into(), |_, w, cx| click(w, cx))
        .unwrap();
    pause(cx, 150).await;
    assert_eq!(ack(cx, &s, 2).await.0, pid);
    phase(win, cx, "preview");
    cx.update_window(win.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("enter").unwrap(), cx);
    })
    .unwrap();
    phase(win, cx, "newline");
    for stage in [
        "cancel",
        "edit",
        "hidden",
        "target",
        "project",
        "composing",
        "multi",
    ] {
        phase(win, cx, stage);
        if stage == "multi" {
            cx.update_window(win.into(), |_, w, cx| {
                w.dispatch_keystroke(gpui::Keystroke::parse("cmd-enter").unwrap(), cx);
            })
            .unwrap();
        }
        pause(cx, 150).await;
        if stage != "multi" {
            ack(cx, &s, 2).await;
            if stage != "cancel" {
                phase(win, cx, "resume");
                pause(cx, 120).await;
            }
        }
    }
    ack(cx, &s, 3).await;
    pause(cx, 120).await;
    cx.update_window(win.into(), |_, w, cx| {
        let grid = app(cx).read(cx).replay_terminal_view();
        assert!(
            grid.read(cx).focus.is_focused(w),
            "paste must return focus to the grid"
        );
        let row = {
            let lock = s.grid.lock().unwrap();
            let e = lock.as_ref().unwrap();
            e.term
                .snapshot()
                .rows
                .iter()
                .position(|row| row[0].c == 'R')
                .expect("missing READY") as f32
        };
        let start = grid.read(cx).lab_cell(0.3, row + 0.5);
        let end = grid.read(cx).lab_cell(2.8, row + 1.5);
        drag(w, cx, start, end);
        assert_eq!(
            s.selection().as_deref(),
            Some("READY 中文\nTAB"),
            "{start:?} -> {end:?}"
        );
        w.dispatch_keystroke(gpui::Keystroke::parse("cmd-c").unwrap(), cx);
        assert!(
            cx.read_from_clipboard().and_then(|v| v.text()).as_deref() == Some("READY 中文\nTAB")
        );
    })
    .unwrap();
    phase(win, cx, "quote");
    pause(cx, 180).await;
    ack(cx, &s, 3).await;
    cx.update_window(win.into(), |_, w, cx| {
        let grid = app(cx).read(cx).replay_terminal_view();
        grid.read(cx).focus.clone().focus(w, cx);
    })
    .unwrap();
    pause(cx, 100).await;
    for (len, expected) in [(65535, 4), (65536, 5), (65537, 5)] {
        cx.update_window(win.into(), |_, w, cx| {
            let text = format!("中{}", "x".repeat(len - 3));
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            w.dispatch_keystroke(gpui::Keystroke::parse("cmd-v").unwrap(), cx);
        })
        .unwrap();
        pause(cx, 150).await;
        ack(cx, &s, expected).await;
    }
    cx.update(|cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("PTY-test".into())));
    println!("PASS: PTY clipboard");
    phase(win, cx, "quote-limits");
    pause(cx, 180).await;
    ack(cx, &s, 5).await;
    for source in [
        "open-fence",
        "partial",
        "other-language",
        "running",
        "interrupted",
        "long",
    ] {
        phase(win, cx, source);
        pause(cx, 160).await;
        if source == "long" {
            resize_panel(win, cx, true).await;
            // Virtual list lazily measures the previous slice on each scroll.
            for _ in 0..24 {
                if cx.update(|cx| {
                    app(cx)
                        .read(cx)
                        .replay_list()
                        .unwrap()
                        .logical_scroll_top()
                        .item_ix
                        == 0
                }) {
                    break;
                }
                cx.update_window(win.into(), |_, w, cx| {
                    let list = app(cx).read(cx).replay_list().unwrap().clone();
                    w.dispatch_event(
                        gpui::PlatformInput::Scroll(gpui::ScrollEvent {
                            position: list.viewport_bounds().center(),
                            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(20000.))),
                            ..Default::default()
                        }),
                        cx,
                    );
                })
                .unwrap();
                pause(cx, 90).await;
            }
            resize_panel(win, cx, false).await;
        }
        cx.update_window(win.into(), |_, w, cx| {
            let list = app(cx).read(cx).replay_list().unwrap().clone();
            w.refresh();
            w.draw(cx).clear(cx);
            println!(
                "source={source} items={} top={:?} stage={:?}",
                list.item_count(),
                list.logical_scroll_top(),
                ui::STAGE_POSITION.get()
            );
            assert!(list.item_count() > 0);
            assert_eq!(list.logical_scroll_top().item_ix, 0);
        })
        .unwrap();
        if source != "long" {
            assert!(
                ui::STAGE_POSITION.take().is_none(),
                "unexpected stage action for {source}"
            );
        }
    }
    cx.update_window(win.into(), |_, w, cx| click(w, cx))
        .unwrap();
    phase(win, cx, "long-preview");
    pause(cx, 160).await;
    ack(cx, &s, 5).await;
    phase(win, cx, "replace-tab");
    pause(cx, 250).await;
    let next = sessions(cx).into_iter().find(|t| t.id != s.id).unwrap();
    let (next_pid, seq) = ack(cx, &next, 0).await;
    assert_ne!(next_pid, pid);
    phase(win, cx, "replaced");
    for stage in ["collapsed", "expanded"] {
        cx.update_window(win.into(), |_, w, cx| {
            w.dispatch_keystroke(gpui::Keystroke::parse("cmd-j").unwrap(), cx);
        })
        .unwrap();
        pause(cx, 150).await;
        phase(win, cx, stage);
    }
    let now = ack(cx, &next, 0).await;
    assert!(now.0 == next_pid && now.1 > seq);
    cx.update_window(win.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("ctrl-shift-`").unwrap(), cx);
    })
    .unwrap();
    pause(cx, 200).await;
    phase(win, cx, "groups");
    let tabs = sessions(cx);
    assert_eq!(tabs.len(), terminal::MAX_LIVE_TABS);
    let mut pids = std::collections::HashSet::new();
    for tab in &tabs {
        assert!(pids.insert(ack(cx, tab, 0).await.0));
    }
    println!("PASS: PTY groups");
    let third = tabs.iter().find(|t| t.id == 3).unwrap();
    cx.update_window(win.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("ctrl-d").unwrap(), cx);
    })
    .unwrap();
    let start = Instant::now();
    while third.status().live() {
        assert!(start.elapsed() < Duration::from_secs(3));
        pause(cx, 30).await;
    }
    assert!(third.status() == terminal::Status::Exited(17));
    {
        let lock = third.grid.lock().unwrap();
        let text: String = lock
            .as_ref()
            .unwrap()
            .term
            .snapshot()
            .cells()
            .map(|cell| cell.c)
            .collect();
        assert!(text.contains("FINAL-3"));
    }
    phase(win, cx, "exited");
    cx.update_window(win.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("cmd-w").unwrap(), cx);
    })
    .unwrap();
    pause(cx, 160).await;
    phase(win, cx, "tab-closed");
    phase(win, cx, "close");
    let start = Instant::now();
    while !s.finished_closing() || tabs.iter().any(|tab| !tab.finished_closing()) {
        assert!(start.elapsed() < Duration::from_secs(3));
        pause(cx, 20).await;
    }
    for pid in pids.into_iter().chain([pid]) {
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    }
    println!("PASS: PTY closed");
    cx.update(|cx| cx.quit());
}

fn park(win: WindowHandle<Root>, cx: &mut AsyncApp) {
    cx.update_window(win.into(), |_, w, cx| {
        assert!(finish_hide_to_tray(w, Some(&app(cx)), false, cx));
        w.remove_window();
    })
    .unwrap();
}
async fn lifecycle(cx: &mut AsyncApp, case: &str) {
    // Dedicated status item: never enumerate real instances or wire update/autostart commands.
    let _tray = tray_icon::TrayIconBuilder::new()
        .with_id("dev.arloor.tuka.terminal-lab.tray")
        .with_title("PTY Test")
        .with_tooltip("Tuka PTY offline test")
        .build()
        .unwrap();
    let win = open(cx).await;
    pause(cx, 250).await;
    phase(win, cx, "start");
    let tabs = sessions(cx);
    assert_eq!(tabs.len(), 2);
    let mut before = vec![];
    for s in &tabs {
        before.push(ack(cx, s, 0).await);
    }
    park(win, cx);
    pause(cx, 400).await;
    cx.update(|cx| {
        assert!(cx.windows().is_empty() && cx.global::<MainWindowHost>().app_entity.is_none())
    });
    for (s, (pid, n)) in tabs.iter().zip(&before) {
        let now = ack(cx, s, 0).await;
        assert!(now.0 == *pid && now.1 > *n);
    }
    let win = open(cx).await;
    pause(cx, 350).await;
    phase(win, cx, "restored");
    cx.update_window(win.into(), |_, w, cx| {
        w.dispatch_keystroke(gpui::Keystroke::parse("cmd-t").unwrap(), cx);
    })
    .unwrap();
    pause(cx, 160).await;
    phase(win, cx, "restored-new-tab");
    let expected = if case == "pty-tray" {
        phase(win, cx, "collapse");
        "restored-collapsed"
    } else {
        "restored-open"
    };
    park(win, cx);
    pause(cx, 400).await;
    let win = open(cx).await;
    pause(cx, 350).await;
    phase(win, cx, expected);
    if case == "pty-tray" {
        park(win, cx);
        pause(cx, 250).await;
    }
    cx.update(|cx| {
        assert_eq!(cx.windows().is_empty(), case == "pty-tray");
        quit_with_terminals(cx, false);
        quit_with_terminals(cx, false);
    });
    pause(cx, 200).await;
    assert_eq!(CONFIRMS.get(), 1);
    for (s, (pid, _)) in tabs.iter().zip(before) {
        assert_eq!(ack(cx, s, 0).await.0, pid);
    }
    println!("PASS: PTY cancelled");
    println!("PASS: PTY {case}");
    cx.update(|cx| {
        quit_with_terminals(cx, false);
        quit_with_terminals(cx, false);
    });
}
