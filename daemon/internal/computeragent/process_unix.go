//go:build !windows

package computeragent

import "os/exec"

func configureCLICommand(_ *exec.Cmd) {}
