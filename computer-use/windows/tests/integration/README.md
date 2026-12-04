# Windows desktop integration matrix

Run from a PowerShell terminal on an unlocked Windows desktop:

~~~powershell
.\computer-use\windows\tests\integration\run_all.ps1 -SkipGo
.\computer-use\windows\tests\integration\run_all.ps1 -Demo -SkipGo
.\computer-use\windows\tests\integration\run_all.ps1 -Release -OutputDir .\windows-integration-report
~~~

The script rebuilds the CLI and the two examples, runs the Windows crate's
regular Cargo tests, runs the desktop matrix, and runs the Go computer-agent
and computer-client tests unless you pass `-SkipGo`. It runs the remaining
suites after a failure and exits with code 1 if any suite fails. The two older
desktop test binaries keep their existing Cargo `#[ignore]` settings.

Both modes open real windows and register real Explorer notification-area
icons. `-Demo` adds 400 ms before each visible step and labels the target and
opaque cover. The target is fully covered during Scene 1 and becomes visible
again afterward. Leave the mouse and keyboard idle during the run. Scene 3
deliberately activates the fixture and sends physical mouse input. The
controller is expected to return focus and restore the physical cursor for
the two default activation actions. Scene 3 also tests an explicit
`restore-focus` call after an action that keeps the target foreground.

| Scene | What the runner verifies |
| --- | --- |
| 1. Occluded background | UI Automation discovery, snapshots and PNG capture, native button and checkbox state, Canvas pointer and keyboard delivery, exact deltas in all four scroll panes, native ListBox movement, and EDIT text. A 15 ms sampler watches foreground, cover Z-order and physical cursor position. |
| 2. Lifecycle and tray | Input guards and quiet `show` behavior for minimized, hidden and offscreen windows. A separate tray-only process registers its icon before ever creating a main window. Discovery and `show` are checked against that process's live state. |
| 3. Activation | Physical click and scroll reach native controls, focus metadata matches the observed foreground, and the cursor returns within two pixels. |
| 4. Overlay | The real overlay renders surfaces in response to loopback UDP background click, foreground click, scroll and status events, avoids taking focus, and exits on quit. |

If Windows declines the anchor's foreground request, the report marks the
anchor-dependent observations SKIP and still checks input delivery and
target foreground steals. Cursor checks are skipped when the position
cannot be read. A skipped assertion is separate from a pass. The sampler
reports its largest observed gap because Windows scheduling can delay
individual samples. Keep other automation idle to avoid changes in focus,
window order, or cursor position during the observation interval.

The script prints the report directory. Defaults are under
`computer-use/windows/target/integration-results/`. `report.md` lists all
desktop assertions, and `summary.json` includes exact per-scene counts,
CLI arguments and output, monitor samples, and PNG filenames. `suites.json`
and the corresponding logs record build and test outcomes. A RED run retains
its available artifacts. If the annotated capture fails, the runner also
tries a grid-only capture and records both outcomes.

## Run an example directly

From `computer-use/windows`:

~~~powershell
cargo build --bin win-ctl --examples
.\target\debug\examples\win_ctl_integration_runner.exe --win-ctl .\target\debug\win-ctl.exe --test-app .\target\debug\examples\win_ctl_test_app.exe --demo --output .\target\demo

.\target\debug\examples\win_ctl_test_app.exe
.\target\debug\examples\win_ctl_test_app.exe --mode tray-only --title "Tuka WinCtl TrayOnly"
~~~

With no executable overrides, the runner looks for the CLI one directory
above its own executable and for the test app alongside it. The app fixture
prints a single `READY` line containing its PID, main HWND, role, mode and
loopback TCP address. Send UTF-8 JSON objects followed by a newline to that
address. Send `{"cmd":"state"}` to read the current native state and control
coordinates, `{"cmd":"set_banner","text":"Manual test"}` to update the target
banner, or `{"cmd":"quit"}` for graceful shutdown.

The tray-only fixture starts with `hwnd=0`. Open the system tray overflow
if Explorer places its icon there. Click its icon to create and show the
main window, or right-click for **Show Window** and **Exit**. To exercise
the tray callback again with the same process, send
`{"cmd":"destroy_to_tray"}` to destroy the main window while keeping the
notification icon registered. The runner requests graceful shutdown for each
fixture, then terminates its own child if that child misses the deadline.
