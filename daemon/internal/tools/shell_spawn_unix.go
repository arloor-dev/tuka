//go:build !windows

package tools

import (
	"os/exec"
	"syscall"
)

// configureShellProcess puts the child in its own process group so a timeout can
// reap the whole group.
func configureShellProcess(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{Setpgid: true}
}

// killShellProcess kills the whole process group so background jobs do not
// outlive the command after a timeout or caller cancellation.
func killShellProcess(cmd *exec.Cmd) {
	_ = syscall.Kill(-cmd.Process.Pid, syscall.SIGKILL)
}
