//go:build windows

package tools

import (
	"os/exec"
	"syscall"
)

func configureSearchProcess(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
}
