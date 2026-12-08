//go:build !windows

package openaioauth

import "os"

func createPrivateStoreTemp(dir string) (*os.File, error) {
	f, err := os.CreateTemp(dir, ".tuka-openai-oauth-*")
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
