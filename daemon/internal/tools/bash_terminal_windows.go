//go:build windows

package tools

import (
	"errors"
	"os/exec"
)

func startBashPTY(_ *exec.Cmd, _, _ int) (bashSessionProcess, error) {
	return bashSessionProcess{}, errors.New("pseudo-terminal sessions are unavailable on Windows")
}
