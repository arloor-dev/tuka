//go:build windows

package main

import "os"

// reserveHandshakeStdout keeps the original stdout handle for the readiness
// handshake and redirects Go-level os.Stdout writes to stderr.
func reserveHandshakeStdout() *os.File {
	orig := os.Stdout
	os.Stdout = os.Stderr
	return orig
}
