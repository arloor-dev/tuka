//go:build windows

package usermemory

import "os"

// syncDirectory is a no-op on Windows because FlushFileBuffers on a directory
// handle fails with ERROR_ACCESS_DENIED.
func syncDirectory(_ *os.Root, _ string) error {
	return nil
}
