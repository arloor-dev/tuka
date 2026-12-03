//go:build !linux

package processsandbox

import "fmt"

const minimumDatabaseProtectionABI = 3

func restrictLandlock([]string, []string) (int, error) {
	return 0, fmt.Errorf("Landlock is only supported on Linux")
}

func replaceProcess(string, []string, []string) error {
	return fmt.Errorf("Landlock is only supported on Linux")
}
