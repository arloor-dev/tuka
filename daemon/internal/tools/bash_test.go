package tools

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"testing"
	"time"

	"google.golang.org/genai"
)

func newTestBashService(t *testing.T, cfg BashServiceConfig) *BashService {
	t.Helper()
	if cfg.WorkingDirectory == "" {
		cfg.WorkingDirectory = t.TempDir()
	}
	service, err := NewBashService(cfg)
	if err != nil {
		t.Fatalf("NewBashService: %v", err)
	}
	return service
}

func TestBashRunCapturesOutputAndExitCode(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	output, err := service.Run(context.Background(), BashInput{
		Command: "printf 'hello'; printf 'problem' >&2; exit 7",
	})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if output.Stdout != "hello" || output.Stderr != "problem" || output.ExitCode != 7 {
		t.Fatalf("unexpected output: %#v", output)
	}
	if output.TimedOut || output.Truncated {
		t.Fatalf("unexpected flags: %#v", output)
	}
}

func TestBashRunUsesWorkspaceAndScrubbedEnvironment(t *testing.T) {
	if runtime.GOOS == "windows" {
		// MSYS bash rewrites Windows paths in $PWD/$HOME to POSIX mount paths
		// (/tmp/..., /c/...), so the Windows-path comparison cannot hold.
		t.Skip("MSYS bash translates workspace paths to POSIX form")
	}
	t.Setenv("DEEPSEEK_API_KEY", "must-not-leak")
	t.Setenv("OPENAI_API_KEY", "must-not-leak")
	workspace := t.TempDir()
	service := newTestBashService(t, BashServiceConfig{WorkingDirectory: workspace})
	output, err := service.Run(context.Background(), BashInput{
		Command: "printf '%s\\n%s\\n%s\\n%s' \"$PWD\" \"$HOME\" \"${DEEPSEEK_API_KEY-unset}\" \"${OPENAI_API_KEY-unset}\"",
	})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	want := workspace + "\n" + workspace + "\nunset\nunset"
	if output.Stdout != want {
		t.Fatalf("stdout = %q, want %q", output.Stdout, want)
	}
}

func TestBashRunAllowsWorkingDirectoryOutsideDefault(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("MSYS bash translates Windows paths to POSIX form")
	}
	defaultDirectory := t.TempDir()
	otherDirectory := t.TempDir()
	service := newTestBashService(t, BashServiceConfig{WorkingDirectory: defaultDirectory})
	output, err := service.Run(context.Background(), BashInput{
		Command:          "printf '%s' \"$PWD\"",
		WorkingDirectory: otherDirectory,
	})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if output.Stdout != otherDirectory {
		t.Fatalf("stdout = %q, want %q", output.Stdout, otherDirectory)
	}
}

func TestBashRunForwardsBrowserRuntimeSettings(t *testing.T) {
	t.Setenv("AGENT_BROWSER_CONTENT_BOUNDARIES", "1")
	t.Setenv("AGENT_BROWSER_EXECUTABLE_PATH", "/usr/bin/chromium")
	t.Setenv("AGENT_BROWSER_MAX_OUTPUT", "50000")
	environment := bashEnvironment(t.TempDir())
	for _, want := range []string{
		"AGENT_BROWSER_CONTENT_BOUNDARIES=1",
		"AGENT_BROWSER_EXECUTABLE_PATH=/usr/bin/chromium",
		"AGENT_BROWSER_MAX_OUTPUT=50000",
	} {
		if !slices.Contains(environment, want) {
			t.Fatalf("environment does not contain %q: %#v", want, environment)
		}
	}
}

func TestBrowserSessionNameIsStableAndScoped(t *testing.T) {
	first := browserSessionName("user-1", "session-1")
	if first != browserSessionName("user-1", "session-1") {
		t.Fatal("browser session name is not stable")
	}
	if first == browserSessionName("user-2", "session-1") || first == browserSessionName("user-1", "session-2") {
		t.Fatal("browser session name is not scoped to both user and conversation")
	}
	if strings.Contains(first, "user") || strings.Contains(first, "session") {
		t.Fatalf("browser session name exposes identifiers: %q", first)
	}
}

func TestBashRunPropagatesAndNormalizesProxyEnvironment(t *testing.T) {
	if runtime.GOOS == "windows" {
		// Windows environment variables are case-insensitive: unsetting one
		// spelling deletes the other too, so the dual-case scenario this test
		// stages cannot exist. See the Windows variant below.
		t.Skip("covered by TestBashEnvironmentNormalizesProxyVariablesWindows")
	}
	workspace := t.TempDir()
	service := newTestBashService(t, BashServiceConfig{WorkingDirectory: workspace})
	t.Setenv("HTTP_PROXY", "http://upper-proxy.test:8080")
	unsetEnv(t, "http_proxy")
	t.Setenv("https_proxy", "http://lower-proxy.test:8443")
	unsetEnv(t, "HTTPS_PROXY")
	t.Setenv("NO_PROXY", "localhost,.internal.test")
	unsetEnv(t, "no_proxy")

	output, err := service.Run(context.Background(), BashInput{
		Command: "printf '%s\\n%s\\n%s\\n%s\\n%s\\n%s' \"$HTTP_PROXY\" \"$http_proxy\" \"$HTTPS_PROXY\" \"$https_proxy\" \"$NO_PROXY\" \"$no_proxy\"",
	})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	want := strings.Join([]string{
		"http://upper-proxy.test:8080",
		"http://upper-proxy.test:8080",
		"http://lower-proxy.test:8443",
		"http://lower-proxy.test:8443",
		"localhost,.internal.test",
		"localhost,.internal.test",
	}, "\n")
	if output.Stdout != want {
		t.Fatalf("stdout = %q, want %q", output.Stdout, want)
	}
}

func unsetEnv(t *testing.T, name string) {
	t.Helper()
	previous, existed := os.LookupEnv(name)
	if err := os.Unsetenv(name); err != nil {
		t.Fatalf("unset %s: %v", name, err)
	}
	t.Cleanup(func() {
		if existed {
			_ = os.Setenv(name, previous)
		} else {
			_ = os.Unsetenv(name)
		}
	})
}

// On Windows the environment block holds proxy variables under a single
// case-insensitive slot, so Bash receives one deterministic lowercase spelling
// instead of a mirrored pair. Inspect the block directly: the WindowsApps Bash
// launcher may start WSL, which constructs a Linux environment independently
// of exec.Cmd.Env.
func TestBashEnvironmentNormalizesProxyVariablesWindows(t *testing.T) {
	if runtime.GOOS != "windows" {
		t.Skip("Windows-only environment semantics")
	}
	t.Setenv("HTTP_PROXY", "http://upper-proxy.test:8080")
	t.Setenv("https_proxy", "http://lower-proxy.test:8443")

	environment := bashEnvironment(t.TempDir())
	for _, want := range []string{
		"http_proxy=http://upper-proxy.test:8080",
		"https_proxy=http://lower-proxy.test:8443",
	} {
		if !slices.Contains(environment, want) {
			t.Fatalf("environment does not contain %q: %#v", want, environment)
		}
	}
}

func TestBashRunTimesOutProcessGroup(t *testing.T) {
	if runtime.GOOS == "windows" {
		// Windows has no process-group kill: killBashProcess terminates only the
		// shell, so the exit code reflects termination (1), not SIGKILL (-1).
		t.Skip("process-group kill semantics are Unix-only")
	}
	service := newTestBashService(t, BashServiceConfig{
		DefaultTimeout: 50 * time.Millisecond,
		MaxTimeout:     time.Second,
	})
	started := time.Now()
	output, err := service.Run(context.Background(), BashInput{Command: "sleep 10 & wait"})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if !output.TimedOut || output.ExitCode != -1 {
		t.Fatalf("unexpected output: %#v", output)
	}
	if elapsed := time.Since(started); elapsed > 2*time.Second {
		t.Fatalf("timeout took too long: %s", elapsed)
	}
}

func TestBashRunReleasesSlotWhenDetachedChildKeepsOutputOpen(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("setsid is a Unix process primitive")
	}
	if _, err := exec.LookPath("setsid"); err != nil {
		t.Skip("setsid is unavailable")
	}
	service := newTestBashService(t, BashServiceConfig{
		DefaultTimeout: 50 * time.Millisecond,
		MaxTimeout:     time.Second,
		MaxConcurrent:  1,
	})
	service.processWaitDelay = 50 * time.Millisecond
	started := time.Now()
	output, err := service.Run(context.Background(), BashInput{
		Command: "setsid sh -c 'echo $$ > detached.pid; exec sleep 10' & while [ ! -s detached.pid ]; do :; done; sleep 10",
	})
	cleanupDetachedProcess(t, service.workingDirectory, "detached.pid")
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if !output.TimedOut || time.Since(started) > time.Second {
		t.Fatalf("detached timeout output=%#v elapsed=%s", output, time.Since(started))
	}
	if got := len(service.commandSemaphore); got != 0 {
		t.Fatalf("one-shot semaphore still holds %d slot", got)
	}
	if _, err := service.Run(context.Background(), BashInput{Command: "true"}); err != nil {
		t.Fatalf("subsequent Run after detached child: %v", err)
	}
}

func cleanupDetachedProcess(t *testing.T, directory, name string) {
	t.Helper()
	data, err := os.ReadFile(directory + string(os.PathSeparator) + name)
	if err != nil {
		t.Fatalf("read detached process ID: %v", err)
	}
	pid, err := strconv.Atoi(strings.TrimSpace(string(data)))
	if err != nil {
		t.Fatalf("parse detached process ID: %v", err)
	}
	process, err := os.FindProcess(pid)
	if err == nil {
		_ = process.Kill()
	}
}

func TestBashRunTruncatesEachOutputStream(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{MaxOutputBytes: 8})
	output, err := service.Run(context.Background(), BashInput{
		Command: "printf '123456789'; printf 'abcdefghi' >&2",
	})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if output.Stdout != "12345678" || output.Stderr != "abcdefgh" || !output.Truncated {
		t.Fatalf("unexpected output: %#v", output)
	}
}

func TestBashRunRejectsInvalidInput(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	invalidTimeout := 901
	overflowingTimeout := int(^uint(0) >> 1)
	for _, input := range []BashInput{
		{},
		{Command: strings.Repeat("x", maxBashCommandBytes+1)},
		{Command: "true", TimeoutSeconds: &invalidTimeout},
		{Command: "true", TimeoutSeconds: &overflowingTimeout},
	} {
		_, err := service.Run(context.Background(), input)
		if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
			t.Fatalf("Run(%#v) error = %v, code = %q", input, err, code)
		}
	}
}

func TestBashTimeoutDefaultsAndUpperBoundary(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	if service.defaultTimeout != 3*time.Minute {
		t.Fatalf("default timeout = %s, want 3m", service.defaultTimeout)
	}
	if service.maxTimeout != 15*time.Minute {
		t.Fatalf("maximum timeout = %s, want 15m", service.maxTimeout)
	}
	upperBoundary := 900
	_, _, timeout, err := service.validateInput(BashInput{Command: "true", TimeoutSeconds: &upperBoundary})
	if err != nil {
		t.Fatalf("validateInput at upper boundary: %v", err)
	}
	if timeout != 15*time.Minute {
		t.Fatalf("validated timeout = %s, want 15m", timeout)
	}
	if service.defaultSessionTimeout != 20*time.Minute || service.maxSessionTimeout != time.Hour {
		t.Fatalf("session timeouts = %s/%s, want 20m/1h", service.defaultSessionTimeout, service.maxSessionTimeout)
	}
	if service.sessionIdleTimeout != 20*time.Minute {
		t.Fatalf("session idle timeout = %s, want 20m", service.sessionIdleTimeout)
	}
	if got := cap(service.commandSemaphore); got != 25 {
		t.Fatalf("one-shot concurrency = %d, want 25", got)
	}
	if got := cap(service.sessionSemaphore); got != 10 {
		t.Fatalf("session concurrency = %d, want 10", got)
	}
}

func TestBashConcurrencyHardLimits(t *testing.T) {
	for _, cfg := range []BashServiceConfig{
		{MaxConcurrent: 26},
		{MaxConcurrentSessions: 11},
	} {
		if _, err := NewBashService(BashServiceConfig{
			WorkingDirectory:      t.TempDir(),
			MaxConcurrent:         cfg.MaxConcurrent,
			MaxConcurrentSessions: cfg.MaxConcurrentSessions,
		}); err == nil {
			t.Fatalf("NewBashService(%#v) unexpectedly succeeded", cfg)
		}
	}
}

func TestBashSessionPipeKeepsProcessAndSeparatesIncrementalOutput(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	if runtime.GOOS == "windows" && strings.Contains(strings.ToLower(service.executable), `\windowsapps\`) {
		t.Skip("the WindowsApps WSL Bash launcher does not preserve interactive exec.Cmd pipe input")
	}
	wait := 500
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "printf 'ready:%s\\n' \"$BASHPID\"; while IFS= read -r line; do printf 'pid:%s:got:%s\\n' \"$BASHPID\" \"$line\"; printf 'err:%s\\n' \"$line\" >&2; done",
		WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	pid := terminalValueAfterPrefix(output.Stdout, "ready:")
	if output.Status != "running" || output.SessionID == "" || output.Mode != "pipe" || pid == "" || output.Output != "" {
		t.Fatalf("start output: %#v", output)
	}
	t.Cleanup(func() {
		_, _ = service.sessionAction(context.Background(), BashSessionInput{
			Action: "close", SessionID: output.SessionID, WaitMS: &wait,
		}, "owner", nil, nil)
	})

	first, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "write", SessionID: output.SessionID, Input: "first\n", WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil || !strings.Contains(first.Stdout, "pid:"+pid+":got:first") || !strings.Contains(first.Stderr, "err:first") || first.Output != "" {
		t.Fatalf("first write: output=%#v error=%v", first, err)
	}
	second, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "write", SessionID: output.SessionID, Input: "second\n", WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil || !strings.Contains(second.Stdout, "pid:"+pid+":got:second") || strings.Contains(second.Stdout, "got:first") || !strings.Contains(second.Stderr, "err:second") {
		t.Fatalf("second incremental write: output=%#v error=%v", second, err)
	}
	closed, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: output.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil || (closed.Status != "closed" && closed.Status != "closing") {
		t.Fatalf("close: output=%#v error=%v", closed, err)
	}
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorNotFound {
		t.Fatalf("read after close error = %v, code = %q", err, code)
	}
}

func TestBashSessionUsesSeparateConcurrencyPool(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{
		MaxConcurrent:         1,
		MaxConcurrentSessions: 1,
	})
	noWait := 0
	session, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	ctx, cancel := context.WithTimeout(context.Background(), time.Second)
	defer cancel()
	if _, err := service.Run(ctx, BashInput{Command: "true"}); err != nil {
		t.Fatalf("one-shot Bash was starved by persistent session: %v", err)
	}
	wait := 500
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: session.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("close session: %v", err)
	}
}

func TestBashSessionReleasesSlotWhenDetachedChildKeepsOutputOpen(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("setsid is a Unix process primitive")
	}
	if _, err := exec.LookPath("setsid"); err != nil {
		t.Skip("setsid is unavailable")
	}
	service := newTestBashService(t, BashServiceConfig{MaxConcurrentSessions: 1})
	service.processWaitDelay = 50 * time.Millisecond
	wait := 500
	session, err := service.sessionAction(context.Background(), BashSessionInput{
		Action:  "start",
		Command: "setsid sh -c 'echo $$ > session-detached.pid; exec sleep 10' & while [ ! -s session-detached.pid ]; do :; done; printf ready; sleep 10",
		WaitMS:  &wait,
	}, "owner", nil, nil)
	if err != nil || !strings.Contains(session.Stdout, "ready") {
		t.Fatalf("start detached session: output=%#v error=%v", session, err)
	}
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: session.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	cleanupDetachedProcess(t, service.workingDirectory, "session-detached.pid")
	if err != nil {
		t.Fatalf("close detached session: %v", err)
	}
	deadline := time.Now().Add(time.Second)
	for len(service.sessionSemaphore) != 0 && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if got := len(service.sessionSemaphore); got != 0 {
		t.Fatalf("session semaphore still holds %d slot", got)
	}
	second, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "true", WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil || second.Status != "completed" {
		t.Fatalf("subsequent session: output=%#v error=%v", second, err)
	}
	_, _ = service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: second.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
}

func TestBashSessionPTYMergesTerminalOutput(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("PTY sessions are unavailable on Windows")
	}
	service := newTestBashService(t, BashServiceConfig{})
	wait := 500
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Mode: "pty",
		Command: "printf 'ready\\n'; while IFS= read -r line; do printf 'got:%s\\n' \"$line\"; printf 'err:%s\\n' \"$line\" >&2; done",
		WaitMS:  &wait,
	}, "owner", nil, nil)
	if err != nil || output.Mode != "pty" || !strings.Contains(output.Output, "ready") || output.Stdout != "" || output.Stderr != "" {
		t.Fatalf("start PTY: output=%#v error=%v", output, err)
	}
	written, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "write", SessionID: output.SessionID, Input: "hello\n", WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil || !strings.Contains(written.Output, "got:hello") || !strings.Contains(written.Output, "err:hello") || written.Stdout != "" || written.Stderr != "" {
		t.Fatalf("write PTY: output=%#v error=%v", written, err)
	}
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: output.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("close PTY: %v", err)
	}
}

func TestBashSessionRejectsInvalidTransportOptions(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	rows := 24
	for _, input := range []BashSessionInput{
		{Action: "start", Command: "true", Mode: "auto"},
		{Action: "start", Command: "true", Rows: &rows},
	} {
		_, err := service.sessionAction(context.Background(), input, "owner", nil, nil)
		if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
			t.Fatalf("sessionAction(%#v) error = %v, code = %q", input, err, code)
		}
	}
}

func TestValidateSessionWaitRejectsOverflowingInteger(t *testing.T) {
	overflowing := int(^uint(0) >> 1)
	if _, err := validateSessionWait(&overflowing); err == nil {
		t.Fatal("validateSessionWait unexpectedly accepted MaxInt")
	}
}

func terminalValueAfterPrefix(output, prefix string) string {
	for _, line := range strings.Split(strings.ReplaceAll(output, "\r", ""), "\n") {
		if value, ok := strings.CutPrefix(line, prefix); ok {
			return strings.TrimSpace(value)
		}
	}
	return ""
}

func TestBashSessionTimesOutIndependently(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{
		DefaultSessionTimeout: 50 * time.Millisecond,
		MaxSessionTimeout:     time.Second,
	})
	noWait := 0
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	deadline := time.Now().Add(3 * time.Second)
	for output.Status == "running" && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
		output, err = service.sessionAction(context.Background(), BashSessionInput{
			Action: "read", SessionID: output.SessionID, WaitMS: &noWait,
		}, "owner", nil, nil)
		if err != nil {
			t.Fatalf("read session: %v", err)
		}
	}
	if output.Status != "timed_out" || !output.TimedOut {
		t.Fatalf("timeout output: %#v", output)
	}
}

func TestBashSessionClosesAfterOneIdlePeriod(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{SessionIdleTimeout: 50 * time.Millisecond})
	noWait := 0
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	time.Sleep(250 * time.Millisecond)
	output, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("read idle session: %v", err)
	}
	if output.Status != "idle_timed_out" || !output.TimedOut || !output.IdleTimedOut {
		t.Fatalf("idle timeout output: %#v", output)
	}
}

func TestBashSessionReturnsFinalOutputWhenProcessExits(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	noWait := 0
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 0.05; printf 'final-out\\n'; printf 'final-err\\n' >&2; exit 7", WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("start completed session: %v", err)
	}
	if output.Status != "running" || output.SessionID == "" {
		t.Fatalf("initial session output: %#v", output)
	}
	wait := 1000
	output, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("read completed session: %v", err)
	}
	if output.Status != "completed" || output.ExitCode != 7 || output.Stdout != "final-out\n" || output.Stderr != "final-err\n" {
		t.Fatalf("completed session output: %#v", output)
	}
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: output.SessionID, WaitMS: &wait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("close completed session: %v", err)
	}
}

func TestBashSessionIsScopedToOwner(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	noWait := 0
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &noWait,
	}, "another-owner", nil, nil)
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorNotFound {
		t.Fatalf("cross-owner lookup error = %v, code = %q", err, code)
	}
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: output.SessionID, WaitMS: &noWait,
	}, "owner", nil, nil)
	if err != nil {
		t.Fatalf("close session: %v", err)
	}
}

func TestEndRunKillsNonPersistedSession(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	noWait := 0
	owner := browserSessionName("user", "sess")
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait,
	}, owner, nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	service.EndRun("user", "sess")
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &noWait,
	}, owner, nil, nil)
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorNotFound {
		t.Fatalf("read after EndRun error = %v, code = %q", err, code)
	}
	if got := len(service.sessionSemaphore); got != 0 {
		t.Fatalf("session slot still held after EndRun: %d", got)
	}
}

func TestEndRunKeepsPersistedRunningSession(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	noWait := 0
	owner := browserSessionName("user", "sess")
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait, Persist: true,
	}, owner, nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	if !output.Persist || output.Status != "running" {
		t.Fatalf("persisted start output: %#v", output)
	}
	service.EndRun("user", "sess")
	kept, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &noWait,
	}, owner, nil, nil)
	if err != nil || kept.Status != "running" || !kept.Persist {
		t.Fatalf("persisted session after EndRun: output=%#v error=%v", kept, err)
	}
	if _, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: output.SessionID, WaitMS: &noWait,
	}, owner, nil, nil); err != nil {
		t.Fatalf("close persisted session: %v", err)
	}
}

func TestEndRunLatchesPersistOnWrite(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	noWait := 0
	owner := browserSessionName("user", "sess")
	output, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &noWait,
	}, owner, nil, nil)
	if err != nil {
		t.Fatalf("start session: %v", err)
	}
	written, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "write", SessionID: output.SessionID, Input: "\n", WaitMS: &noWait, Persist: true,
	}, owner, nil, nil)
	if err != nil || !written.Persist {
		t.Fatalf("write persist: output=%#v error=%v", written, err)
	}
	service.EndRun("user", "sess")
	kept, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: output.SessionID, WaitMS: &noWait,
	}, owner, nil, nil)
	if err != nil || kept.Status != "running" {
		t.Fatalf("latched persist after EndRun: output=%#v error=%v", kept, err)
	}
	if _, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "close", SessionID: output.SessionID, WaitMS: &noWait,
	}, owner, nil, nil); err != nil {
		t.Fatalf("close latched session: %v", err)
	}
}

func TestEndRunDropsCompletedSessionAndIgnoresOtherOwners(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{MaxConcurrentSessions: 2})
	wait := 1000
	owner := browserSessionName("user", "sess")
	other := browserSessionName("user", "other")
	completed, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "true", WaitMS: &wait,
	}, owner, nil, nil)
	if err != nil {
		t.Fatalf("start completed session: %v", err)
	}
	alive, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "start", Command: "sleep 10", WaitMS: &wait,
	}, other, nil, nil)
	if err != nil {
		t.Fatalf("start other session: %v", err)
	}
	t.Cleanup(func() {
		_, _ = service.sessionAction(context.Background(), BashSessionInput{
			Action: "close", SessionID: alive.SessionID,
		}, other, nil, nil)
	})
	service.EndRun("user", "sess")
	_, err = service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: completed.SessionID, WaitMS: &wait,
	}, owner, nil, nil)
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorNotFound {
		t.Fatalf("completed session after EndRun error = %v, code = %q", err, code)
	}
	kept, err := service.sessionAction(context.Background(), BashSessionInput{
		Action: "read", SessionID: alive.SessionID, WaitMS: &wait,
	}, other, nil, nil)
	if err != nil || kept.Status != "running" {
		t.Fatalf("other owner after EndRun: output=%#v error=%v", kept, err)
	}
}

func TestNewBashServiceValidatesOptionalSandboxAsAPair(t *testing.T) {
	workspace := t.TempDir()
	denied := t.TempDir()
	for _, cfg := range []BashServiceConfig{
		{WorkingDirectory: workspace, DeniedDirectories: []string{denied}},
		{WorkingDirectory: workspace, SandboxExecutable: os.Args[0]},
		{WorkingDirectory: workspace, SandboxExecutable: os.Args[0], DeniedDirectories: []string{""}},
	} {
		if _, err := NewBashService(cfg); err == nil {
			t.Fatalf("NewBashService(%#v) unexpectedly succeeded", cfg)
		}
	}
	service, err := NewBashService(BashServiceConfig{
		WorkingDirectory:  workspace,
		SandboxExecutable: os.Args[0],
		DeniedDirectories: []string{denied},
	})
	if err != nil {
		t.Fatalf("NewBashService with sandbox: %v", err)
	}
	if service.sandboxExecutable == "" || len(service.deniedDirectories) != 1 {
		t.Fatalf("sandbox configuration not retained: %#v", service)
	}
}

func TestBashCommandPassesPerUserAllowedDirectories(t *testing.T) {
	workspace := t.TempDir()
	denied := t.TempDir()
	userDirectory := filepath.Join(denied, "users", "u1")
	service, err := NewBashService(BashServiceConfig{
		WorkingDirectory:  workspace,
		SandboxExecutable: os.Args[0],
		DeniedDirectories: []string{denied},
		AllowedDirectoriesForUser: func(userID string) []string {
			if userID == "alice@example.com" {
				return []string{userDirectory}
			}
			return nil
		},
	})
	if err != nil {
		t.Fatalf("NewBashService: %v", err)
	}

	withAllow := service.command("true", workspace, nil, service.allowedDirectories("alice@example.com"))
	joined := strings.Join(withAllow.Args, " ")
	if !strings.Contains(joined, "--allow-dir "+userDirectory) {
		t.Fatalf("sandbox arguments missing --allow-dir: %q", joined)
	}
	withoutAllow := service.command("true", workspace, nil, service.allowedDirectories("bob@example.com"))
	if strings.Contains(strings.Join(withoutAllow.Args, " "), "--allow-dir") {
		t.Fatalf("unexpected --allow-dir for another user: %q", withoutAllow.Args)
	}
}

func TestBashRunHonorsCallerCancellation(t *testing.T) {
	service := newTestBashService(t, BashServiceConfig{})
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := service.Run(ctx, BashInput{Command: "true"})
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("Run error = %v, want context cancellation", err)
	}
}

func TestNewBashTool(t *testing.T) {
	tool, err := NewBashTool(BashServiceConfig{WorkingDirectory: t.TempDir()})
	if err != nil {
		t.Fatalf("NewBashTool: %v", err)
	}
	if tool.Name() != "bash" {
		t.Fatalf("tool name = %q", tool.Name())
	}
	if tool.IsLongRunning() {
		t.Fatal("one-shot bash tool must not use ADK long-running semantics")
	}
}

func TestNewBashToolsIncludesPersistentSession(t *testing.T) {
	_, tools, err := NewBashTools(BashServiceConfig{WorkingDirectory: t.TempDir()})
	if err != nil {
		t.Fatalf("NewBashTools: %v", err)
	}
	if len(tools) != 2 || tools[0].Name() != "bash" || tools[1].Name() != "bash_session" {
		t.Fatalf("unexpected tools: %#v", tools)
	}
	if tools[0].IsLongRunning() || tools[1].IsLongRunning() {
		t.Fatalf("persistent sessions must use ordinary ADK calls: bash=%t bash_session=%t", tools[0].IsLongRunning(), tools[1].IsLongRunning())
	}
	declarer, ok := tools[1].(interface {
		Declaration() *genai.FunctionDeclaration
	})
	if !ok {
		t.Fatal("bash_session does not expose a function declaration")
	}
	description := declarer.Declaration().Description
	for _, required := range []string{
		"Prefer mode=pipe",
		"Use mode=pty only when the command actually requires TTY semantics",
		"serves only the current user turn",
		"when the turn ends, is cancelled, or times out",
		"persist=true",
		"explicitly asks to preserve it across later turns",
		"include its session_id, and offer to close it",
		"lasts at most one hour",
		"after twenty minutes without a write, read, or close action",
	} {
		if !strings.Contains(description, required) {
			t.Fatalf("bash_session description is missing policy %q: %q", required, description)
		}
	}
	schema, err := json.Marshal(declarer.Declaration().ParametersJsonSchema)
	if err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(string(schema), "from 1 to 3600; defaults to 1200") {
		t.Fatalf("bash_session timeout schema does not match service limits: %s", schema)
	}
	if !strings.Contains(string(schema), "persist") {
		t.Fatalf("bash_session schema is missing persist: %s", schema)
	}
}

func TestNewBashServiceRejectsFileAsWorkspace(t *testing.T) {
	file, err := os.CreateTemp(t.TempDir(), "workspace")
	if err != nil {
		t.Fatal(err)
	}
	if err := file.Close(); err != nil {
		t.Fatal(err)
	}
	_, err = NewBashService(BashServiceConfig{WorkingDirectory: file.Name()})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
		t.Fatalf("error = %v, code = %q", err, code)
	}
}

func TestLocalBashPreservesDeveloperEnvironmentAndAllProxy(t *testing.T) {
	t.Setenv("HOME", "/local-developer-home")
	t.Setenv("GOPATH", "/local-go")
	t.Setenv("ALL_PROXY", "socks5://127.0.0.1:9999")
	t.Setenv("all_proxy", "socks5://127.0.0.1:9999")
	t.Setenv("OPENAI_API_KEY", "must-not-leak")
	service := newTestBashService(t, BashServiceConfig{LocalEnvironment: true})
	output, err := service.Run(context.Background(), BashInput{Command: `printf '%s|%s|%s|%s' "$HOME" "$GOPATH" "$ALL_PROXY" "${OPENAI_API_KEY-unset}"`})
	if err != nil {
		t.Fatal(err)
	}
	if output.Stdout != "/local-developer-home|/local-go|socks5://127.0.0.1:9999|unset" {
		t.Fatalf("local environment: %q", output.Stdout)
	}
}
