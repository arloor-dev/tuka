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
	defaultBashTimeout               = 3 * time.Minute
	maxBashTimeout                   = 15 * time.Minute
	defaultBashSessionTimeout        = 20 * time.Minute
	defaultBashSessionIdle           = 20 * time.Minute
	maxBashSessionTimeout            = time.Hour
	defaultBashOutputBytes           = 64 << 10
	maxBashOutputBytes               = 1 << 20
	defaultBashMaxConcurrent         = 25
	maxBashMaxConcurrent             = 25
	defaultBashMaxConcurrentSessions = 10
	maxBashMaxConcurrentSessions     = 10
	maxBashCommandBytes              = 64 << 10
	defaultBashWaitDelay             = 5 * time.Second
	bashWaitCleanupGrace             = 250 * time.Millisecond
)

// BashInput is the stable public input contract for the bash tool.
type BashInput struct {
	Command          string `json:"command" jsonschema:"Bash program to execute on the local computer."`
	WorkingDirectory string `json:"working_directory,omitempty" jsonschema:"Optional permitted working directory on the local computer. Relative paths are resolved from the default working directory."`
	TimeoutSeconds   *int   `json:"timeout_seconds,omitempty" jsonschema:"Optional execution timeout in seconds, from 1 to 900; defaults to 180."`
}

// BashOutput contains bounded process output. A non-zero exit status is a
// normal tool result so the agent can inspect stderr and decide what to do.
type BashOutput struct {
	Stdout    string `json:"stdout"`
	Stderr    string `json:"stderr"`
	ExitCode  int    `json:"exit_code"`
	TimedOut  bool   `json:"timed_out"`
	Truncated bool   `json:"truncated"`
}

// BashServiceConfig controls deployment-owned execution limits. The child
// process receives a small, explicit environment rather than inheriting model
// and search credentials from the Tuke server.
type BashServiceConfig struct {
	// LocalEnvironment preserves local developer paths and home, excluding provider credentials.
	LocalEnvironment bool
	Executable       string
	WorkingDirectory string
	// SandboxExecutable re-executes Tuke as a Landlock launcher. When it is
	// empty, bash retains the original unsandboxed cross-platform behavior.
	SandboxExecutable string
	DeniedDirectories []string
	// AllowedDirectoriesForUser maps the invoking user to directories that
	// are re-allowed inside denied hierarchies for that execution only, e.g.
	// the user's own materialized skill directory. Optional; only consulted
	// when the sandbox is active.
	AllowedDirectoriesForUser func(userID string) []string
	DefaultTimeout            time.Duration
	MaxTimeout                time.Duration
	DefaultSessionTimeout     time.Duration
	MaxSessionTimeout         time.Duration
	SessionIdleTimeout        time.Duration
	MaxOutputBytes            int
	// MaxConcurrent limits bounded one-shot Bash executions.
	MaxConcurrent int
	// MaxConcurrentSessions independently limits persistent process sessions.
	MaxConcurrentSessions int
}

type BashService struct {
	localEnvironment          bool
	executable                string
	workingDirectory          string
	sandboxExecutable         string
	deniedDirectories         []string
	allowedDirectoriesForUser func(userID string) []string
	defaultTimeout            time.Duration
	maxTimeout                time.Duration
	defaultSessionTimeout     time.Duration
	maxSessionTimeout         time.Duration
	sessionIdleTimeout        time.Duration
	maxOutputBytes            int
	processWaitDelay          time.Duration
	commandSemaphore          chan struct{}
	sessionSemaphore          chan struct{}
	sessionsMu                sync.Mutex
	sessions                  map[string]*bashSession
}

func NewBashService(cfg BashServiceConfig) (*BashService, error) {
	executable := strings.TrimSpace(cfg.Executable)
	if executable == "" {
		executable = "bash"
	}
	resolvedExecutable, err := exec.LookPath(executable)
	if err != nil {
		return nil, toolError(ErrorUnavailable, "bash", "bash executable is not available", err)
	}

	workingDirectory := strings.TrimSpace(cfg.WorkingDirectory)
	if workingDirectory == "" {
		workingDirectory = "."
	}
	workingDirectory, err = filepath.Abs(workingDirectory)
	if err != nil {
		return nil, toolError(ErrorInvalidArgument, "bash", "working directory is invalid", err)
	}
	info, err := os.Stat(workingDirectory)
	if err != nil {
		return nil, toolError(ErrorUnavailable, "bash", "working directory is unavailable", err)
	}
	if !info.IsDir() {
		return nil, toolError(ErrorInvalidArgument, "bash", "working directory is not a directory", nil)
	}
	sandboxExecutable := strings.TrimSpace(cfg.SandboxExecutable)
	deniedDirectories := append([]string(nil), cfg.DeniedDirectories...)
	if sandboxExecutable == "" && len(deniedDirectories) > 0 {
		return nil, toolError(ErrorInvalidArgument, "bash", "sandbox executable is required with denied directories", nil)
	}
	if sandboxExecutable != "" {
		if len(deniedDirectories) == 0 {
			return nil, toolError(ErrorInvalidArgument, "bash", "sandbox denied directories are required", nil)
		}
		sandboxExecutable, err = exec.LookPath(sandboxExecutable)
		if err != nil {
			return nil, toolError(ErrorUnavailable, "bash", "sandbox executable is not available", err)
		}
		for index, directory := range deniedDirectories {
			directory = strings.TrimSpace(directory)
			if directory == "" {
				return nil, toolError(ErrorInvalidArgument, "bash", "sandbox denied directory is empty", nil)
			}
			directory, err = filepath.Abs(directory)
			if err != nil {
				return nil, toolError(ErrorInvalidArgument, "bash", "sandbox denied directory is invalid", err)
			}
			if directory == filepath.VolumeName(directory)+string(filepath.Separator) {
				return nil, toolError(ErrorInvalidArgument, "bash", "filesystem root cannot be denied", nil)
			}
			info, err = os.Stat(directory)
			if err != nil || !info.IsDir() {
				return nil, toolError(ErrorInvalidArgument, "bash", "sandbox denied directory is unavailable", err)
			}
			deniedDirectories[index] = directory
		}
	}

	defaultTimeout := cfg.DefaultTimeout
	if defaultTimeout <= 0 {
		defaultTimeout = defaultBashTimeout
	}
	maxTimeout := cfg.MaxTimeout
	if maxTimeout <= 0 {
		maxTimeout = maxBashTimeout
	}
	if defaultTimeout > maxTimeout || maxTimeout > maxBashTimeout {
		return nil, toolError(ErrorInvalidArgument, "bash", "timeout configuration exceeds the hard limit", nil)
	}
	defaultSessionTimeout := cfg.DefaultSessionTimeout
	if defaultSessionTimeout <= 0 {
		defaultSessionTimeout = defaultBashSessionTimeout
	}
	maxSessionTimeout := cfg.MaxSessionTimeout
	if maxSessionTimeout <= 0 {
		maxSessionTimeout = maxBashSessionTimeout
	}
	if defaultSessionTimeout > maxSessionTimeout || maxSessionTimeout > maxBashSessionTimeout {
		return nil, toolError(ErrorInvalidArgument, "bash", "interactive session timeout configuration exceeds the hard limit", nil)
	}
	sessionIdleTimeout := cfg.SessionIdleTimeout
	if sessionIdleTimeout <= 0 {
		sessionIdleTimeout = defaultBashSessionIdle
	}
	if sessionIdleTimeout > maxBashSessionTimeout {
		return nil, toolError(ErrorInvalidArgument, "bash", "session idle timeout configuration exceeds the hard limit", nil)
	}

	maxOutputBytes := cfg.MaxOutputBytes
	if maxOutputBytes <= 0 {
		maxOutputBytes = defaultBashOutputBytes
	}
	if maxOutputBytes > maxBashOutputBytes {
		return nil, toolError(ErrorInvalidArgument, "bash", "output limit exceeds the hard limit", nil)
	}
	maxConcurrent := cfg.MaxConcurrent
	if maxConcurrent <= 0 {
		maxConcurrent = defaultBashMaxConcurrent
	}
	if maxConcurrent > maxBashMaxConcurrent {
		return nil, toolError(ErrorInvalidArgument, "bash", "concurrency exceeds the hard limit", nil)
	}
	maxConcurrentSessions := cfg.MaxConcurrentSessions
	if maxConcurrentSessions <= 0 {
		maxConcurrentSessions = defaultBashMaxConcurrentSessions
	}
	if maxConcurrentSessions > maxBashMaxConcurrentSessions {
		return nil, toolError(ErrorInvalidArgument, "bash", "session concurrency exceeds the hard limit", nil)
	}

	return &BashService{
		localEnvironment:          cfg.LocalEnvironment,
		executable:                resolvedExecutable,
		workingDirectory:          workingDirectory,
		sandboxExecutable:         sandboxExecutable,
		deniedDirectories:         deniedDirectories,
		allowedDirectoriesForUser: cfg.AllowedDirectoriesForUser,
		defaultTimeout:            defaultTimeout,
		maxTimeout:                maxTimeout,
		defaultSessionTimeout:     defaultSessionTimeout,
		maxSessionTimeout:         maxSessionTimeout,
		sessionIdleTimeout:        sessionIdleTimeout,
		maxOutputBytes:            maxOutputBytes,
		processWaitDelay:          defaultBashWaitDelay,
		commandSemaphore:          make(chan struct{}, maxConcurrent),
		sessionSemaphore:          make(chan struct{}, maxConcurrentSessions),
		sessions:                  make(map[string]*bashSession),
	}, nil
}

// NewBashTools returns the BashService that owns process sessions, plus the
// bounded one-shot bash tool and the persistent process session tool. Both
// tools are ordinary ADK function tools. Call EndRun when an Agent run ends,
// is cancelled, or times out so sessions without persist=true are reaped.
func NewBashTools(cfg BashServiceConfig) (*BashService, []adktool.Tool, error) {
	service, err := NewBashService(cfg)
	if err != nil {
		return nil, nil, err
	}
	bashTool, err := functiontool.New(functiontool.Config{
		Name: "bash",
		Description: "Run a bounded Bash program on the local computer. " +
			"Relative working directories use this task workspace; absolute paths can select other project roots. " +
			"The process uses developer paths and proxy settings without inheriting model API keys, with a timeout and bounded stdout/stderr. " +
			"For a persistent process, or an interactive command such as SSH, use bash_session instead.",
	}, func(ctx agent.Context, input BashInput) (BashOutput, error) {
		return service.run(ctx, input, []string{
			"AGENT_BROWSER_SESSION=" + browserSessionName(ctx.UserID(), ctx.SessionID()),
		}, service.allowedDirectories(ctx.UserID()))
	})
	if err != nil {
		return nil, nil, err
	}
	sessionTool, err := newBashSessionTool(service)
	if err != nil {
		return nil, nil, err
	}
	return service, []adktool.Tool{bashTool, sessionTool}, nil
}

// NewBashTool preserves the single-tool constructor for embedders that only
// need bounded one-shot execution. Agent assemblies should use NewBashTools to
// expose persistent interactive sessions too.
func NewBashTool(cfg BashServiceConfig) (adktool.Tool, error) {
	_, tools, err := NewBashTools(cfg)
	if err != nil {
		return nil, err
	}
	return tools[0], nil
}

func (s *BashService) Run(ctx context.Context, input BashInput) (BashOutput, error) {
	return s.run(ctx, input, nil, nil)
}

// allowedDirectories resolves the per-user re-allowed directories for one
// sandboxed execution. Without an active sandbox the extra rules would be
// meaningless, so none are computed.
func (s *BashService) allowedDirectories(userID string) []string {
	if s.sandboxExecutable == "" || s.allowedDirectoriesForUser == nil {
		return nil
	}
	return s.allowedDirectoriesForUser(userID)
}

func (s *BashService) run(ctx context.Context, input BashInput, additionalEnvironment, allowedDirectories []string) (BashOutput, error) {
	command, workingDirectory, timeout, err := s.validateInput(input)
	if err != nil {
		return BashOutput{}, err
	}
	runCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()
	select {
	case s.commandSemaphore <- struct{}{}:
		defer func() { <-s.commandSemaphore }()
	case <-runCtx.Done():
		return BashOutput{}, contextToolError("bash", runCtx.Err())
	}

	stdout := newCappedBuffer(s.maxOutputBytes)
	stderr := newCappedBuffer(s.maxOutputBytes)
	cmd := s.command(command, workingDirectory, additionalEnvironment, allowedDirectories)
	cmd.Stdout = stdout
	cmd.Stderr = stderr
	if err := cmd.Start(); err != nil {
		return BashOutput{}, toolError(ErrorUnavailable, "bash", "could not start bash", err)
	}

	waitResult := make(chan error, 1)
	go func() { waitResult <- cmd.Wait() }()

	select {
	case waitErr := <-waitResult:
		return bashOutput(stdout, stderr, commandExitCode(waitErr), false), nil
	case <-runCtx.Done():
		killBashProcess(cmd)
		waitErr := s.waitForStoppedProcess(waitResult, nil)
		if ctx.Err() != nil {
			return BashOutput{}, contextToolError("bash", ctx.Err())
		}
		return bashOutput(stdout, stderr, commandExitCode(waitErr), true), nil
	}
}

func (s *BashService) command(command, workingDirectory string, additionalEnvironment, allowedDirectories []string) *exec.Cmd {
	arguments := []string{"--noprofile", "--norc", "-c", "umask 077\n" + command}
	commandExecutable := s.executable
	if s.sandboxExecutable != "" {
		arguments = processsandbox.WrapCommand(s.deniedDirectories, allowedDirectories, s.executable, arguments...)
		commandExecutable = s.sandboxExecutable
	}
	cmd := exec.Command(commandExecutable, arguments...)
	cmd.Dir = workingDirectory
	cmd.Env = bashEnvironment(s.workingDirectory)
	if s.localEnvironment {
		for _, name := range []string{"HOME", "USER", "LOGNAME", "SHELL", "PATH", "LANG", "LC_ALL", "TMPDIR", "GOPATH", "GOROOT", "GOTOOLCHAIN", "GOPROXY", "GOPRIVATE", "GONOSUMDB", "GONOPROXY", "CARGO_HOME", "RUSTUP_HOME", "SSH_AUTH_SOCK", "SDKROOT", "DEVELOPER_DIR"} {
			if value, ok := os.LookupEnv(name); ok {
				cmd.Env = append(cmd.Env, name+"="+value)
			}
		}
	}
	cmd.Env = append(cmd.Env, additionalEnvironment...)
	// WaitDelay bounds os/exec's wait for inherited stdout/stderr descriptors
	// held open by detached descendants after the direct child has exited.
	cmd.WaitDelay = s.processWaitDelay
	configureBashProcess(cmd)
	return cmd
}

var errBashWaitExpired = errors.New("bash process cleanup wait expired")

func (s *BashService) waitForStoppedProcess(waitResult <-chan error, closeIO func()) error {
	timer := time.NewTimer(s.processWaitDelay + bashWaitCleanupGrace)
	defer timer.Stop()
	select {
	case err := <-waitResult:
		return err
	case <-timer.C:
		if closeIO != nil {
			closeIO()
		}
		return errBashWaitExpired
	}
}

func bashOwner(ctx agent.Context) string {
	return browserSessionName(ctx.UserID(), ctx.SessionID())
}

func bashEnvironment(workingDirectory string) []string {
	environment := []string{
		"HOME=" + workingDirectory,
		"LANG=C.UTF-8",
		"LC_ALL=C.UTF-8",
		"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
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
		upperValue, upperSet := os.LookupEnv(names[0])
		lowerValue, lowerSet := os.LookupEnv(names[1])
		if runtime.GOOS == "windows" {
			// The Windows process environment is case-insensitive, so both spellings
			// occupy one slot and emitting both would silently drop one value. Pass a
			// single deterministic spelling; lowercase is the best-supported variant
			// among the Unix-style tools a bash child typically runs.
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
		if value, ok := os.LookupEnv(name); ok {
			environment = append(environment, name+"="+value)
		}
	}
	return environment
}

func browserSessionName(userID, sessionID string) string {
	digest := sha256.Sum256([]byte(userID + "\x00" + sessionID))
	return fmt.Sprintf("tuke-%x", digest[:16])
}

func (s *BashService) validateInput(input BashInput) (string, string, time.Duration, error) {
	if strings.TrimSpace(input.Command) == "" {
		return "", "", 0, toolError(ErrorInvalidArgument, "bash", "command must not be empty", nil)
	}
	if !utf8.ValidString(input.Command) || len(input.Command) > maxBashCommandBytes || strings.IndexByte(input.Command, 0) >= 0 {
		return "", "", 0, toolError(ErrorInvalidArgument, "bash", "command must be valid UTF-8 and no larger than 65536 bytes", nil)
	}
	workingDirectory := strings.TrimSpace(input.WorkingDirectory)
	if workingDirectory == "" {
		workingDirectory = s.workingDirectory
	} else if !filepath.IsAbs(workingDirectory) {
		workingDirectory = filepath.Join(s.workingDirectory, workingDirectory)
	}
	workingDirectory, err := filepath.Abs(workingDirectory)
	if err != nil {
		return "", "", 0, toolError(ErrorInvalidArgument, "bash", "working_directory is invalid", err)
	}
	info, err := os.Stat(workingDirectory)
	if err != nil {
		return "", "", 0, toolError(ErrorInvalidArgument, "bash", "working_directory is unavailable", err)
	}
	if !info.IsDir() {
		return "", "", 0, toolError(ErrorInvalidArgument, "bash", "working_directory is not a directory", nil)
	}
	timeout := s.defaultTimeout
	if input.TimeoutSeconds != nil {
		maxTimeoutSeconds := int(s.maxTimeout / time.Second)
		if *input.TimeoutSeconds < 1 || *input.TimeoutSeconds > maxTimeoutSeconds {
			return "", "", 0, toolError(ErrorInvalidArgument, "bash", fmt.Sprintf("timeout_seconds must be between 1 and %d", maxTimeoutSeconds), nil)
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

func bashOutput(stdout, stderr *cappedBuffer, exitCode int, timedOut bool) BashOutput {
	stdoutText, stdoutTruncated := stdout.result()
	stderrText, stderrTruncated := stderr.result()
	return BashOutput{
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
