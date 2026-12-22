//go:build !windows

package usermemory

import (
	"errors"
	"os"

	"golang.org/x/sys/unix"
)

func lockDirectory(f *os.File) error { return unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB) }

func isLockContended(err error) bool {
	return errors.Is(err, unix.EWOULDBLOCK) || errors.Is(err, unix.EAGAIN)
}
