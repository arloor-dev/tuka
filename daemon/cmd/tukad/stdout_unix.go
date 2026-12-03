//go:build !windows

package main

import (
	"os"

	"golang.org/x/sys/unix"
)

// reserveHandshakeStdout duplicates stdout onto a private close-on-exec file
// descriptor for the single-line JSON readiness handshake and redirects fd 1 /
// os.Stdout to stderr so third-party stdout loggers (such as Feishu SDK's
// default event logger) cannot corrupt the sidecar handshake or trigger SIGPIPE
// after the parent stops reading stdout.
func reserveHandshakeStdout() *os.File {
	outFd := int(os.Stdout.Fd())
	errFd := int(os.Stderr.Fd())
	dupFd, err := unix.FcntlInt(uintptr(outFd), unix.F_DUPFD_CLOEXEC, 0)
	if err != nil {
		orig := os.Stdout
		os.Stdout = os.Stderr
		return orig
	}
	if outFd != errFd {
		if err := unix.Dup2(errFd, outFd); err != nil {
			_ = unix.Close(dupFd)
			orig := os.Stdout
			os.Stdout = os.Stderr
			return orig
		}
	}
	os.Stdout = os.Stderr
	return os.NewFile(uintptr(dupFd), "handshake-stdout")
}
