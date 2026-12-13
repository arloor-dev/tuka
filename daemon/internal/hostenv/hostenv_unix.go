//go:build !windows

package hostenv

import (
	"bytes"
	"context"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"time"
)

const unixProbeTimeout = 5 * time.Second

func startPlatform(ctx context.Context, logger *slog.Logger) {
	if os.Getenv(probeGuardEnv) != "" {
		return
	}

	initialPath := os.Getenv("PATH")
	initialEnv := append([]string(nil), os.Environ()...)

	// Synchronously enrich PATH with existing standard platform directories so
	// bootstrap LookPath calls (e.g. rg, bash) succeed immediately even before
	// the async login-shell probe finishes.
	applyUnixFallbackPath()

	stateMu.Lock()
	if started {
		stateMu.Unlock()
		return
	}
	started = true
	ch := make(chan struct{})
	readyCh = ch
	stateMu.Unlock()

	go func() {
		defer close(ch)
		hydrateUnixFromLoginShell(ctx, initialPath, initialEnv, logger)
	}()
}

func localEnvironPlatform(_ context.Context) []string {
	return os.Environ()
}

func hydrateUnixFromLoginShell(ctx context.Context, initialPath string, initialEnv []string, logger *slog.Logger) {
	shellPath := resolveUserLoginShell(os.Getenv("SHELL"))
	if shellPath == "" {
		return
	}
	selfExe, err := os.Executable()
	if err != nil || strings.TrimSpace(selfExe) == "" {
		return
	}

	captured, ok := probeUnixShell(ctx, shellPath, selfExe, initialEnv)
	if !ok || len(captured) == 0 {
		if logger != nil {
			logger.Debug("hostenv login shell probe produced no environment; keeping fallback PATH", "shell", shellPath)
		}
		return
	}

	mergedVars := applyCapturedUnixEnv(initialPath, captured)
	if logger != nil {
		logger.Info("hydrated local host environment from login shell", "shell", shellPath, "applied_vars", mergedVars)
	}
}

func resolveUserLoginShell(configured string) string {
	candidates := make([]string, 0, 4)
	if trimmed := strings.TrimSpace(configured); trimmed != "" {
		candidates = append(candidates, trimmed)
	}
	if runtime.GOOS == "darwin" {
		candidates = append(candidates, "/bin/zsh", "/bin/bash", "/bin/sh")
	} else {
		candidates = append(candidates, "/bin/bash", "/bin/zsh", "/bin/sh")
	}
	for _, candidate := range candidates {
		if info, err := os.Stat(candidate); err == nil && !info.IsDir() {
			return candidate
		}
	}
	return ""
}

func unixProbeAttempts(shellPath, selfExe string) [][]string {
	base := strings.ToLower(filepath.Base(shellPath))
	switch base {
	case "zsh", "bash":
		return [][]string{
			{"-ilc", `exec "$1" ` + PrintEnvArg, "_", selfExe},
			{"-lc", `exec "$1" ` + PrintEnvArg, "_", selfExe},
		}
	case "fish":
		return [][]string{
			{"-lc", `exec $argv[1] ` + PrintEnvArg, selfExe},
		}
	default:
		return [][]string{
			{"-lc", `exec "$1" ` + PrintEnvArg, "_", selfExe},
		}
	}
}

func probeUnixShell(parentCtx context.Context, shellPath, selfExe string, probeEnv []string) (map[string]string, bool) {
	if parentCtx == nil {
		parentCtx = context.Background()
	}
	for _, args := range unixProbeAttempts(shellPath, selfExe) {
		captured, ok := runUnixShellProbe(parentCtx, shellPath, args, probeEnv, unixProbeTimeout)
		if ok && len(captured) > 0 {
			return captured, true
		}
	}
	return nil, false
}

func runUnixShellProbe(parentCtx context.Context, shellPath string, args []string, probeEnv []string, timeout time.Duration) (map[string]string, bool) {
	probeCtx, cancel := context.WithTimeout(parentCtx, timeout)
	defer cancel()

	cmd := exec.Command(shellPath, args...)
	cmd.Stdin = nil
	if len(probeEnv) == 0 {
		probeEnv = os.Environ()
	}
	cmd.Env = append(append([]string(nil), probeEnv...), probeGuardEnv+"=1")
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}

	var stdout bytes.Buffer
	cmd.Stdout = &stdout
	cmd.Stderr = nil

	if err := cmd.Start(); err != nil {
		return nil, false
	}

	done := make(chan struct{})
	go func() { _ = cmd.Wait(); close(done) }()

	select {
	case <-done:
		// Even if a startup rc emitted a non-zero status earlier, accept the
		// output as long as our framed marker payload is complete.
		return ParseFramedEnv(stdout.Bytes())
	case <-probeCtx.Done():
		if cmd.Process != nil && cmd.Process.Pid > 0 {
			_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
		}
		select {
		case <-done:
		case <-time.After(250 * time.Millisecond):
			// Wait may still be copying output into stdout.
			return nil, false
		}
		return ParseFramedEnv(stdout.Bytes())
	}
}

func applyUnixFallbackPath() {
	fallbackDirs := existingUnixFallbackDirs(runtime.GOOS, os.Getenv("HOME"))
	if len(fallbackDirs) == 0 {
		return
	}
	currentPath := os.Getenv("PATH")
	var merged string
	if isMinimalMacOSGUIPath(runtime.GOOS, currentPath) {
		// On macOS GUI launch (PATH=/usr/bin:/bin:/usr/sbin:/sbin), place
		// Homebrew and local user bin directories ahead of /usr/bin so
		// Homebrew tools are not shadowed by Apple stubs.
		merged = MergePath(runtime.GOOS, "", strings.Join(fallbackDirs, ":"), strings.Split(currentPath, ":"))
	} else {
		merged = MergePath(runtime.GOOS, currentPath, "", fallbackDirs)
	}
	if merged != "" && merged != currentPath {
		_ = os.Setenv("PATH", merged)
	}
}

func isMinimalMacOSGUIPath(goos, pathVal string) bool {
	if goos != "darwin" {
		return false
	}
	parts := strings.Split(strings.TrimSpace(pathVal), ":")
	if len(parts) == 0 {
		return true
	}
	for _, p := range parts {
		p = strings.TrimSpace(p)
		if p == "" {
			continue
		}
		switch p {
		case "/usr/bin", "/bin", "/usr/sbin", "/sbin":
		default:
			return false
		}
	}
	return true
}

func existingUnixFallbackDirs(goos, home string) []string {
	candidates := make([]string, 0, 10)
	if goos == "darwin" {
		candidates = append(candidates,
			"/opt/homebrew/bin",
			"/opt/homebrew/sbin",
			"/usr/local/bin",
			"/usr/local/sbin",
		)
	} else {
		candidates = append(candidates,
			"/usr/local/bin",
			"/usr/local/sbin",
		)
	}
	if home = strings.TrimSpace(home); home != "" {
		candidates = append(candidates,
			filepath.Join(home, ".local", "bin"),
			filepath.Join(home, "go", "bin"),
			filepath.Join(home, ".cargo", "bin"),
			filepath.Join(home, "bin"),
		)
	}
	existing := make([]string, 0, len(candidates))
	for _, dir := range candidates {
		if info, err := os.Stat(dir); err == nil && info.IsDir() {
			existing = append(existing, dir)
		}
	}
	return existing
}

func applyCapturedUnixEnv(initialPath string, captured map[string]string) int {
	applied := 0
	proxyUpdated := false
	if capturedPath := strings.TrimSpace(captured["PATH"]); capturedPath != "" {
		fallback := []string{"/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"}
		merged := MergePath(runtime.GOOS, initialPath, capturedPath, fallback)
		if merged != "" && merged != os.Getenv("PATH") {
			if err := os.Setenv("PATH", merged); err == nil {
				applied++
			}
		}
	}
	for k, v := range captured {
		if k == "PATH" || IsSensitiveKey(k) || IsTransientShellKey(k) {
			continue
		}
		if strings.TrimSpace(os.Getenv(k)) != "" {
			continue
		}
		if err := os.Setenv(k, v); err == nil {
			applied++
			if isProxyEnvKey(k) {
				proxyUpdated = true
			}
		}
	}
	if proxyUpdated {
		notifyProxyEnvChanged()
	}
	return applied
}
