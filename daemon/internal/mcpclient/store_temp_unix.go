//go:build !windows

package mcpclient

import "os"

func createPrivateStoreTemp(dir string) (*os.File, error) {
	f, err := os.CreateTemp(dir, ".tuka-mcp-*")
	if err != nil {
		return nil, err
	}
	if err := f.Chmod(0o600); err != nil {
		_ = f.Close()
		_ = os.Remove(f.Name())
		return nil, err
	}
	return f, nil
}
