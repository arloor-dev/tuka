//go:build windows

package tools

import "os/exec"

// configureBashProcess is a no-op on Windows: syscall.SysProcAttr has no
// process-group (Setpgid) equivalent there.
func configureBashProcess(cmd *exec.Cmd) {
}

// killBashProcess kills only the shell process on Windows, which lacks
// process-group signals; grandchildren may outlive the shell after a timeout.
func killBashProcess(cmd *exec.Cmd) {
	_ = cmd.Process.Kill()
}
