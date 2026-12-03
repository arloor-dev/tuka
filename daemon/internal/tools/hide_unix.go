//go:build !windows

package tools

import "os/exec"

func configureSearchProcess(_ *exec.Cmd) {}
