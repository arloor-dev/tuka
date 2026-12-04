# Phase 1 RED diagnostic — 2026-12-04

Production code was not edited by this task. Both `swift build` and
`swift build -c release` succeeded. The test runner verified production-source
hashes were unchanged during each run. Existing staged/unstaged work was preserved.

Evidence:

- [Debug matrix and complete logs](/tmp/tuka-red-results/audited-debug/)
- [Release matrix and complete logs](/tmp/tuka-red-results/release/)
- [Release assertions (108)](/tmp/tuka-red-results/release/matrix.json)
- [Suite exit codes and timings](/tmp/tuka-red-results/release/summary.json)
- [Source contracts](/tmp/tuka-red-results/release/contracts.json)
- [Source hashes](/tmp/tuka-red-results/release/source-hashes.json)
- Release binary SHA-256: `5c8d111c96f2e2bdd190fc4ba0e27bc01c17618cf69d878d5a3b2aa070e2124d`.

Environment: macOS 15.7.7 (24G720), Accessibility and Screen Recording authorized,
Mos running, Natural Scrolling enabled. Neither Mos nor preferences were changed.

## Results and causes

| Scenario | Result | Observed behavior and cause |
| --- | --- | --- |
| S1.1 Tray / zero windows | **FAIL** | Dedicated `TukaRedTray` process owns an `NSStatusItem` and has never created an NSWindow. `windows --app TukaRedTray` returns **`# 0 windows`**. `show --app TukaRedTray` returns **`error [unknown_command]: 未知子命令：show。运行 mac-ctl --help 查看帮助。`** (the CLI includes backticks around the help command). `WindowManager.listWindows` only enumerates CG normal windows, with no independent running-app/tray enumeration. CLI has no restore/show command. A separate closed-to-tray host retains offscreen CG windows and is listed; reopening it inside the fixture restores click operation, but is **not** controller-driven restoration. |
| S1.2 Minimized / hidden / orderOut | **FAIL** | All three native lifecycle preconditions were established. Minimized and hidden windows are reported only as **`[offscreen]`**, not `[minimized]` / `[hidden]`. All 12 click/scroll/key/type calls return `ok … [pid_event]` instead of actionable visibility errors. Mouse/wheel events reach the window dispatcher but not its view. Key/type are dropped for minimized and orderOut windows; hidden-window keys **do** reach the previous responder in this fixture. The model carries only `isOnScreen`; `resolveWindow` accepts offscreen windows, and event injection does not guard visibility/state. Fixture-restored clicks pass in all three cases. |
| S1.3 Occluded operations | **FAIL** | Opaque-cover/onscreen/nonfrontmost preconditions pass. Snapshot, logical screenshot, AX fill, visible-background type/key and scrolling delivery work. Default-false clicks, table selection and AX fake success fail as detailed below. Posted clicks also change Z-order. These failures violate the combined “all operations, no interruption” contract. The fixture re-covers the target between operations so one raise does not invalidate subsequent occlusion tests. |
| S2.1 Four asymmetric corners | **PASS** | Each native button fires exactly once and all other counters stay zero. Requests `(85,89)`, `(510,89)`, `(85,389)`, `(510,389)` arrive with AppKit Y **351/51** in the 440-point window. `CGEventSetWindowLocation` accepts the current whole-window **top-left** coordinates; AppKit exposes the expected bottom-left coordinates. No Y flip or titlebar offset defect reproduced. This functional PASS does not override S3.1's separate Z-order failure. |
| S2.2 Control matrix | **FAIL** | Default-false custom view single clicks: **down/up/right=0/0/0**, despite `ok click [pid_event]`, in both auto/background. Table row 2: **selectedRow=-1** in both modes. The events arrive at correct window-local coordinates; inactive AppKit first-mouse dispatch consumes the initial activation click before the control acts. Explicit-true custom views, double/right clicks pass. Lying AXPress: **AXPress calls=1, actions=0**, yet `ok click [ax]`; `Engine.click` treats successful AXPerformAction as success without verifying a state change. Explicit background bypass: **AXPress calls=0, actions=1**. |
| S2.3 Text / keys / modifiers | **FAIL** | AX fill produces `filled`; click/type `ab`/backspace produces `a`; custom canvas receives `["x","y","\r"]`, all while `keyWindow=false`. Selecting the responder explicitly also works. Thus `postToPid` is **not universally unable** to route background keys: routing depends on AppKit's owning-process window/responder state. Keyboard events carry no explicit target-window stamp; invisible-state losses are shown in S1.2. The new Swift test reports **eventSourceStateID=0, expected=-1** for every generated wheel event. Mouse/key/Unicode/wheel constructors use `nil` sources; they do not isolate state with `.privateState`. No physical modifier keys were synthesized, so held-modifier leakage itself was not experimentally induced. |
| S2.4 Retina screenshot | **PASS** | Occluded and orderOut captures both decode as valid **1200×880 PNGs**, logical **600×440**, `method=screencapturekit`. Logical capture is 600×440. No `write_png_failed` reproduced against fresh source. |
| S3.1 No interruption | **FAIL** | Debug trace records **18** relative Z-order raises; release records **13**. For example, debug at **t=0.410s**, `click … 85.0 89.0 --mode background` raises the target above a window previously ahead of it, including its opaque cover. PID event delivery does not suppress AppKit's click-driven window ordering. Debug before unrelated input shows these raises without a frontmost PID change. The release run also observes **5 focus transitions / 812 cursor transitions**, but cursor motion begins during read-only `doctor`: those are **contaminated observations, not established controller-caused focus/cursor movement**. Timer target is 15ms; actual largest gaps were 34ms (debug) / 159ms (release), so this is sampled evidence, not proof excluding every shorter transient. |
| S3.2 Overlay | **PASS** | Actual `mac-ctl overlay` child accepts background click, foreground click, background scroll and status over stdin. Monitor counters do not increase during startup/events in either final run. Compiling the unchanged current overlay source with a test-only same-file extension verifies: background click **cursor=0, highlight=0, ripples=0**; foreground click makes the cursor visible; subsequent background status hides it and adds no ripple. `.accessory` + `orderFrontRegardless()` did **not** reproduce focus stealing here. Layer state is tested; compositor pixels and animation-frame flashes are not proven absent. |
| S3.3 Daemon/tool contract | **FAIL** | Semantic `--direction`/`--amount` tool example test passes (already fixed in the supplied tree). New prompt test fails for **离屏 / 最小化 / 隐藏**: no explicit restore-before-activate prohibition. Prompt allows activate after ineffective background interaction without that state distinction. Supplemental source contract also fails: `activateViaSystemEvents` calls **`proc.waitUntilExit()` without a process deadline**. Its 4-second latency hypothesis was not timed because explicit activation was not performed. |
| S4.1 2×2 native scroll panes | **FAIL** | All **40** direction/amount/target combinations reach only the correct pane, with exact received pixel totals, precise flag, correct signs/coordinates and complete began/changed/ended phases. The literal **content displacement == requested pixels** assertion fails: release top-left down 1 gives **deltaY=-1, content move=+3**; bottom-right left 300 gives **deltaX=+300, content move=-499.5**. Fresh panes eliminate carry-over from preceding native animations. The mismatch occurs in native scroll-view interpretation/animation after delivery; emitted sign/coordinate corruption is ruled out. Exact native content displacement is not guaranteed by the current event API. The narrower cause of the AppKit/Mos amplification is **not isolated** by these tests; Mos was intentionally never stopped. |
| S4.2 GPUI-equivalent consumer | **PASS** | All four directions at **(85,125)** and **(415,365)** produce exact expected sums: down Y=-120, up Y=+120, right X=-120, left X=+120; perpendicular delta is zero. Every receiver coordinate equals the requested coordinate after `window_height-locationInWindow.y`; precise=true and phases are complete. Other consumer receives zero events. This passes with Mos running and Natural Scrolling ON; no sign reversal reproduced. |

Native NSButton's **actual default `acceptsFirstMouse` is true on this machine**.
No override was added to it. The default-false NSView supplies the requested
first-mouse rejection case; claiming that the native button default was false
would contradict the runtime observation.

## Existing and new test suites

- Latest `swift test`: **16 existing tests pass**, new
  `backgroundScrollUsesPrivateEventState` fails with seven `0 != -1` assertions.
  An earlier baseline had an existing MCP validation failure; it was not present
  in the final source/test run. This task did not edit that existing test file.
- `go test ./internal/computeragent/... ./internal/computerclient/... -gcflags="all=-N -l" -count=1 -timeout=120s`:
  only the new restore-policy test fails (three subtests); computerclient passes.
- Existing `BackgroundClick.swift` and `BackgroundScroll.swift`: both pass in the
  final debug run. Both were run against release but fail immediately with
  **`Cursor moved during the check`** amid desktop activity. They are not reported
  as passing release regressions.
- New runtime matrix: **108 assertions**, same scenario-level functional results
  in debug and release. Runtime about **40 seconds**, plus existing tests/builds;
  this exceeds the requested approximate 15–30 second target.
- Overlay layer-state probe passes. Source contracts were also executed, including
  the supplemental bounded-activation contract added after the release UI run.
- Runner reaps its own child process groups and removes its scratch directory;
  post-run process inspection found no remaining fixture/overlay processes.

## Coverage limits

S4.3's read-only real-app preflight finds **MITM Desktop wid=91704 [offscreen]**.
There is no qualifying visible-background target, so real-app snapshot/screenshot
and scrolling regression remain **UNVERIFIED**. No input was sent to that app.
Explicit activate-mode direction comparison and actual restoration latency remain
unmeasured. Physical held-modifier and compositor pixel tests are also unmeasured.
Desktop activity prevented a clean whole-suite zero-cursor/zero-focus certification;
an idle desktop rerun is required. These are coverage limits, not passing tests.

## Files added by this task

Under `computer-use/macos/Tests/`:

- `Integration/RedMatrix.swift`
- `Integration/OverlayRenderingProbe.swift`
- `Integration/run_all.py`
- `Integration/run_all.sh`
- `Integration/README.md`
- `Integration/RED_REPORT.md`
- `MacCtlTests/BackgroundContractTests.swift`

Also added `daemon/internal/computeragent/background_contract_test.go`.
No existing test file was intentionally edited by this task. No commit was made.
