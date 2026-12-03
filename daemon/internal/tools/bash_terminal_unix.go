//go:build !windows

package tools

import (
	"io"
	"os/exec"

	"github.com/creack/pty"
)

func startBashPTY(command *exec.Cmd, rows, columns int) (bashSessionProcess, error) {
	// command() configures an ordinary child process group. A PTY instead needs
	// a new session and controlling terminal; pty.StartWithSize installs those
	// SysProcAttr values and the resulting session leader still has PGID == PID.
	command.SysProcAttr = nil
	terminal, err := pty.StartWithSize(command, &pty.Winsize{Rows: uint16(rows), Cols: uint16(columns)})
	if err != nil {
		return bashSessionProcess{}, err
	}
	return bashSessionProcess{
		input: terminal, readers: []sessionReader{{reader: terminal, stream: streamPTY}},
		closers: []io.Closer{terminal},
	}, nil
}
