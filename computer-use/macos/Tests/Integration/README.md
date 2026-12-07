# macOS integration matrix

Run from any directory:

```sh
computer-use/macos/Tests/Integration/run_all.sh --output /tmp/tuka-red-report
# Select the freshly rebuilt release binary:
computer-use/macos/Tests/Integration/run_all.sh --configuration release --output /tmp/tuka-red-release
```

The runner always builds **both** configurations from the current tree, runs all
Swift tests and both Go packages (with `-gcflags="all=-N -l"`), then runs the two
existing integration tests and the new matrix. It continues after failures and
returns nonzero for RED assertions. It records source/binary SHA-256 identities,
per-suite logs, durations, and machine-readable assertions. It never installs the
binary or edits production code.

Accessibility and Screen Recording must already be authorized. The host does not
request permissions. Keep the desktop idle during invariant measurements; mouse
or focus changes caused by another user/process are failures of the observation,
not automatically proof of a controller bug. The trace includes timestamps and
the in-flight command. Mos and Natural Scrolling are verified, never changed.

`RedMatrix.swift` uses an inactive, nonactivating 600×440 native host and opaque
cover. It re-establishes occlusion between actions if a previous action raised the
target, retaining the violation. A separate status-item process has never created
a normal window. Hidden/minimized/orderOut preconditions are asserted. Every input
assertion checks host control state or received events, not just `ok` output.
The default NSButton is not overridden: on this macOS it accepts first mouse;
separate default-false and explicit-true custom NSViews test both policies.

The grid tests all directions and amounts 1/5/120/300/**400**, covering both the
request and original plan. Every case creates fresh native scroll views so a
previous view's asynchronous scrolling cannot contaminate the next case. Exact
received pixel deltas, phases and coordinates are distinct from native content
movement; AppKit animation/scroll policy can make the latter differ. The GPUI
consumer uses `window.frame.height - event.locationInWindow.y` and records all
precise deltas/phases. Its tests use asymmetric top and bottom positions.

A separate queue samples frontmost PID, cursor and relative window ordering every
15 ms, recording the actual largest sampling gap (macOS scheduling is not real
time). Z-order assertions compare against windows that were ahead of the target.
The overlay test launches the actual CLI and sends background/foreground click,
scroll and status events through stdin. `OverlayRenderingProbe.swift` additionally
executes layer-state assertions against temporary concatenations of the unchanged
current production sources; it does not claim compositor pixel verification.

The suite deliberately does not synthesize physical modifier keys or activate
user applications. The Swift source-state test and source audit detect nonprivate
CGEvent sources. The Go prompt test requires an explicit restore-before-activate
prohibition for invisible windows. S3.3 activation latency and the plan's S4.1
foreground/background comparison are not exercised because they would deliberately
switch foreground focus. S4.3 performs a read-only `windows --app` preflight
(default `MITM Desktop`, override with `--real-app`); it never sends input to a real
user app. An unavailable/offscreen real target is reported as unverified, not PASS.

Each command has a deadline, the matrix has a 58-second watchdog, and the runner
kills only process groups it created on failure, timeout or interrupt. Scratch
files, snapshot caches, helper executables, PNGs, status items and windows are
removed; logs/results remain in the output directory. Native AppKit and the full
40-case scroll matrix make the UI suite take roughly 40–45 seconds on this machine,
longer than the requested 15–30 second target. Build/unit-test time is additional.


Phase 2 implementation and exact remaining failures are in [GREEN_REPORT.md](GREEN_REPORT.md).
The report name does not imply the suite is green. The final measured runner takes about
62 seconds; its matrix takes about 45 seconds, exceeding the requested 20–35 second target.

For independent first-mouse/ordering and native-scroll experiments, add `--investigate`.
`PointerDeliveryProbe.swift` tests only its own fresh windows and records rejected
Command/fake-double-click alternatives. `ScrollInterpretation.swift` compares in-process
AppKit delivery (bypassing Mos) with PID delivery and logs raw scroll fields.
These diagnostics add runtime and do not replace the strict matrix assertions.

The tray fixture now implements actual status-item/reopen behavior and waits until ready.
Lifecycle tests call `show`; genuine and lying stateful controls supplement the original
stateless liar. Private-source tests check the allocated runtime state ID, not the -1
allocation-request constant. Retina fallback has a unit regression that removes its
source PNG before encoding the returned image.

## Fullscreen and other-Space probe

Run the production cross-Space assertions against the freshly built release controller:

```sh
computer-use/macos/Tests/Integration/run_all.sh --cross-space --configuration release \
  --cross-space-isolated --cross-space-mitm 91704 --output /tmp/tuka-cross-space-evidence
```

Start with an unlocked desktop, Accessibility and Screen Recording authorized,
and a native fullscreen window on the main display. Keep the mouse and
foreground idle. The runner records the initial foreground PID, window ID and
Space ID. It exits with a precondition error when it cannot establish the
necessary window placement. Add `--cross-space-isolated` to have the test create
its own AppKit fullscreen Space and restore the original foreground and Space
when it finishes. The suite intentionally switches Spaces during the activation
control and, in the default mode, to create the disposable keyboard guard.

`CrossSpaceFixture.swift` owns native AppKit controls, an overlapping window,
both first-mouse policies and a pixel-scroll consumer. `CrossSpaceProbe.swift`
runs the built CLI for verified fill, row selection, checkbox click, scroll
and all blocked inputs. It compares exit status, underlying receiver state and
visual changes. Add `--cross-space-diagnostics` to rerun the phase 1 lower-level
AX and PID experiments using the same built `MacCtlCore` objects. The test explicitly verifies the target is off-screen and
`mac-ctl windows` reports `[other-space]`. It records cold AX discovery and any
desktop priming separately. The keyboard guard has a disposable key window
and records and discards any received keys. User apps are excluded from
keyboard dispatch.

Every input row includes the application state and received event deltas,
a 15 ms target-cadence trace, a snapshot, the production screenshot capture
method, and a separate direct `screencapture -l` read. Resolved active PID and
raw AX focused PID are both recorded. The trace includes the observed gaps,
WindowServer visibility and Space ID, cursor position and relative
layer-zero window order. An off-screen cover provides a reference when its
relative order is available. The PNGs are decoded and hashed by region in
memory. Immediate and settled reads let the output distinguish event delivery
from rendered changes and delayed refresh.

`--cross-space-cycles 2` is the default. The first cycle also checks that
default `show` reports other-Space after hidden/minimized restoration. It
recreates each initial state before running `show --no-restore-focus`. Both
cycles assert the returned `previousPid`, live foreground, normal window
geometry at and before return, and successful restoration.

Use `--cross-space-mitm WID` to check an exact MITM Desktop window. The default
production suite verifies the AX tree exposes no scroll area/bar and expects
the CLI to reject scrolling. The optional phase 1 diagnostic can measure raw
scroll delivery after its fixture safety check passes. For that reversible
test, add `--cross-space-diagnostics` and visually verify the Stub
rules modal is already open, locate a point inside the left rules list away
from its controls, and verify whether the list is at its top or bottom
edge. Pass that point in window-relative logical coordinates via
`--cross-space-mitm-scroll RX RY` and the starting edge via
`--cross-space-mitm-edge top|bottom`. The bottom-edge variant primes with an
upward scroll and returns to the original bottom after the down/up test.
The probe compares the sidebar and selected-rule detail crops. It never
clicks the real app. Any pre-existing snapshot cache for the real target is
restored after the test. The result keeps AX node fingerprints, coordinates,
pixel hashes and the capture methods without keeping rule text or images.

The runner removes its fixture processes, windows, images, fixture state and
scratch binaries. A separate recovery pass checks the original PID, window
and Space after group cleanup. The requested output directory keeps the
JSON trace, compile/run logs, source contracts and source/binary identities.
An exit of zero means the production assertions and focus restoration
succeeded. An unsupported diagnostic action or ineffective raw dispatch is
recorded as a measurement in `cross-space.json`. See [CROSS_SPACE_REPORT.md](CROSS_SPACE_REPORT.md) for the
observed results and the proposed production boundaries.
