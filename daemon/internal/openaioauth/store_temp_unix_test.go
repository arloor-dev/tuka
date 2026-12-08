//go:build !windows

package openaioauth

import (
	"os"
	"testing"
)

func assertPrivateStore(t *testing.T, path string) {
	t.Helper()
	info, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat store: %v", err)
	}
	if mode := info.Mode().Perm(); mode != 0o600 {
		t.Fatalf("store mode = %o, want 0600", mode)
	}
}
