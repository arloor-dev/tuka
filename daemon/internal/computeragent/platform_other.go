//go:build !darwin

package computeragent

import "runtime"

func hostPlatform() (string, string) {
	return runtime.GOOS, ""
}
