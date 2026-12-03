//go:build windows

package tools

import "os/exec"

// configureShellProcess is a no-op on Windows: syscall.SysProcAttr has no
// process-group (Setpgid) equivalent there.
func configureShellProcess(cmd *exec.Cmd) {
}

// killShellProcess kills only the shell process on Windows, which lacks
// process-group signals; grandchildren may outlive the shell after a timeout.
func killShellProcess(cmd *exec.Cmd) {
	_ = cmd.Process.Kill()
}
