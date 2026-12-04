//go:build !windows

package agentworker

import "os/exec"

func configureCommand(cmd *exec.Cmd) {}
