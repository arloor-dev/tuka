# Phase 3 — installed; verification NOT fully GREEN (2026-12-04)

The final unlocked macOS 15.7.7 (24G720) release run passed **143/146 RedMatrix
assertions**. Three assertions remain failed: single clicks on a custom NSView
that refuses first mouse in background/auto, plus their aggregate assertion.
These failures are retained. `/Applications/Tuka.app` was successfully installed
and independently verified. No commit or push was performed.

## Changes made in Phase 3

- `EventInjector.swift`: removed `!window.isFrontmost` from covering-window
  capture. Every PID-targeted click now considers overlapping windows ahead of
  the target, including same-app covers. Restores displaced covers with AXRaise
  after the 40 ms mouse-down interval and again after each mouse-up interval.
  Existing back-to-front restoration of all surviving captured covers is retained;
  activation and physical-cursor APIs are not added to this path.
- `RedMatrix.swift`: captures the user's foreground/cursor before initializing
  AppKit, keeps `.prohibited` activation policy, and checks after launch settles
  that the fixture is not foreground and the original foreground is unchanged.
  Lifecycle and tray assertions still execute and pass.
- `CursorOverlay.swift`: also uses `.prohibited`. The corrected inactive fixture
  exposed a real overlay startup activation; fixing only RedMatrix was insufficient.
- `RedMatrix.swift`: adds 30 strict post-click cover-order assertions and annotates
  sampled transient raises with the last delivered mouse event. Continuous
  focus/cursor invariants and strict post-action ordering are separate from
  transient ordering observations. No zero-flicker claim is made.
- Stateless lying AXButton contract now explicitly requires background mode to
  bypass AXPress (0 AX calls, 1 action). Auto accepts its reported AX success
  without an unsafe retry (1 AX call, 0 actions). Existing stateful checkbox lie
  verification/fallback and genuine button/checkbox exactly-once assertions pass.
  The stateless auto assertion does **not** claim that the lying control acted.

Only these three Swift files and this report were changed in this phase; earlier
staged/unstaged changes were preserved. The bundle script was executed unchanged.

## Final unlocked verification

Command: `computer-use/macos/Tests/Integration/run_all.sh --configuration release --output /tmp/tuka-final-verify`

| Check | Result |
| --- | --- |
| `swift build` / `swift build -c release` | PASS / PASS |
| `swift test` | **24/24 PASS** |
| `go test ./internal/computeragent/... ./internal/computerclient/... -gcflags="all=-N -l" -count=1 -timeout=120s` | **2/2 packages PASS** |
| BackgroundClick | **1 PASS, 0 FAIL** |
| BackgroundScroll | **6 directional cases + summary PASS, 0 FAIL** |
| OverlayProbe | **PASS, 0 FAIL**; background cursor/highlight/ripple layer checks |
| Source contracts | **3/3 PASS** |
| RedMatrix | **143 PASS, 3 FAIL**; 38.05 s internally, 38.63 s runner stage |
| Overall runner | **exit 1**; approximately 63.04 s summed stages |
| Production source audit | PASS, unchanged during run and still matching after install |
| `git diff --check` | PASS |

| Scenario | Passed / total |
| --- | --- |
| ENV | 3/3 |
| S1.1 | 5/5 |
| S1.2 | 21/21 |
| S1.3 | 3/4 |
| S2.1 | 4/4 |
| S2.2 | 18/20 |
| S2.3 | 4/4 |
| S2.4 | 2/2 |
| S3.1 | 31/31 |
| S3.2 | 4/4 |
| S4.1 | 40/40 |
| S4.2 | 8/8 |

Every matrix assertion was inspected. The three failures are:

1. `S2.2 default-false single background`: window receives down/up with clickCount=1
   and flags=0, but the view receives 0 down/up callbacks.
2. `S2.2 default-false single auto`: same observation.
3. `S1.3 all occluded operations`: aggregate of those two failures.

The earlier 108/115 run had inadvertently activated the fixture, concealing those
first-mouse failures. They are not fixed by cover restoration. No Command modifier,
fake double-click, first-mouse override on that view, automatic activation, skip,
or expected-failure conversion was introduced. Genuine native buttons, accepting
custom views, table selection, text/key input, stateful AX fallback, lifecycle,
logical/Retina capture, and all 48 scroll assertions pass.

## Focus, cursor, and window order

- **2,525 samples**, nominal 15 ms interval; maximum observed gap **35 ms**.
- **0 foreground changes, 0 physical cursor moves** across the final matrix.
  Antigravity PID 76543 remained foreground; fixture PID 3334 never became foreground.
- **23 transient target raises**, all sampled after leftMouseDown.
- **30/30 strict post-click cover checks pass; 0 persistent cover-order failures**.
  Checks execute before fixture re-occlusion for the next action, so that setup
  cannot hide a failed restoration.
- Overlay startup and all four event cases preserve focus/cursor counts.
- AXRaise restoration works in this unlocked run, but temporary mouse-down ordering
  remains observable. Sampling is not proof against changes shorter than its gaps.

The first Phase 3 accessory-launch attempt also restored the cover after all 30
clicks, including while the fixture app was foreground, but failed focus checks.
Its evidence remains in `/tmp/tuka-phase3-accessory-attempt`. The prohibited-fixture
intermediate run in `/tmp/tuka-phase3-prohibited` isolated the overlay activation.
Neither intermediate run is represented as a passing final verification.

## Safe real-app check

`mac-ctl windows --app "MITM Desktop"` succeeded and identified window 91704 as
**offscreen**. No Space switch, show, click, scroll, or other input was sent to it.
Calculator had no window; existing Tuka was also offscreen. The fallback safely
read the current Antigravity main window (92049, 1920×1080): snapshot succeeded
with 8 AX nodes. `doctor` reported Accessibility and Screen Recording enabled.
A separate 33-sample monitor observed **0 focus changes and 0 cursor moves**.
No user app contents/preferences were modified. This is a read-only real-app
check; real-world background scrolling remains **unverified**.

## Bundle and install

`./scripts/bundle-macos.sh --install` completed with **exit 0** while the installed
GUI and daemon were running. It built release binaries, signed with the existing
persistent certificate, assembled `dist/Tuka.app`, and installed `/Applications/Tuka.app`.
The Rust build reported 13 compiler warnings but no build errors.

Independent installed-bundle checks all passed:

- `/Applications/Tuka.app/Contents/MacOS/mac-ctl doctor`: exit 0,
  `screenRecording=true accessibility=true`.
- `/Applications/Tuka.app/Contents/MacOS/mac-ctl --help`: exit 0;
  **`show` and `--direction up|down|left|right` are present**.
- `codesign --verify --deep --strict /Applications/Tuka.app`: exit 0.
- Installed `tuka`, `tukad`, `mac-ctl`, and `rg` SHA-256 values match their signed
  counterparts in `dist/Tuka.app`.

Running GUI PID **66638**, daemon PID **95566**, and MCP process PID **98118**
remained unchanged. They were not killed or restarted. **Quit and reopen Tuka
normally to load the new desktop/daemon binaries; reconnect the existing MCP
client to replace its old tukad process.** Newly launched installed mac-ctl commands
already execute the new controller.

## Evidence

- [Stage results](/tmp/tuka-final-verify/summary.json)
- [All 146 assertions](/tmp/tuka-final-verify/matrix.json)
- [Matrix log and monitor trace](/tmp/tuka-final-verify/RedMatrix.log)
- [Swift tests](/tmp/tuka-final-verify/swift-test.log)
- [Go tests](/tmp/tuka-final-verify/go-test.log)
- [Real-app check](/tmp/tuka-final-verify/real-app-check.json)
- [Bundle/install log](/tmp/tuka-final-verify/bundle-install.log)
- [Installed verification and hashes](/tmp/tuka-final-verify/installed-verification.json)
- [Installed CLI help](/tmp/tuka-final-verify/installed-help.log)
