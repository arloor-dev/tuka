package browseragent

import (
	"context"
	"errors"
	"fmt"
	"os/exec"
	"path/filepath"
	"strings"
	"time"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/tools"
)

const (
	defaultCLITimeout = 45 * time.Second
	maxCLITimeout     = 180 * time.Second
	maxCLIOutputBytes = 64 << 10
	maxCLIArgs        = 64
	maxCLIStdinBytes  = 64 << 10
)

type cliExecResult struct {
	Stdout    string
	Stderr    string
	ExitCode  int
	TimedOut  bool
	Truncated bool
}

// SubagentCLIInput is the internal tool schema exposed only to the isolated
// browser subagent for driving agent-browser within its bound session.
type SubagentCLIInput struct {
	Args           []string `json:"args" jsonschema:"Arguments passed to agent-browser (for example ['open', 'https://example.com'], ['snapshot', '-i'], ['click', '@e3'], ['fill', '@e2', 'query'], ['get', 'text', 'body'], ['screenshot', '--annotate']). Do not pass --session, --cdp, --profile, or --executable-path; the session is managed automatically."`
	Stdin          string   `json:"stdin,omitempty" jsonschema:"Optional stdin payload (useful for 'eval --stdin' or 'batch')."`
	TimeoutSeconds *int     `json:"timeout_seconds,omitempty" jsonschema:"Optional command timeout in seconds (1-180, default 45)."`
}

// SubagentCLIOutput is returned to the browser subagent after running one
// agent-browser command.
type SubagentCLIOutput struct {
	Stdout         string `json:"stdout"`
	Stderr         string `json:"stderr,omitempty"`
	ExitCode       int    `json:"exit_code"`
	TimedOut       bool   `json:"timed_out,omitempty"`
	Truncated      bool   `json:"truncated,omitempty"`
	ScreenshotPath string `json:"screenshot_path,omitempty"`
}

func validateSubagentCLIArgs(args []string) ([]string, error) {
	if len(args) == 0 {
		return nil, &tools.ToolError{
			Code:      tools.ErrorInvalidArgument,
			Operation: "agent_browser",
			Detail:    "args must not be empty",
		}
	}
	if len(args) > maxCLIArgs {
		return nil, &tools.ToolError{
			Code:      tools.ErrorInvalidArgument,
			Operation: "agent_browser",
			Detail:    fmt.Sprintf("args count exceeds limit (%d)", maxCLIArgs),
		}
	}

	cleaned := make([]string, 0, len(args))
	for _, raw := range args {
		if !utf8.ValidString(raw) || strings.IndexByte(raw, 0) >= 0 {
			return nil, &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "agent_browser",
				Detail:    "args must be valid UTF-8 without NUL bytes",
			}
		}
		cleaned = append(cleaned, raw)
	}

	// Allow dropping a redundant leading "agent-browser" token if the model includes it.
	if cleaned[0] == "agent-browser" {
		cleaned = cleaned[1:]
		if len(cleaned) == 0 {
			return nil, &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "agent_browser",
				Detail:    "args must include an agent-browser subcommand",
			}
		}
	}

	blockedFlags := []string{
		"--session",
		"--session-name",
		"--namespace",
		"--cdp",
		"--pin-tab",
		"--no-pin-tab",
		"--executable-path",
		"--profile",
		"--auto-connect",
		"--provider",
		"-p",
		"--config",
		"--restore",
		"--state",
		"--all",
	}
	blockedSubcommands := map[string]bool{
		"connect":   true,
		"install":   true,
		"upgrade":   true,
		"dashboard": true,
		"mcp":       true,
		"chat":      true,
		"plugin":    true,
		"profiles":  true,
		"close":     true,
	}

	subcmd := strings.ToLower(strings.TrimSpace(cleaned[0]))
	if blockedSubcommands[subcmd] {
		return nil, &tools.ToolError{
			Code:      tools.ErrorPermissionDenied,
			Operation: "agent_browser",
			Detail:    fmt.Sprintf("subcommand %q is managed by the host and cannot be called directly", cleaned[0]),
		}
	}

	for _, arg := range cleaned {
		lower := strings.ToLower(strings.TrimSpace(arg))
		for _, flag := range blockedFlags {
			if lower == flag || strings.HasPrefix(lower, flag+"=") {
				return nil, &tools.ToolError{
					Code:      tools.ErrorPermissionDenied,
					Operation: "agent_browser",
					Detail:    fmt.Sprintf("flag %q is managed by the host and cannot be overridden", flag),
				}
			}
		}
	}

	return cleaned, nil
}

// normalizeScreenshotArgs ensures screenshot commands write into a predictable
// path inside screenshotDir when no explicit path is provided, and returns the
// target path so the subagent can inspect it with inspect_image.
func normalizeScreenshotArgs(args []string, screenshotDir string, seq int) ([]string, string) {
	if len(args) == 0 || strings.ToLower(args[0]) != "screenshot" {
		return args, ""
	}
	var targetPath string
	pathIndex := -1
	skipNext := false
	for i := 1; i < len(args); i++ {
		if skipNext {
			skipNext = false
			continue
		}
		a := args[i]
		if strings.HasPrefix(a, "-") {
			switch a {
			case "--screenshot-dir", "--screenshot-format", "--screenshot-quality", "--selector", "-s":
				skipNext = true
			}
			continue
		}
		targetPath = a
		pathIndex = i
		break
	}
	out := append([]string(nil), args...)
	if targetPath == "" {
		if screenshotDir == "" {
			return out, ""
		}
		targetPath = filepath.Join(screenshotDir, fmt.Sprintf("shot-%d.png", seq))
		out = append(out, targetPath)
		return out, targetPath
	}
	if !filepath.IsAbs(targetPath) && screenshotDir != "" {
		targetPath = filepath.Join(screenshotDir, filepath.Base(targetPath))
		out[pathIndex] = targetPath
	}
	return out, targetPath
}

func defaultRunCLICommand(ctx context.Context, abBin string, args []string, stdin string, env []string) (cliExecResult, error) {
	cmd := exec.CommandContext(ctx, abBin, args...)
	cmd.Env = env
	if stdin != "" {
		cmd.Stdin = strings.NewReader(stdin)
	}
	stdout := &boundedBuffer{limit: maxCLIOutputBytes}
	stderr := &boundedBuffer{limit: maxCLIOutputBytes}
	cmd.Stdout = stdout
	cmd.Stderr = stderr
	cmd.WaitDelay = 3 * time.Second

	err := cmd.Run()
	res := cliExecResult{
		Stdout:    validUTF8Tail(stdout.String()),
		Stderr:    validUTF8Tail(stderr.String()),
		Truncated: stdout.Truncated() || stderr.Truncated(),
	}
	if err == nil {
		return res, nil
	}
	if errors.Is(ctx.Err(), context.DeadlineExceeded) {
		res.TimedOut = true
		res.ExitCode = -1
		return res, nil
	}
	if errors.Is(ctx.Err(), context.Canceled) {
		return res, ctx.Err()
	}
	var exitErr *exec.ExitError
	if errors.As(err, &exitErr) {
		res.ExitCode = exitErr.ExitCode()
		return res, nil
	}
	return res, err
}

func validUTF8Tail(s string) string {
	for len(s) > 0 && !utf8.ValidString(s) {
		s = s[:len(s)-1]
	}
	return s
}

func (m *Manager) executeCLI(ctx context.Context, sess *ManagedSession, abBin string, input SubagentCLIInput, shotSeq int) (SubagentCLIOutput, error) {
	if ctx.Err() != nil {
		return SubagentCLIOutput{}, &tools.ToolError{
			Code:      tools.ErrorCancelled,
			Operation: "agent_browser",
			Detail:    "browser command cancelled",
		}
	}
	cleaned, err := validateSubagentCLIArgs(input.Args)
	if err != nil {
		return SubagentCLIOutput{}, err
	}
	if len(input.Stdin) > maxCLIStdinBytes || !utf8.ValidString(input.Stdin) {
		return SubagentCLIOutput{}, &tools.ToolError{
			Code:      tools.ErrorInvalidArgument,
			Operation: "agent_browser",
			Detail:    "stdin must be valid UTF-8 and at most 64 KiB",
		}
	}

	timeout := defaultCLITimeout
	if input.TimeoutSeconds != nil {
		if *input.TimeoutSeconds < 1 || *input.TimeoutSeconds > int(maxCLITimeout/time.Second) {
			return SubagentCLIOutput{}, &tools.ToolError{
				Code:      tools.ErrorInvalidArgument,
				Operation: "agent_browser",
				Detail:    fmt.Sprintf("timeout_seconds must be between 1 and %d", int(maxCLITimeout/time.Second)),
			}
		}
		timeout = time.Duration(*input.TimeoutSeconds) * time.Second
	}

	cleaned, shotPath := normalizeScreenshotArgs(cleaned, sess.ScreenshotDir, shotSeq)
	// Always carry --cdp (and --pin-tab for live attached sessions) on every
	// CLI invocation. agent-browser computes a launchHash from connection flags
	// on every call; omitting --cdp causes a launchHash mismatch that silently
	// drops the CDP WebSocket connection and launches a fresh headless Chrome.
	fullArgs := make([]string, 0, len(cleaned)+6)
	fullArgs = append(fullArgs, "--session", sess.ABSession)
	if sess.cdpURL != "" {
		fullArgs = append(fullArgs, "--cdp", sess.cdpURL)
	}
	if sess.pinTab {
		fullArgs = append(fullArgs, "--pin-tab")
	}
	fullArgs = append(fullArgs, cleaned...)

	env := cleanBrowserEnv(m.cfg.getenv)
	if sess.ScreenshotDir != "" {
		env = append(env, "AGENT_BROWSER_SCREENSHOT_DIR="+sess.ScreenshotDir)
	}

	cmdCtx, cancel := context.WithTimeout(ctx, timeout)
	defer cancel()

	res, runErr := m.cfg.runCLICommandFn(cmdCtx, abBin, fullArgs, input.Stdin, env)
	if runErr != nil {
		if errors.Is(runErr, context.Canceled) {
			return SubagentCLIOutput{}, &tools.ToolError{
				Code:      tools.ErrorCancelled,
				Operation: "agent_browser",
				Detail:    "browser command cancelled",
			}
		}
		return SubagentCLIOutput{}, &tools.ToolError{
			Code:      tools.ErrorUnavailable,
			Operation: "agent_browser",
			Detail:    fmt.Sprintf("failed to execute agent-browser: %v", runErr),
		}
	}

	m.mu.Lock()
	sess.lastUsed = m.cfg.now()
	m.mu.Unlock()

	out := SubagentCLIOutput{
		Stdout:    strings.TrimRight(res.Stdout, "\n"),
		Stderr:    strings.TrimRight(res.Stderr, "\n"),
		ExitCode:  res.ExitCode,
		TimedOut:  res.TimedOut,
		Truncated: res.Truncated,
	}
	if shotPath != "" && res.ExitCode == 0 && !res.TimedOut {
		out.ScreenshotPath = shotPath
	}
	return out, nil
}
