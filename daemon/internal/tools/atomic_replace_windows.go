//go:build windows

package tools

import "golang.org/x/sys/windows"

func publishFile(source, destination string, overwrite bool) error {
	sourcePath, err := windows.UTF16PtrFromString(source)
	if err != nil {
		return err
	}
	destinationPath, err := windows.UTF16PtrFromString(destination)
	if err != nil {
		return err
	}
	flags := uint32(windows.MOVEFILE_WRITE_THROUGH)
	if overwrite {
		flags |= windows.MOVEFILE_REPLACE_EXISTING
	}
	return windows.MoveFileEx(sourcePath, destinationPath, flags)
}

// MoveFileEx with MOVEFILE_WRITE_THROUGH flushes the replacement before it
// returns. Opening and syncing a directory is not supported by Windows.
func syncDirectory(string) error {
	return nil
}
