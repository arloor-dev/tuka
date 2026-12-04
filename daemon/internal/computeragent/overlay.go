package computeragent

import (
	"bufio"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"log/slog"
	"net"
	"os"
	"os/exec"
	"strings"
	"sync"
	"time"
)

const (
	overlayEnabledEnv = "TUKA_COMPUTER_OVERLAY"
	overlayAddrEnv    = "TUKA_COMPUTER_OVERLAY_ADDR"

	overlayStartTimeout = 1500 * time.Millisecond
	overlayCloseTimeout = 500 * time.Millisecond
)

type overlayAddrContextKey struct{}

func withOverlayAddr(ctx context.Context, addr string) context.Context {
	if strings.TrimSpace(addr) == "" {
		return ctx
	}
	return context.WithValue(ctx, overlayAddrContextKey{}, strings.TrimSpace(addr))
}

func overlayAddrFromContext(ctx context.Context) string {
	if ctx == nil {
		return ""
	}
	if v, ok := ctx.Value(overlayAddrContextKey{}).(string); ok {
		return v
	}
	return ""
}

func isOverlayEnabled() bool {
	raw := strings.ToLower(strings.TrimSpace(os.Getenv(overlayEnabledEnv)))
	switch raw {
	case "0", "false", "off", "no":
		return false
	default:
		return true
	}
}

func isVisualActionSubcommand(args []string) bool {
	if len(args) == 0 {
		return false
	}
	first := strings.ToLower(strings.TrimSpace(args[0]))
	if (first == "win-ctl" || first == "win-ctl.exe" || first == "mac-ctl") && len(args) > 1 {
		first = strings.ToLower(strings.TrimSpace(args[1]))
	}
	switch first {
	case "click", "fill", "scroll", "key", "type":
		return true
	default:
		return false
	}
}

// overlayHandle represents a running native virtual-cursor overlay helper process.
type overlayHandle interface {
	Addr() string
	Close()
}

type processOverlayHandle struct {
	cmd    *exec.Cmd
	stdin  io.WriteCloser
	addr   string
	done   chan struct{}
	once   sync.Once
	logger *slog.Logger
}

func (h *processOverlayHandle) Addr() string {
	if h == nil {
		return ""
	}
	return h.addr
}

func (h *processOverlayHandle) Close() {
	if h == nil {
		return
	}
	h.once.Do(func() {
		if h.stdin != nil {
			_, _ = io.WriteString(h.stdin, "{\"action\":\"quit\"}\n")
			_ = h.stdin.Close()
		}
		select {
		case <-h.done:
		case <-time.After(overlayCloseTimeout):
			if h.cmd != nil && h.cmd.Process != nil {
				_ = h.cmd.Process.Kill()
			}
			select {
			case <-h.done:
			case <-time.After(300 * time.Millisecond):
			}
		}
	})
}

func startNativeOverlayProcess(ctx context.Context, bin string, logger *slog.Logger) (overlayHandle, error) {
	if strings.TrimSpace(bin) == "" {
		return nil, fmt.Errorf("empty computer control binary")
	}
	cmd := exec.CommandContext(ctx, bin, "overlay", "--idle-timeout", "180")
	configureCLICommand(cmd)

	stdin, err := cmd.StdinPipe()
	if err != nil {
		return nil, fmt.Errorf("overlay stdin pipe: %w", err)
	}
	stdout, err := cmd.StdoutPipe()
	if err != nil {
		_ = stdin.Close()
		return nil, fmt.Errorf("overlay stdout pipe: %w", err)
	}
	cmd.Stderr = io.Discard

	if err := cmd.Start(); err != nil {
		_ = stdin.Close()
		return nil, fmt.Errorf("start overlay helper: %w", err)
	}

	done := make(chan struct{})
	go func() {
		_ = cmd.Wait()
		close(done)
	}()

	type readyResult struct {
		addr string
		err  error
	}
	readyCh := make(chan readyResult, 1)
	go func() {
		scanner := bufio.NewScanner(stdout)
		for scanner.Scan() {
			line := strings.TrimSpace(scanner.Text())
			if strings.HasPrefix(line, "READY ") {
				addr := strings.TrimSpace(strings.TrimPrefix(line, "READY "))
				if addr != "" {
					readyCh <- readyResult{addr: addr}
					_, _ = io.Copy(io.Discard, stdout)
					return
				}
			}
		}
		if scanErr := scanner.Err(); scanErr != nil {
			readyCh <- readyResult{err: scanErr}
		} else {
			readyCh <- readyResult{err: io.EOF}
		}
	}()

	timer := time.NewTimer(overlayStartTimeout)
	defer timer.Stop()

	select {
	case res := <-readyCh:
		if res.err != nil || res.addr == "" {
			_ = stdin.Close()
			if cmd.Process != nil {
				_ = cmd.Process.Kill()
			}
			return nil, fmt.Errorf("overlay handshake failed: %w", res.err)
		}
		return &processOverlayHandle{
			cmd:    cmd,
			stdin:  stdin,
			addr:   res.addr,
			done:   done,
			logger: logger,
		}, nil
	case <-timer.C:
		_ = stdin.Close()
		if cmd.Process != nil {
			_ = cmd.Process.Kill()
		}
		return nil, fmt.Errorf("overlay handshake timed out after %s", overlayStartTimeout)
	case <-ctx.Done():
		_ = stdin.Close()
		if cmd.Process != nil {
			_ = cmd.Process.Kill()
		}
		return nil, ctx.Err()
	}
}

// overlaySession lazily starts at most one native virtual-cursor overlay for the
// duration of a computer_agent run, ensuring smooth cross-step cursor glides
// and deterministic cleanup when the subagent finishes or cancels.
type overlaySession struct {
	mu      sync.Mutex
	manager *Manager
	bin     string
	logger  *slog.Logger
	handle  overlayHandle
	failed  bool
	closed  bool
}

func newOverlaySession(manager *Manager, bin string, logger *slog.Logger) *overlaySession {
	return &overlaySession{
		manager: manager,
		bin:     bin,
		logger:  logger,
	}
}

func (s *overlaySession) AddrForArgs(ctx context.Context, args []string) string {
	if s == nil || !isVisualActionSubcommand(args) {
		return ""
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	if s.closed || s.failed {
		return ""
	}
	if s.handle != nil {
		return s.handle.Addr()
	}
	if !s.manager.shouldStartOverlay() {
		s.failed = true
		return ""
	}

	h, err := s.manager.startOverlay(ctx, s.bin)
	if err != nil {
		s.failed = true
		if s.logger != nil {
			s.logger.Debug("virtual cursor overlay unavailable; continuing without overlay", "error", err)
		}
		return ""
	}
	s.handle = h
	return h.Addr()
}

func (s *overlaySession) Close() {
	if s == nil {
		return
	}
	s.mu.Lock()
	h := s.handle
	s.handle = nil
	s.closed = true
	s.mu.Unlock()
	if h != nil {
		h.Close()
	}
}

// KeepStatus keeps the native on-screen notice alive across model calls.
func (s *overlaySession) KeepStatus(ctx context.Context, app string) {
	addr := s.AddrForArgs(ctx, []string{"click"})
	if addr == "" {
		return
	}
	conn, err := net.Dial("udp", addr)
	if err != nil {
		return
	}
	payload, _ := json.Marshal(map[string]any{"action": "status", "app": app, "label": "Agent 操作中 · 请勿操作此窗口 · 接管请打开 Tuka", "background": true})
	_, _ = conn.Write(payload)
	go func() {
		defer conn.Close()
		ticker := time.NewTicker(time.Second)
		defer ticker.Stop()
		for {
			select {
			case <-ctx.Done():
				return
			case <-ticker.C:
				_, _ = conn.Write(payload)
			}
		}
	}()
}
