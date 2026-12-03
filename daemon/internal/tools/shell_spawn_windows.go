//go:build windows

package tools

import (
	"os/exec"
	"strconv"
	"syscall"
)

// configureShellProcess hides the spawned console window on Windows so headless
// tukad sidecars do not flash terminal windows during tool execution.
func configureShellProcess(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
}

// killShellProcess terminates the shell process tree on Windows so grandchildren
// do not outlive a timed-out or canceled command.
func killShellProcess(cmd *exec.Cmd) {
	if cmd == nil || cmd.Process == nil {
		return
	}
	pid := cmd.Process.Pid
	if pid > 0 {
		tk := exec.Command("taskkill", "/T", "/F", "/PID", strconv.Itoa(pid))
		tk.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
		_ = tk.Run()
	}
	_ = cmd.Process.Kill()
}
