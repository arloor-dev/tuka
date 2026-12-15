package computeragent

import "golang.org/x/sys/unix"

func hostPlatform() (string, string) {
	// Read the product version, not the Darwin kernel release. If unavailable,
	// leave desktop control disabled without affecting the rest of tukad.
	version, _ := unix.Sysctl("kern.osproductversion")
	return "darwin", version
}
