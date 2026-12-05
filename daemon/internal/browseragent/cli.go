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

	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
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
	Stdout         string                       `json:"stdout"`
	Stderr         string                       `json:"stderr,omitempty"`
	ExitCode       int                          `json:"exit_code"`
	TimedOut       bool                         `json:"timed_out,omitempty"`
	Truncated      bool                         `json:"truncated,omitempty"`
	ScreenshotPath string                       `json:"screenshot_path,omitempty"`
	ImageWidth     int                          `json:"image_width,omitempty"`
	ImageHeight    int                          `json:"image_height,omitempty"`
	Viewport       *subagentvision.ViewportMeta `json:"viewport,omitempty"`
	VisionAttached bool                         `json:"vision_attached,omitempty"`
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
		"--screenshot-dir",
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

// normalizeScreenshotArgs confines screenshots to the current run and gives
// explicit filenames a step prefix too, so repeated names cannot overwrite
// earlier evidence. Supports
// `agent-browser screenshot [selector] [path]`, and returns the target path so
// the subagent can attach it directly or inspect it with inspect_image.
func normalizeScreenshotArgs(args []string, screenshotDir string, seq int) ([]string, string) {
	if len(args) == 0 || strings.ToLower(args[0]) != "screenshot" {
		return args, ""
	}
	var positional []int
	skipNext := false
	for i := 1; i < len(args); i++ {
		if skipNext {
			skipNext = false
			continue
		}
		a := args[i]
		if strings.HasPrefix(a, "-") {
			switch a {
			case "--screenshot-dir", "--screenshot-format", "--screenshot-quality", "--threshold", "--selector", "-s":
				skipNext = true
			}
			continue
		}
		positional = append(positional, i)
	}
	out := append([]string(nil), args...)
	var targetPath string
	pathIndex := -1
	switch len(positional) {
	case 0:
		// No selector and no output path.
	case 1:
		cand := args[positional[0]]
		if looksLikeScreenshotFilePath(cand) {
			targetPath = cand
			pathIndex = positional[0]
		}
		// Otherwise the single positional argument is a CSS selector / ref;
		// append a generated output path below.
	default:
		// First positional arg is selector; second is output path.
		targetPath = args[positional[1]]
		pathIndex = positional[1]
	}
	if targetPath == "" {
		if screenshotDir == "" {
			return out, ""
		}
		targetPath = filepath.Join(screenshotDir, fmt.Sprintf("shot-%d.png", seq))
		out = append(out, targetPath)
		return out, targetPath
	}
	if screenshotDir != "" {
		// Normalize Windows separators too, including when parsing on Unix.
		base := filepath.Base(strings.ReplaceAll(targetPath, `\`, "/"))
		targetPath = filepath.Join(screenshotDir, fmt.Sprintf("shot-%d-%s", seq, base))
		out[pathIndex] = targetPath
	}
	return out, targetPath
}

func looksLikeScreenshotFilePath(arg string) bool {
	trimmed := strings.TrimSpace(arg)
	if trimmed == "" {
		return false
	}
	switch strings.ToLower(filepath.Ext(trimmed)) {
	case ".png", ".jpg", ".jpeg", ".webp", ".gif":
		return true
	}
	// Windows drive-letter paths (e.g. C:\shots\out or C:/shots/out).
	if len(trimmed) >= 3 &&
		((trimmed[0] >= 'a' && trimmed[0] <= 'z') || (trimmed[0] >= 'A' && trimmed[0] <= 'Z')) &&
		trimmed[1] == ':' && (trimmed[2] == '\\' || trimmed[2] == '/') {
		return true
	}
	// Explicit Unix/Windows relative or home paths.
	if strings.HasPrefix(trimmed, "/") ||
		strings.HasPrefix(trimmed, "~/") || strings.HasPrefix(trimmed, `~\`) ||
		strings.HasPrefix(trimmed, "./") || strings.HasPrefix(trimmed, `.\`) ||
		strings.HasPrefix(trimmed, "../") || strings.HasPrefix(trimmed, `..\`) {
		return true
	}
	// Reject obvious CSS selectors / refs (including Tailwind escaped class selectors like .min-h-\[504px\]).
	switch trimmed[0] {
	case '@', '#', '.', '[', ':', '>', '+', '*':
		return false
	}
	if strings.ContainsAny(trimmed, "[]()=\"'>, :") {
		return false
	}
	if strings.ContainsAny(trimmed, `/\`) {
		return true
	}
	return false
}

func inspectScreenshotArgs(args []string) (isScreenshot, isFullPage, hasSelector bool) {
	if len(args) == 0 {
		return false, false, false
	}
	if strings.EqualFold(strings.TrimSpace(args[0]), "agent-browser") {
		args = args[1:]
	}
	if len(args) == 0 || !strings.EqualFold(strings.TrimSpace(args[0]), "screenshot") {
		return false, false, false
	}
	isScreenshot = true
	positional := 0
	var firstPos string
	skipNext := false
	for i := 1; i < len(args); i++ {
		if skipNext {
			skipNext = false
			continue
		}
		a := strings.TrimSpace(args[i])
		if strings.HasPrefix(a, "-") {
			switch a {
			case "--full", "-f":
				isFullPage = true
			case "--selector", "-s":
				hasSelector = true
				skipNext = true
			case "--screenshot-dir", "--screenshot-format", "--screenshot-quality", "--threshold":
				skipNext = true
			default:
				if strings.HasPrefix(a, "--selector=") || strings.HasPrefix(a, "-s=") {
					hasSelector = true
				}
			}
			continue
		}
		positional++
		if positional == 1 {
			firstPos = a
		}
	}
	if positional >= 2 || (positional == 1 && !looksLikeScreenshotFilePath(firstPos)) {
		hasSelector = true
	}
	return isScreenshot, isFullPage, hasSelector
}

func defaultRunCLICommand(ctx context.Context, abBin string, args []string, stdin string, env []string) (cliExecResult, error) {
	cmd := exec.CommandContext(ctx, abBin, args...)
	configureCLICommand(cmd)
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

	journal, _ := ctx.Value(subagentrun.ContextKey{}).(*subagentrun.Run)
	screenshotDir := sess.ScreenshotDir
	if journal != nil {
		screenshotDir = journal.ScreenshotDir
	}
	cleaned, shotPath := normalizeScreenshotArgs(cleaned, screenshotDir, shotSeq)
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
	if screenshotDir != "" {
		env = append(env, "AGENT_BROWSER_SCREENSHOT_DIR="+screenshotDir)
	}

	attempt := 0
	runOnce := func() (cliExecResult, error) {
		cmdCtx, cancel := context.WithTimeout(ctx, timeout)
		defer cancel()
		attempt++
		started := time.Now()
		commandID := 0
		if journal != nil {
			commandID = journal.NextCommand()
			source := "subagent"
			if shotSeq == 0 {
				source = "host"
			}
			journal.Record("command_start", map[string]any{
				"command_id": commandID, "browser_step": shotSeq, "source": source,
				"attempt": attempt, "args": subagentrun.CLIArgs(cleaned), "timeout_ms": timeout.Milliseconds(),
			})
		}
		res, err := m.cfg.runCLICommandFn(cmdCtx, abBin, fullArgs, input.Stdin, env)
		if journal != nil {
			stdout, stderr := res.Stdout, res.Stderr
			errText := ""
			if err != nil {
				errText = err.Error()
			}
			if subagentrun.PrivateCLIOutput(cleaned) {
				stdout, stderr = "<redacted>", "<redacted>"
				if errText != "" {
					errText = "<redacted>"
				}
			}
			journal.Record("command_end", map[string]any{
				"command_id": commandID, "browser_step": shotSeq, "attempt": attempt,
				"duration_ms": time.Since(started).Milliseconds(), "exit_code": res.ExitCode,
				"timed_out": res.TimedOut, "truncated": res.Truncated,
				"stdout": subagentrun.BoundedData(stdout), "stderr": subagentrun.BoundedData(stderr),
				"stdout_bytes": len(res.Stdout), "stderr_bytes": len(res.Stderr), "error": truncateUTF8(errText, 4096),
				"screenshot_path": shotPath,
			})
		}
		return res, err
	}

	res, runErr := runOnce()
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

	// Self-heal wedged CDP connections when running through the browser extension relay:
	// agent-browser's background daemon blocks subsequent commands while waiting on
	// a hung CDP call. Resetting the relay's CDP socket immediately unblocks the
	// daemon so it reconnects cleanly without requiring a manual extension reconnect.
	if sess.Mode == ModeExtension && m.relay != nil && ctx.Err() == nil {
		switch {
		case res.TimedOut:
			recovered := m.recoverExtensionConnection(ctx, sess, "cli_timeout")
			if recovered && isIdempotentReadCommand(cleaned) {
				if retryRes, retryErr := runOnce(); retryErr == nil {
					res = retryRes
				}
			} else if recovered {
				note := "[tuka] CDP bridge connection timed out and was automatically reset; retry or inspect current page state."
				if strings.TrimSpace(res.Stderr) == "" {
					res.Stderr = note
				} else {
					res.Stderr = strings.TrimRight(res.Stderr, "\n") + "\n" + note
				}
			}
		case res.ExitCode != 0 && isTransientExtensionDisconnectError(res):
			if m.recoverExtensionConnection(ctx, sess, "transient_cdp_error") {
				if retryRes, retryErr := runOnce(); retryErr == nil {
					res = retryRes
				}
			}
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

func actionLabel(args []string) string {
	if len(args) == 0 {
		return ""
	}
	first := strings.TrimSpace(args[0])
	if strings.EqualFold(first, "agent-browser") {
		if len(args) < 2 {
			return ""
		}
		first = strings.TrimSpace(args[1])
	}
	return first
}

func (m *Manager) recoverExtensionConnection(ctx context.Context, sess *ManagedSession, reason string) bool {
	if m == nil || m.relay == nil || sess == nil || sess.Mode != ModeExtension {
		return false
	}
	m.relay.ResetCDPClient(reason)

	probeCtx, probeCancel := context.WithTimeout(ctx, defaultRelayProbeTimeout)
	probeErr := m.relay.PingExtension(probeCtx)
	probeCancel()
	if probeErr == nil && m.relay.Connected() {
		return true
	}

	m.cfg.Logger.Warn("browser extension unhealthy after CLI failure; waiting for auto-reconnect",
		"reason", reason, "error", probeErr)
	waitCtx, waitCancel := context.WithTimeout(ctx, defaultRelayReconnectGrace)
	ok := m.relay.WaitConnected(waitCtx)
	waitCancel()
	return ok
}

func isIdempotentReadCommand(args []string) bool {
	if len(args) == 0 {
		return false
	}
	switch strings.ToLower(strings.TrimSpace(args[0])) {
	case "get", "snapshot", "read", "screenshot":
		return true
	case "tab":
		return len(args) >= 2 && strings.ToLower(strings.TrimSpace(args[1])) == "list"
	default:
		return false
	}
}

func isTransientExtensionDisconnectError(res cliExecResult) bool {
	if res.TimedOut || res.ExitCode == 0 {
		return false
	}
	combined := strings.ToLower(res.Stderr + "\n" + res.Stdout)
	if strings.Contains(combined, "tab_gone") {
		return false
	}
	for _, needle := range []string{
		"unknown or detached sessionid",
		"browser extension not connected",
		"client session reset",
		"503 service unavailable",
		"connection closed",
		"connection reset",
		"connection refused",
		"session closed",
		"target closed",
		"broken pipe",
		"unexpected eof",
	} {
		if strings.Contains(combined, needle) {
			return true
		}
	}
	if strings.Contains(combined, "websocket") {
		for _, sub := range []string{"closed", "disconnect", "error", "reset", "eof", "failed", "broken"} {
			if strings.Contains(combined, sub) {
				return true
			}
		}
	}
	return false
}
