package tools

import (
	"context"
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
)

func newTestShellService(t *testing.T, cfg ShellServiceConfig) *ShellService {
	t.Helper()
	if cfg.WorkingDirectory == "" {
		cfg.WorkingDirectory = t.TempDir()
	}
	service, err := NewShellService(cfg)
	if err != nil {
		t.Fatalf("NewShellService: %v", err)
	}
	return service
}

func TestResolveShellUnixFallbackChain(t *testing.T) {
	cases := []struct {
		name      string
		goos      string
		available map[string]string
		wantPath  string
		wantKind  shellKind
		wantLabel string
	}{
		{
			name:      "prefers zsh when present",
			goos:      "darwin",
			available: map[string]string{"bash": "/bin/bash", "zsh": "/bin/zsh", "sh": "/bin/sh"},
			wantPath:  "/bin/zsh",
			wantKind:  shellKindZsh,
			wantLabel: "zsh",
		},
		{
			name:      "falls back to bash when zsh is absent",
			goos:      "darwin",
			available: map[string]string{"bash": "/bin/bash", "sh": "/bin/sh"},
			wantPath:  "/bin/bash",
			wantKind:  shellKindBash,
			wantLabel: "bash",
		},
		{
			name:      "falls back to sh when zsh and bash are absent",
			goos:      "darwin",
			available: map[string]string{"sh": "/bin/sh"},
			wantPath:  "/bin/sh",
			wantKind:  shellKindSh,
			wantLabel: "sh",
		},
		{
			name:      "prefers bash when present",
			goos:      "linux",
			available: map[string]string{"bash": "/bin/bash", "zsh": "/bin/zsh", "sh": "/bin/sh"},
			wantPath:  "/bin/bash",
			wantKind:  shellKindBash,
			wantLabel: "bash",
		},
		{
			name:      "falls back to zsh when bash is absent",
			goos:      "linux",
			available: map[string]string{"zsh": "/bin/zsh", "sh": "/bin/sh"},
			wantPath:  "/bin/zsh",
			wantKind:  shellKindZsh,
			wantLabel: "zsh",
		},
		{
			name:      "falls back to sh when bash and zsh are absent",
			goos:      "linux",
			available: map[string]string{"sh": "/bin/sh"},
			wantPath:  "/bin/sh",
			wantKind:  shellKindSh,
			wantLabel: "sh",
		},
	}

	for _, tc := range cases {
		t.Run(tc.goos+"/"+tc.name, func(t *testing.T) {
			lookPath := func(name string) (string, error) {
				if p, ok := tc.available[name]; ok {
					return p, nil
				}
				return "", exec.ErrNotFound
			}
			gotPath, gotKind, gotLabel, err := resolveShell(tc.goos, "", lookPath, nil)
			if err != nil {
				t.Fatalf("resolveShell: %v", err)
			}
			if gotPath != tc.wantPath || gotKind != tc.wantKind || gotLabel != tc.wantLabel {
				t.Fatalf("resolveShell = (%q, %q, %q), want (%q, %q, %q)",
					gotPath, gotKind, gotLabel, tc.wantPath, tc.wantKind, tc.wantLabel)
			}
		})
	}
}

func TestResolveShellWindowsFallbackChain(t *testing.T) {
	cases := []struct {
		name      string
		available map[string]string
		comSpec   string
		wantPath  string
		wantKind  shellKind
		wantLabel string
	}{
		{
			name: "prefers pwsh when present",
			available: map[string]string{
				"pwsh":       `C:\Program Files\PowerShell\7\pwsh.exe`,
				"powershell": `C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe`,
				"cmd":        `C:\Windows\System32\cmd.exe`,
			},
			wantPath:  `C:\Program Files\PowerShell\7\pwsh.exe`,
			wantKind:  shellKindPowerShell,
			wantLabel: "pwsh",
		},
		{
			name: "falls back to powershell when pwsh is absent",
			available: map[string]string{
				"powershell": `C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe`,
				"cmd":        `C:\Windows\System32\cmd.exe`,
			},
			wantPath:  `C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe`,
			wantKind:  shellKindPowerShell,
			wantLabel: "powershell",
		},
		{
			name: "falls back to cmd when powershell is absent",
			available: map[string]string{
				"cmd": `C:\Windows\System32\cmd.exe`,
			},
			wantPath:  `C:\Windows\System32\cmd.exe`,
			wantKind:  shellKindCmd,
			wantLabel: "cmd",
		},
		{
			name: "falls back to ComSpec when cmd is not on PATH",
			available: map[string]string{
				`C:\Windows\System32\cmd.exe`: `C:\Windows\System32\cmd.exe`,
			},
			comSpec:   `C:\Windows\System32\cmd.exe`,
			wantPath:  `C:\Windows\System32\cmd.exe`,
			wantKind:  shellKindCmd,
			wantLabel: "cmd",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			lookPath := func(name string) (string, error) {
				if p, ok := tc.available[name]; ok {
					return p, nil
				}
				return "", exec.ErrNotFound
			}
			getenv := func(key string) string {
				if key == "ComSpec" {
					return tc.comSpec
				}
				return ""
			}
			gotPath, gotKind, gotLabel, err := resolveShell("windows", "", lookPath, getenv)
			if err != nil {
				t.Fatalf("resolveShell: %v", err)
			}
			if gotPath != tc.wantPath || gotKind != tc.wantKind || gotLabel != tc.wantLabel {
				t.Fatalf("resolveShell = (%q, %q, %q), want (%q, %q, %q)",
					gotPath, gotKind, gotLabel, tc.wantPath, tc.wantKind, tc.wantLabel)
			}
		})
	}
}

func TestShellArgumentsPerKind(t *testing.T) {
	if got := shellArguments(shellKindBash, "echo hi"); !slices.Equal(got, []string{"--noprofile", "--norc", "-c", "umask 077\necho hi"}) {
		t.Fatalf("bash args = %#v", got)
	}
	if got := shellArguments(shellKindZsh, "echo hi"); !slices.Equal(got, []string{"--no-rcs", "-c", "umask 077\necho hi"}) {
		t.Fatalf("zsh args = %#v", got)
	}
	if got := shellArguments(shellKindSh, "echo hi"); !slices.Equal(got, []string{"-c", "umask 077\necho hi"}) {
		t.Fatalf("sh args = %#v", got)
	}
	if got := shellArguments(shellKindPowerShell, "Write-Output hi"); !slices.Equal(got, []string{"-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Write-Output hi"}) {
		t.Fatalf("powershell args = %#v", got)
	}
	if got := shellArguments(shellKindCmd, "echo hi"); !slices.Equal(got, []string{"/d", "/s", "/c", "echo hi"}) {
		t.Fatalf("cmd args = %#v", got)
	}
}

func TestShellRunSupportsZshAndShExplicitly(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX shell invocation test is Unix-only")
	}
	for _, exe := range []string{"zsh", "sh"} {
		if _, err := exec.LookPath(exe); err != nil {
			continue
		}
		t.Run(exe, func(t *testing.T) {
			service := newTestShellService(t, ShellServiceConfig{Executable: exe})
			output, err := service.Run(context.Background(), ShellInput{
				Command: "printf 'ok:%s' '123'",
			})
			if err != nil {
				t.Fatalf("Run(%s): %v", exe, err)
			}
			if output.Stdout != "ok:123" || output.ExitCode != 0 {
				t.Fatalf("Run(%s) output = %#v", exe, output)
			}
		})
	}
}

func TestShellRunCapturesOutputAndExitCode(t *testing.T) {
	service := newTestShellService(t, ShellServiceConfig{})
	command := "printf 'hello'; printf 'problem' >&2; exit 7"
	if runtime.GOOS == "windows" && service.shellKind == shellKindPowerShell {
		command = "[Console]::Out.Write('hello'); [Console]::Error.Write('problem'); exit 7"
	} else if runtime.GOOS == "windows" && service.shellKind == shellKindCmd {
		command = "<nul set /p=hello & (<nul set /p=problem 1>&2) & exit /b 7"
	}
	output, err := service.Run(context.Background(), ShellInput{
		Command: command,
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

func TestShellRunUsesWorkspaceAndScrubbedEnvironment(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX path/env syntax test is Unix-only")
	}
	t.Setenv("DEEPSEEK_API_KEY", "must-not-leak")
	t.Setenv("OPENAI_API_KEY", "must-not-leak")
	workspace := t.TempDir()
	service := newTestShellService(t, ShellServiceConfig{WorkingDirectory: workspace})
	output, err := service.Run(context.Background(), ShellInput{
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

func TestShellRunAllowsWorkingDirectoryOutsideDefault(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX PWD syntax test is Unix-only")
	}
	defaultDirectory := t.TempDir()
	otherDirectory := t.TempDir()
	service := newTestShellService(t, ShellServiceConfig{WorkingDirectory: defaultDirectory})
	output, err := service.Run(context.Background(), ShellInput{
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

func TestShellRunForwardsBrowserRuntimeSettings(t *testing.T) {
	t.Setenv("AGENT_BROWSER_CONTENT_BOUNDARIES", "1")
	t.Setenv("AGENT_BROWSER_EXECUTABLE_PATH", "/usr/bin/chromium")
	t.Setenv("AGENT_BROWSER_MAX_OUTPUT", "50000")
	environment := shellEnvironment(t.TempDir())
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

func TestShellRunPropagatesAndNormalizesProxyEnvironment(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("covered by TestShellEnvironmentNormalizesProxyVariablesWindows")
	}
	workspace := t.TempDir()
	service := newTestShellService(t, ShellServiceConfig{WorkingDirectory: workspace})
	t.Setenv("HTTP_PROXY", "http://upper-proxy.test:8080")
	unsetEnv(t, "http_proxy")
	t.Setenv("https_proxy", "http://lower-proxy.test:8443")
	unsetEnv(t, "HTTPS_PROXY")
	t.Setenv("NO_PROXY", "localhost,.internal.test")
	unsetEnv(t, "no_proxy")

	output, err := service.Run(context.Background(), ShellInput{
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

func TestShellEnvironmentNormalizesProxyVariablesWindows(t *testing.T) {
	envMap := map[string]string{
		"HTTP_PROXY":     "http://upper-proxy.test:8080",
		"https_proxy":    "http://lower-proxy.test:8443",
		"SystemRoot":     `C:\Windows`,
		"OPENAI_API_KEY": "must-not-leak",
	}
	environment := shellEnvironmentForOS("windows", `C:\work`, false, func(k string) (string, bool) {
		v, ok := envMap[k]
		return v, ok
	})
	for _, want := range []string{
		"http_proxy=http://upper-proxy.test:8080",
		"https_proxy=http://lower-proxy.test:8443",
		`SystemRoot=C:\Windows`,
	} {
		if !slices.Contains(environment, want) {
			t.Fatalf("environment does not contain %q: %#v", want, environment)
		}
	}
	for _, entry := range environment {
		if strings.HasPrefix(entry, "OPENAI_API_KEY=") || strings.HasPrefix(entry, "HTTP_PROXY=") {
			t.Fatalf("unexpected entry %q in Windows environment: %#v", entry, environment)
		}
	}
}

func TestShellRunTimesOutProcessGroup(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("process-group kill semantics are Unix-only")
	}
	service := newTestShellService(t, ShellServiceConfig{
		DefaultTimeout: 50 * time.Millisecond,
		MaxTimeout:     time.Second,
	})
	started := time.Now()
	// A shell waiting on a killed background job can exit successfully before
	// SIGKILL reaches it. Keep the group leader blocked in sleep instead.
	output, err := service.Run(context.Background(), ShellInput{Command: "sleep 10 & exec sleep 10"})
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

func TestShellRunReleasesSlotWhenDetachedChildKeepsOutputOpen(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("setsid is a Unix process primitive")
	}
	if _, err := exec.LookPath("setsid"); err != nil {
		t.Skip("setsid is unavailable")
	}
	service := newTestShellService(t, ShellServiceConfig{
		DefaultTimeout: 50 * time.Millisecond,
		MaxTimeout:     time.Second,
		MaxConcurrent:  1,
	})
	service.processWaitDelay = 50 * time.Millisecond
	started := time.Now()
	output, err := service.Run(context.Background(), ShellInput{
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
	if _, err := service.Run(context.Background(), ShellInput{Command: "true"}); err != nil {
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

func TestShellRunTruncatesEachOutputStream(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX printf redirection test is Unix-only")
	}
	service := newTestShellService(t, ShellServiceConfig{MaxOutputBytes: 8})
	output, err := service.Run(context.Background(), ShellInput{
		Command: "printf '123456789'; printf 'abcdefghi' >&2",
	})
	if err != nil {
		t.Fatalf("Run: %v", err)
	}
	if output.Stdout != "12345678" || output.Stderr != "abcdefgh" || !output.Truncated {
		t.Fatalf("unexpected output: %#v", output)
	}
}

func TestShellRunRejectsInvalidInput(t *testing.T) {
	service := newTestShellService(t, ShellServiceConfig{})
	invalidTimeout := 901
	overflowingTimeout := int(^uint(0) >> 1)
	for _, input := range []ShellInput{
		{},
		{Command: strings.Repeat("x", maxShellCommandBytes+1)},
		{Command: "true", TimeoutSeconds: &invalidTimeout},
		{Command: "true", TimeoutSeconds: &overflowingTimeout},
	} {
		_, err := service.Run(context.Background(), input)
		if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
			t.Fatalf("Run(%#v) error = %v, code = %q", input, err, code)
		}
	}
}

func TestShellTimeoutDefaultsAndUpperBoundary(t *testing.T) {
	service := newTestShellService(t, ShellServiceConfig{})
	if service.defaultTimeout != 3*time.Minute {
		t.Fatalf("default timeout = %s, want 3m", service.defaultTimeout)
	}
	if service.maxTimeout != 15*time.Minute {
		t.Fatalf("maximum timeout = %s, want 15m", service.maxTimeout)
	}
	upperBoundary := 900
	_, _, timeout, err := service.validateInput(ShellInput{Command: "true", TimeoutSeconds: &upperBoundary})
	if err != nil {
		t.Fatalf("validateInput at upper boundary: %v", err)
	}
	if timeout != 15*time.Minute {
		t.Fatalf("validated timeout = %s, want 15m", timeout)
	}
	if got := cap(service.commandSemaphore); got != 25 {
		t.Fatalf("one-shot concurrency = %d, want 25", got)
	}
}

func TestShellConcurrencyHardLimits(t *testing.T) {
	if _, err := NewShellService(ShellServiceConfig{
		WorkingDirectory: t.TempDir(),
		MaxConcurrent:    26,
	}); err == nil {
		t.Fatal("NewShellService with MaxConcurrent=26 unexpectedly succeeded")
	}
}

func TestShellCommandPassesPerUserAllowedDirectories(t *testing.T) {
	workspace := t.TempDir()
	denied := t.TempDir()
	userDirectory := filepath.Join(denied, "users", "u1")
	service, err := NewShellService(ShellServiceConfig{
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
		t.Fatalf("NewShellService: %v", err)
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

func TestShellRunHonorsCallerCancellation(t *testing.T) {
	service := newTestShellService(t, ShellServiceConfig{})
	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := service.Run(ctx, ShellInput{Command: "true"})
	if !errors.Is(err, context.Canceled) {
		t.Fatalf("Run error = %v, want context cancellation", err)
	}
}

func TestNewShellTool(t *testing.T) {
	tool, err := NewShellTool(ShellServiceConfig{WorkingDirectory: t.TempDir()})
	if err != nil {
		t.Fatalf("NewShellTool: %v", err)
	}
	if tool.Name() != "shell" {
		t.Fatalf("tool name = %q, want shell", tool.Name())
	}
	if tool.IsLongRunning() {
		t.Fatal("one-shot shell tool must not use ADK long-running semantics")
	}
}

func TestNewShellServiceRejectsFileAsWorkspace(t *testing.T) {
	file, err := os.CreateTemp(t.TempDir(), "workspace")
	if err != nil {
		t.Fatal(err)
	}
	if err := file.Close(); err != nil {
		t.Fatal(err)
	}
	_, err = NewShellService(ShellServiceConfig{WorkingDirectory: file.Name()})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorInvalidArgument {
		t.Fatalf("error = %v, code = %q", err, code)
	}
}

func TestLocalShellPreservesDeveloperEnvironmentAndAllProxy(t *testing.T) {
	if runtime.GOOS == "windows" {
		t.Skip("POSIX env syntax test is Unix-only")
	}
	t.Setenv("HOME", "/local-developer-home")
	t.Setenv("GOPATH", "/local-go")
	t.Setenv("JAVA_HOME", "/opt/homebrew/opt/openjdk@17")
	t.Setenv("ALL_PROXY", "socks5://127.0.0.1:9999")
	t.Setenv("all_proxy", "socks5://127.0.0.1:9999")
	t.Setenv("OPENAI_API_KEY", "must-not-leak")
	t.Setenv("TUKA_DAEMON_TOKEN", "must-not-leak")
	service := newTestShellService(t, ShellServiceConfig{LocalEnvironment: true})
	output, err := service.Run(context.Background(), ShellInput{Command: `printf '%s|%s|%s|%s|%s|%s' "$HOME" "$GOPATH" "$JAVA_HOME" "$ALL_PROXY" "${OPENAI_API_KEY-unset}" "${TUKA_DAEMON_TOKEN-unset}"`})
	if err != nil {
		t.Fatal(err)
	}
	if output.Stdout != "/local-developer-home|/local-go|/opt/homebrew/opt/openjdk@17|socks5://127.0.0.1:9999|unset|unset" {
		t.Fatalf("local environment: %q", output.Stdout)
	}
}

func TestLocalShellEnvironmentWindowsPreservesDevVarsAndAvoidsBogusHome(t *testing.T) {
	base := []string{
		`USERPROFILE=C:\Users\alice`,
		`ProgramData=C:\ProgramData`,
		`JAVA_HOME=C:\Program Files\Java\jdk-21`,
		`NVM_SYMLINK=C:\Program Files\nodejs`,
		`Path=C:\Program Files\nodejs;C:\Users\alice\AppData\Roaming\npm;C:\Windows\System32`,
		`HTTP_PROXY=http://127.0.0.1:7890`,
		`OPENAI_API_KEY=must-not-leak`,
		`DEEPSEEK_API_KEY=must-not-leak`,
		`TUKA_DAEMON_TOKEN=must-not-leak`,
		`FEISHU_APP_SECRET=must-not-leak`,
	}
	env := localShellEnvironmentForOS("windows", `C:\Users\alice\tuka-workspace`, base)

	envByUpper := make(map[string]string, len(env))
	counts := make(map[string]int, len(env))
	for _, entry := range env {
		k, v, ok := strings.Cut(entry, "=")
		if !ok {
			t.Fatalf("malformed env entry: %q", entry)
		}
		upper := strings.ToUpper(k)
		counts[upper]++
		envByUpper[upper] = v
	}

	for key, count := range counts {
		if count > 1 {
			t.Fatalf("duplicate Windows env key %q (%d times): %#v", key, count, env)
		}
	}
	if _, hasHome := envByUpper["HOME"]; hasHome {
		t.Fatalf("Windows local shell must not synthesize HOME=workingDirectory when unset: %q", envByUpper["HOME"])
	}
	if envByUpper["USERPROFILE"] != `C:\Users\alice` {
		t.Fatalf("USERPROFILE = %q", envByUpper["USERPROFILE"])
	}
	if envByUpper["ProgramData"] != "" || envByUpper["PROGRAMDATA"] != `C:\ProgramData` {
		t.Fatalf("ProgramData missing: %#v", envByUpper)
	}
	if envByUpper["JAVA_HOME"] != `C:\Program Files\Java\jdk-21` {
		t.Fatalf("JAVA_HOME = %q", envByUpper["JAVA_HOME"])
	}
	if envByUpper["NVM_SYMLINK"] != `C:\Program Files\nodejs` {
		t.Fatalf("NVM_SYMLINK = %q", envByUpper["NVM_SYMLINK"])
	}
	for _, secret := range []string{"OPENAI_API_KEY", "DEEPSEEK_API_KEY", "TUKA_DAEMON_TOKEN", "FEISHU_APP_SECRET"} {
		if _, leaked := envByUpper[secret]; leaked {
			t.Fatalf("secret %s leaked into local Windows shell env", secret)
		}
	}
}

func TestLocalShellEnvironmentUnixPreservesPathOrderAndNormalizesProxies(t *testing.T) {
	base := []string{
		"HOME=/Users/dev",
		"PATH=/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin",
		"HOMEBREW_PREFIX=/opt/homebrew",
		"HTTP_PROXY=http://127.0.0.1:7890",
		"GROK_API_KEY=must-not-leak",
		"AGENT_BROWSER_EXECUTABLE_PATH=/opt/chromium",
		"AGENT_BROWSER_SECRET_TOKEN=must-not-leak",
	}
	env := localShellEnvironmentForOS("darwin", "/Users/dev/tuka-workspace", base)
	got := make(map[string]string, len(env))
	for _, entry := range env {
		if k, v, ok := strings.Cut(entry, "="); ok {
			got[k] = v
		}
	}
	if !strings.HasPrefix(got["PATH"], "/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:") {
		t.Fatalf("PATH lost Homebrew/node priority: %q", got["PATH"])
	}
	if !strings.Contains(got["PATH"], "/usr/local/bin") {
		t.Fatalf("PATH missing standard /usr/local/bin fallback: %q", got["PATH"])
	}
	if got["HOMEBREW_PREFIX"] != "/opt/homebrew" {
		t.Fatalf("HOMEBREW_PREFIX = %q", got["HOMEBREW_PREFIX"])
	}
	if got["http_proxy"] != "http://127.0.0.1:7890" {
		t.Fatalf("http_proxy not mirrored: %q", got["http_proxy"])
	}
	if got["AGENT_BROWSER_EXECUTABLE_PATH"] != "/opt/chromium" {
		t.Fatalf("AGENT_BROWSER_EXECUTABLE_PATH = %q", got["AGENT_BROWSER_EXECUTABLE_PATH"])
	}
	if _, leaked := got["GROK_API_KEY"]; leaked {
		t.Fatal("GROK_API_KEY leaked")
	}
	if _, leaked := got["AGENT_BROWSER_SECRET_TOKEN"]; leaked {
		t.Fatal("AGENT_BROWSER_SECRET_TOKEN leaked")
	}
}
