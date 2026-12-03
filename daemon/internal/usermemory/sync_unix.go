//go:build !windows

package usermemory

import "os"

func syncDirectory(r *os.Root, name string) error {
	f, err := r.Open(name)
	if err != nil {
		return err
	}
	defer f.Close()
	return f.Sync()
}
