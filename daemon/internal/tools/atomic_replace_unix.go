//go:build !windows

package tools

import "os"

func publishFile(source, destination string, overwrite bool) error {
	if overwrite {
		return os.Rename(source, destination)
	}
	// Stage in the same directory and never clobber a concurrent creator.
	return os.Link(source, destination)
}

func syncDirectory(path string) error {
	directory, err := os.Open(path)
	if err != nil {
		return err
	}
	if err := directory.Sync(); err != nil {
		_ = directory.Close()
		return err
	}
	return directory.Close()
}
