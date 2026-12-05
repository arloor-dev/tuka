//go:build !windows

package browseragent

import (
	"context"
	"os/exec"
	"runtime"
	"strings"
	"syscall"
	"time"
)

func configureBrowserProcess(cmd *exec.Cmd, _ bool) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
}

func launchLiveBrowser(ctx context.Context, spec BrowserSpec, env []string) error {
	var profileArgs []string
	if strings.TrimSpace(spec.ProfileDir) != "" {
		profileArgs = []string{"--profile-directory=" + spec.ProfileDir}
	}
	if runtime.GOOS == "darwin" {
		if app := darwinAppBundlePath(spec.ExecutablePath); app != "" {
			args := []string{"-g", "-a", app}
			if len(profileArgs) > 0 {
				args = append(args, "--args")
				args = append(args, profileArgs...)
			}
			cmd := exec.CommandContext(ctx, "/usr/bin/open", args...)
			cmd.Env = env
			if err := cmd.Run(); err == nil {
				return nil
			}
		}
	}
	if err := ctx.Err(); err != nil {
		return err
	}
	cmd := exec.Command(spec.ExecutablePath, profileArgs...)
	cmd.Env = env
	configureBrowserProcess(cmd, true)
	if err := cmd.Start(); err != nil {
		return err
	}
	go func() { _ = cmd.Wait() }()
	return nil
}

func configureCLICommand(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
	cmd.Cancel = func() error {
		if cmd.Process == nil || cmd.Process.Pid <= 0 {
			return nil
		}
		// Terminate the CLI process group immediately on context cancellation
		// so orphaned helpers cannot hold stdout/stderr pipes open.
		return syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
	}
}

func terminateProcessTree(cmd *exec.Cmd, done <-chan struct{}) {
	if cmd == nil || cmd.Process == nil {
		return
	}
	pid := cmd.Process.Pid
	if pid <= 0 {
		return
	}
	// Terminate the whole process group (browser + renderer/GPU helpers).
	_ = syscall.Kill(-pid, syscall.SIGTERM)
	select {
	case <-done:
		return
	case <-time.After(3 * time.Second):
	}
	_ = syscall.Kill(-pid, syscall.SIGKILL)
	select {
	case <-done:
	case <-time.After(2 * time.Second):
	}
}
