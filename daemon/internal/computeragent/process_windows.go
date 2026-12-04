//go:build windows

package computeragent

import (
	"os/exec"
	"syscall"
)

func configureCLICommand(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
}
