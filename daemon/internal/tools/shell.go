package tools

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/processsandbox"
	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const (
	defaultShellTimeout       = 3 * time.Minute
	maxShellTimeout           = 15 * time.Minute
	defaultShellOutputBytes   = 64 << 10
	maxShellOutputBytes       = 1 << 20
	defaultShellMaxConcurrent = 25
	maxShellMaxConcurrent     = 25
	maxShellCommandBytes      = 64 << 10
	defaultShellWaitDelay     = 5 * time.Second
	shellWaitCleanupGrace     = 250 * time.Millisecond
)

type shellKind string

const (
	shellKindBash       shellKind = "bash"
	shellKindZsh        shellKind = "zsh"
	shellKindSh         shellKind = "sh"
	shellKindPowerShell shellKind = "powershell"
	shellKindCmd        shellKind = "cmd"
)

// ShellInput is the public input contract for the cross-platform shell tool.
type ShellInput struct {
	Command          string `json:"command" jsonschema:"Shell command to execute on the local computer."`
	WorkingDirectory string `json:"working_directory,omitempty" jsonschema:"Optional permitted working directory on the local computer. Relative paths are resolved from the default working directory."`
	TimeoutSeconds   *int   `json:"timeout_seconds,omitempty" jsonschema:"Optional execution timeout in seconds, from 1 to 900; defaults to 180."`
}

// ShellOutput contains bounded process output. A non-zero exit status is a
// normal tool result so the agent can inspect stderr and decide what to do.
type ShellOutput struct {
	Stdout    string `json:"stdout"`
	Stderr    string `json:"stderr"`
	ExitCode  int    `json:"exit_code"`
	TimedOut  bool   `json:"timed_out"`
	Truncated bool   `json:"truncated"`
}

// ShellServiceConfig controls deployment-owned execution limits. The child
// process receives a small, explicit environment rather than inheriting model
// and search credentials from the Tuka daemon.
type ShellServiceConfig struct {
	// LocalEnvironment preserves local developer paths and home, excluding provider credentials.
	LocalEnvironment bool
	// Executable optionally pins a specific shell binary. When empty, Tuka
	// auto-detects the local shell (Unix: bash -> zsh -> sh; Windows: pwsh -> powershell -> cmd).
	Executable       string
	WorkingDirectory string
	// SandboxExecutable re-executes Tuka as a Landlock launcher. When it is
	// empty, shell retains the original unsandboxed cross-platform behavior.
	SandboxExecutable string
	DeniedDirectories []string
	// AllowedDirectoriesForUser maps the invoking user to directories that
	// are re-allowed inside denied hierarchies for that execution only, e.g.
	// the user's own materialized skill directory. Optional; only consulted
	// when the sandbox is active.
	AllowedDirectoriesForUser func(userID string) []string
	DefaultTimeout            time.Duration
	MaxTimeout                time.Duration
	MaxOutputBytes            int
	// MaxConcurrent limits bounded one-shot shell executions.
	MaxConcurrent int
}

type ShellService struct {
	localEnvironment          bool
	executable                string
	shellKind                 shellKind
	shellLabel                string
	workingDirectory          string
	sandboxExecutable         string
	deniedDirectories         []string
	allowedDirectoriesForUser func(userID string) []string
	defaultTimeout            time.Duration
	maxTimeout                time.Duration
	maxOutputBytes            int
	processWaitDelay          time.Duration
	commandSemaphore          chan struct{}
}

func NewShellService(cfg ShellServiceConfig) (*ShellService, error) {
	resolvedExecutable, kind, label, err := resolveShell(runtime.GOOS, cfg.Executable, exec.LookPath, os.Getenv)
	if err != nil {
		return nil, toolError(ErrorUnavailable, "shell", "no supported local shell executable is available", err)
	}

	workingDirectory := strings.TrimSpace(cfg.WorkingDirectory)
	if workingDirectory == "" {
		workingDirectory = "."
	}
	workingDirectory, err = filepath.Abs(workingDirectory)
	if err != nil {
		return nil, toolError(ErrorInvalidArgument, "shell", "working directory is invalid", err)
	}
	info, err := os.Stat(workingDirectory)
	if err != nil {
		return nil, toolError(ErrorUnavailable, "shell", "working directory is unavailable", err)
	}
	if !info.IsDir() {
		return nil, toolError(ErrorInvalidArgument, "shell", "working directory is not a directory", nil)
	}
	sandboxExecutable := strings.TrimSpace(cfg.SandboxExecutable)
	deniedDirectories := append([]string(nil), cfg.DeniedDirectories...)
	if sandboxExecutable == "" && len(deniedDirectories) > 0 {
		return nil, toolError(ErrorInvalidArgument, "shell", "sandbox executable is required with denied directories", nil)
	}
	if sandboxExecutable != "" {
		if len(deniedDirectories) == 0 {
			return nil, toolError(ErrorInvalidArgument, "shell", "sandbox denied directories are required", nil)
		}
		sandboxExecutable, err = exec.LookPath(sandboxExecutable)
		if err != nil {
			return nil, toolError(ErrorUnavailable, "shell", "sandbox executable is not available", err)
		}
		for index, directory := range deniedDirectories {
			directory = strings.TrimSpace(directory)
			if directory == "" {
				return nil, toolError(ErrorInvalidArgument, "shell", "sandbox denied directory is empty", nil)
			}
			directory, err = filepath.Abs(directory)
			if err != nil {
				return nil, toolError(ErrorInvalidArgument, "shell", "sandbox denied directory is invalid", err)
			}
			if directory == filepath.VolumeName(directory)+string(filepath.Separator) {
				return nil, toolError(ErrorInvalidArgument, "shell", "filesystem root cannot be denied", nil)
			}
			info, err = os.Stat(directory)
			if err != nil || !info.IsDir() {
				return nil, toolError(ErrorInvalidArgument, "shell", "sandbox denied directory is unavailable", err)
			}
			deniedDirectories[index] = directory
		}
	}

	defaultTimeout := cfg.DefaultTimeout
	if defaultTimeout <= 0 {
		defaultTimeout = defaultShellTimeout
	}
	maxTimeout := cfg.MaxTimeout
	if maxTimeout <= 0 {
		maxTimeout = maxShellTimeout
	}
	if defaultTimeout > maxTimeout || maxTimeout > maxShellTimeout {
		return nil, toolError(ErrorInvalidArgument, "shell", "timeout configuration exceeds the hard limit", nil)
	}

	maxOutputBytes := cfg.MaxOutputBytes
	if maxOutputBytes <= 0 {
		maxOutputBytes = defaultShellOutputBytes
	}
	if maxOutputBytes > maxShellOutputBytes {
		return nil, toolError(ErrorInvalidArgument, "shell", "output limit exceeds the hard limit", nil)
	}
	maxConcurrent := cfg.MaxConcurrent
	if maxConcurrent <= 0 {
		maxConcurrent = defaultShellMaxConcurrent
	}
	if maxConcurrent > maxShellMaxConcurrent {
		return nil, toolError(ErrorInvalidArgument, "shell", "concurrency exceeds the hard limit", nil)
	}

	return &ShellService{
		localEnvironment:          cfg.LocalEnvironment,
		executable:                resolvedExecutable,
		shellKind:                 kind,
		shellLabel:                label,
		workingDirectory:          workingDirectory,
		sandboxExecutable:         sandboxExecutable,
		deniedDirectories:         deniedDirectories,
		allowedDirectoriesForUser: cfg.AllowedDirectoriesForUser,
		defaultTimeout:            defaultTimeout,
		maxTimeout:                maxTimeout,
		maxOutputBytes:            maxOutputBytes,
		processWaitDelay:          defaultShellWaitDelay,
		commandSemaphore:          make(chan struct{}, maxConcurrent),
	}, nil
}

// Executable returns the resolved shell executable path.
func (s *ShellService) Executable() string {
	return s.executable
}

// ShellLabel returns the human-readable shell name (e.g. bash, zsh, sh, pwsh, powershell, cmd).
func (s *ShellService) ShellLabel() string {
	return s.shellLabel
}

// NewShellTool constructs the bounded cross-platform shell ADK function tool.
func NewShellTool(cfg ShellServiceConfig) (adktool.Tool, error) {
	service, err := NewShellService(cfg)
	if err != nil {
		return nil, err
	}
	return functiontool.New(functiontool.Config{
		Name: "shell",
		Description: fmt.Sprintf(
			"Run a bounded command using the local shell (%s on %s). "+
				"Relative working directories use this task workspace; absolute paths can select other project roots. "+
				"The process uses developer paths and proxy settings without inheriting model API keys, with a timeout and bounded stdout/stderr.",
			service.shellLabel, runtime.GOOS,
		),
	}, func(ctx agent.Context, input ShellInput) (ShellOutput, error) {
		return service.run(ctx, input, []string{
			"AGENT_BROWSER_SESSION=" + browserSessionName(ctx.UserID(), ctx.SessionID()),
		}, service.allowedDirectories(ctx.UserID()))
	})
}

func (s *ShellService) Run(ctx context.Context, input ShellInput) (ShellOutput, error) {
	return s.run(ctx, input, nil, nil)
}

func resolveShell(goos, configured string, lookPath func(string) (string, error), getenv func(string) string) (string, shellKind, string, error) {
	if lookPath == nil {
		lookPath = exec.LookPath
	}
	if getenv == nil {
		getenv = os.Getenv
	}
	configured = strings.TrimSpace(configured)
	if configured != "" {
		resolved, err := lookPath(configured)
		if err != nil {
			return "", "", "", err
		}
		kind, label := classifyShell(resolved, configured)
		return resolved, kind, label, nil
	}

	var candidates []string
	if goos == "windows" {
		candidates = []string{"pwsh", "powershell", "cmd"}
		if comSpec := strings.TrimSpace(getenv("ComSpec")); comSpec != "" {
			candidates = append(candidates, comSpec)
		}
	} else {
		candidates = []string{"bash", "zsh", "sh"}
	}

	var lastErr error
	for _, candidate := range candidates {
		resolved, err := lookPath(candidate)
		if err == nil {
			kind, label := classifyShell(resolved, candidate)
			return resolved, kind, label, nil
		}
		lastErr = err
	}
	if lastErr == nil {
		lastErr = errors.New("no shell candidates configured")
	}
	return "", "", "", lastErr
}

func classifyShell(resolved, configured string) (shellKind, string) {
	for _, candidate := range []string{resolved, configured} {
		base := shellBaseName(candidate)
		switch base {
		case "bash":
			return shellKindBash, "bash"
		case "zsh":
			return shellKindZsh, "zsh"
		case "pwsh":
			return shellKindPowerShell, "pwsh"
		case "powershell":
			return shellKindPowerShell, "powershell"
		case "cmd":
			return shellKindCmd, "cmd"
		case "sh", "dash", "ash", "ksh":
			return shellKindSh, base
		}
	}
	if base := shellBaseName(resolved); base != "" {
		return shellKindSh, base
	}
	return shellKindSh, "sh"
}

func shellBaseName(path string) string {
	trimmed := strings.TrimSpace(path)
	if trimmed == "" {
		return ""
	}
	// Handle both Unix and Windows path separators regardless of host OS.
	trimmed = strings.ReplaceAll(trimmed, `\`, "/")
	if idx := strings.LastIndex(trimmed, "/"); idx >= 0 {
		trimmed = trimmed[idx+1:]
	}
	lower := strings.ToLower(trimmed)
	for _, ext := range []string{".exe", ".cmd", ".bat"} {
		lower = strings.TrimSuffix(lower, ext)
	}
	return lower
}

func shellArguments(kind shellKind, command string) []string {
	switch kind {
	case shellKindBash:
		return []string{"--noprofile", "--norc", "-c", "umask 077\n" + command}
	case shellKindZsh:
		return []string{"--no-rcs", "-c", "umask 077\n" + command}
	case shellKindPowerShell:
		return []string{"-NoLogo", "-NoProfile", "-NonInteractive", "-Command", command}
	case shellKindCmd:
		return []string{"/d", "/s", "/c", command}
	default:
		return []string{"-c", "umask 077\n" + command}
	}
}

// allowedDirectories resolves the per-user re-allowed directories for one
// sandboxed execution. Without an active sandbox the extra rules would be
// meaningless, so none are computed.
func (s *ShellService) allowedDirectories(userID string) []string {
	if s.sandboxExecutable == "" || s.allowedDirectoriesForUser == nil {
		return nil
	}
	return s.allowedDirectoriesForUser(userID)
}

func (s *ShellService) run(ctx context.Context, input ShellInput, additionalEnvironment, allowedDirectories []string) (ShellOutput, error) {
	command, workingDirectory, timeout, err := s.validateInput(input)
	if err != nil {
		return ShellOutput{}, err
	}
	runCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	select {
	case s.commandSemaphore <- struct{}{}:
		defer func() { <-s.commandSemaphore }()
	case <-runCtx.Done():
		return ShellOutput{}, contextToolError("shell", runCtx.Err())
	}

	stdout := newCappedBuffer(s.maxOutputBytes)
	stderr := newCappedBuffer(s.maxOutputBytes)
	cmd := s.command(command, workingDirectory, additionalEnvironment, allowedDirectories)
	cmd.Stdout = stdout
	cmd.Stderr = stderr
	if err := cmd.Start(); err != nil {
		return ShellOutput{}, toolError(ErrorUnavailable, "shell", "could not start shell process", err)
	}

	waitResult := make(chan error, 1)
	go func() { waitResult <- cmd.Wait() }()

	select {
	case waitErr := <-waitResult:
		return shellOutput(stdout, stderr, commandExitCode(waitErr), false), nil
	case <-runCtx.Done():
		killShellProcess(cmd)
		waitErr := s.waitForStoppedProcess(waitResult)
		if ctx.Err() != nil {
			return ShellOutput{}, contextToolError("shell", ctx.Err())
		}
		return shellOutput(stdout, stderr, commandExitCode(waitErr), true), nil
	}
}

func (s *ShellService) command(command, workingDirectory string, additionalEnvironment, allowedDirectories []string) *exec.Cmd {
	arguments := shellArguments(s.shellKind, command)
	commandExecutable := s.executable
	if s.sandboxExecutable != "" {
		arguments = processsandbox.WrapCommand(s.deniedDirectories, allowedDirectories, s.executable, arguments...)
		commandExecutable = s.sandboxExecutable
	}
	cmd := exec.Command(commandExecutable, arguments...)
	cmd.Dir = workingDirectory
	cmd.Env = shellEnvironmentForOS(runtime.GOOS, s.workingDirectory, s.localEnvironment, os.LookupEnv)
	cmd.Env = append(cmd.Env, additionalEnvironment...)
	// WaitDelay bounds os/exec's wait for inherited stdout/stderr descriptors
	// held open by detached descendants after the direct child has exited.
	cmd.WaitDelay = s.processWaitDelay
	configureShellProcess(cmd)
	return cmd
}

var errShellWaitExpired = errors.New("shell process cleanup wait expired")

func (s *ShellService) waitForStoppedProcess(waitResult <-chan error) error {
	timer := time.NewTimer(s.processWaitDelay + shellWaitCleanupGrace)
	defer timer.Stop()
	select {
	case err := <-waitResult:
		return err
	case <-timer.C:
		return errShellWaitExpired
	}
}

func shellEnvironment(workingDirectory string) []string {
	return shellEnvironmentForOS(runtime.GOOS, workingDirectory, false, os.LookupEnv)
}

func shellEnvironmentForOS(goos, workingDirectory string, localEnvironment bool, lookupEnv func(string) (string, bool)) []string {
	var environment []string
	if goos == "windows" {
		environment = []string{
			"HOME=" + workingDirectory,
			"USERPROFILE=" + workingDirectory,
		}
		// Windows shells (pwsh, powershell, cmd) rely on core system variables
		// to locate binaries, system DLLs, and temporary directories.
		for _, name := range []string{
			"SystemRoot", "WINDIR", "COMSPEC", "PATHEXT", "SystemDrive",
			"ProgramFiles", "ProgramFiles(x86)", "CommonProgramFiles", "PSModulePath",
			"PATH", "TEMP", "TMP",
		} {
			if value, ok := lookupEnv(name); ok {
				environment = append(environment, name+"="+value)
			}
		}
	} else {
		environment = []string{
			"HOME=" + workingDirectory,
			"LANG=C.UTF-8",
			"LC_ALL=C.UTF-8",
			"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
		}
	}

	// APT documents the lowercase http_proxy and no_proxy variables, while
	// container runtimes and other CLI tools commonly provide uppercase names.
	// Mirror a configured value into the missing spelling without overriding an
	// explicitly configured variant. Reading the server environment for every
	// execution avoids snapshotting proxy settings when the tool is constructed.
	for _, names := range [][2]string{
		{"HTTP_PROXY", "http_proxy"},
		{"HTTPS_PROXY", "https_proxy"},
		{"ALL_PROXY", "all_proxy"},
		{"NO_PROXY", "no_proxy"},
	} {
		upperValue, upperSet := lookupEnv(names[0])
		lowerValue, lowerSet := lookupEnv(names[1])
		if goos == "windows" {
			// The Windows process environment is case-insensitive, so both spellings
			// occupy one slot and emitting both would silently drop one value. Pass a
			// single deterministic spelling.
			if value, ok := lowerValue, lowerSet; ok {
				environment = append(environment, names[1]+"="+value)
			} else if upperSet {
				environment = append(environment, names[1]+"="+upperValue)
			}
			continue
		}
		if upperSet {
			environment = append(environment, names[0]+"="+upperValue)
		} else if lowerSet {
			environment = append(environment, names[0]+"="+lowerValue)
		}
		if lowerSet {
			environment = append(environment, names[1]+"="+lowerValue)
		} else if upperSet {
			environment = append(environment, names[1]+"="+upperValue)
		}
	}

	// These deployment-owned settings contain no credentials and are required
	// for the browser CLI to find Chromium and bound untrusted page output. Do
	// not pass arbitrary AGENT_BROWSER_* variables: provider and auth settings
	// may contain secrets.
	for _, name := range []string{
		"AGENT_BROWSER_CONTENT_BOUNDARIES",
		"AGENT_BROWSER_EXECUTABLE_PATH",
		"AGENT_BROWSER_MAX_OUTPUT",
	} {
		if value, ok := lookupEnv(name); ok {
			environment = append(environment, name+"="+value)
		}
	}

	if localEnvironment {
		var localVars []string
		if goos == "windows" {
			localVars = []string{
				"HOME", "USERPROFILE", "HOMEDRIVE", "HOMEPATH", "USERNAME",
				"APPDATA", "LOCALAPPDATA", "TEMP", "TMP", "PATH",
				"GOPATH", "GOROOT", "GOTOOLCHAIN", "GOPROXY", "GOPRIVATE", "GONOSUMDB", "GONOPROXY",
				"CARGO_HOME", "RUSTUP_HOME", "SSH_AUTH_SOCK",
			}
		} else {
			localVars = []string{
				"HOME", "USER", "LOGNAME", "SHELL", "PATH", "LANG", "LC_ALL", "TMPDIR",
				"GOPATH", "GOROOT", "GOTOOLCHAIN", "GOPROXY", "GOPRIVATE", "GONOSUMDB", "GONOPROXY",
				"CARGO_HOME", "RUSTUP_HOME", "SSH_AUTH_SOCK", "SDKROOT", "DEVELOPER_DIR",
			}
		}
		for _, name := range localVars {
			if value, ok := lookupEnv(name); ok {
				environment = append(environment, name+"="+value)
			}
		}
	}
	return environment
}

func browserSessionName(userID, sessionID string) string {
	digest := sha256.Sum256([]byte(userID + "\x00" + sessionID))
	return fmt.Sprintf("tuke-%x", digest[:16])
}

func (s *ShellService) validateInput(input ShellInput) (string, string, time.Duration, error) {
	if strings.TrimSpace(input.Command) == "" {
		return "", "", 0, toolError(ErrorInvalidArgument, "shell", "command must not be empty", nil)
	}
	if !utf8.ValidString(input.Command) || len(input.Command) > maxShellCommandBytes || strings.IndexByte(input.Command, 0) >= 0 {
		return "", "", 0, toolError(ErrorInvalidArgument, "shell", "command must be valid UTF-8 and no larger than 65536 bytes", nil)
	}
	workingDirectory := strings.TrimSpace(input.WorkingDirectory)
	if workingDirectory == "" {
		workingDirectory = s.workingDirectory
	} else if !filepath.IsAbs(workingDirectory) {
		workingDirectory = filepath.Join(s.workingDirectory, workingDirectory)
	}
	workingDirectory, err := filepath.Abs(workingDirectory)
	if err != nil {
		return "", "", 0, toolError(ErrorInvalidArgument, "shell", "working_directory is invalid", err)
	}
	info, err := os.Stat(workingDirectory)
	if err != nil {
		return "", "", 0, toolError(ErrorInvalidArgument, "shell", "working_directory is unavailable", err)
	}
	if !info.IsDir() {
		return "", "", 0, toolError(ErrorInvalidArgument, "shell", "working_directory is not a directory", nil)
	}
	timeout := s.defaultTimeout
	if input.TimeoutSeconds != nil {
		maxTimeoutSeconds := int(s.maxTimeout / time.Second)
		if *input.TimeoutSeconds < 1 || *input.TimeoutSeconds > maxTimeoutSeconds {
			return "", "", 0, toolError(ErrorInvalidArgument, "shell", fmt.Sprintf("timeout_seconds must be between 1 and %d", maxTimeoutSeconds), nil)
		}
		timeout = time.Duration(*input.TimeoutSeconds) * time.Second
	}
	return input.Command, workingDirectory, timeout, nil
}

func commandExitCode(err error) int {
	if err == nil {
		return 0
	}
	// The direct process succeeded; only inherited output descriptors exceeded
	// WaitDelay. Preserve its successful exit status while reporting whatever
	// bounded output was collected.
	if errors.Is(err, exec.ErrWaitDelay) {
		return 0
	}
	var exitError *exec.ExitError
	if errors.As(err, &exitError) {
		return exitError.ExitCode()
	}
	return -1
}

func shellOutput(stdout, stderr *cappedBuffer, exitCode int, timedOut bool) ShellOutput {
	stdoutText, stdoutTruncated := stdout.result()
	stderrText, stderrTruncated := stderr.result()
	return ShellOutput{
		Stdout:    strings.ToValidUTF8(stdoutText, "\uFFFD"),
		Stderr:    strings.ToValidUTF8(stderrText, "\uFFFD"),
		ExitCode:  exitCode,
		TimedOut:  timedOut,
		Truncated: stdoutTruncated || stderrTruncated,
	}
}

type cappedBuffer struct {
	mu        sync.Mutex
	data      []byte
	limit     int
	truncated bool
}

func newCappedBuffer(limit int) *cappedBuffer {
	return &cappedBuffer{data: make([]byte, 0, min(limit, 4096)), limit: limit}
}

func (b *cappedBuffer) Write(p []byte) (int, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	remaining := b.limit - len(b.data)
	if remaining > 0 {
		written := min(remaining, len(p))
		b.data = append(b.data, p[:written]...)
	}
	if len(p) > remaining {
		b.truncated = true
	}
	return len(p), nil
}

func (b *cappedBuffer) result() (string, bool) {
	b.mu.Lock()
	defer b.mu.Unlock()
	return string(b.data), b.truncated
}
