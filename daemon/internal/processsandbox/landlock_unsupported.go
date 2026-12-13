//go:build !linux

package processsandbox

import "fmt"

const minimumDatabaseProtectionABI = 3

func restrictLandlock([]string, []string) (int, error) {
	return 0, fmt.Errorf("landlock is only supported on Linux")
}

func replaceProcess(string, []string, []string) error {
	return fmt.Errorf("landlock is only supported on Linux")
}
