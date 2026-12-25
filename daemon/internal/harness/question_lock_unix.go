//go:build !windows

package harness

import (
	"os"

	"golang.org/x/sys/unix"
)

func lockQuestionDispatcher(f *os.File) error {
	return unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB)
}
