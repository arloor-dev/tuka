//go:build !windows

package workspace

import "os/exec"

func hideGitWindow(_ *exec.Cmd) {}
