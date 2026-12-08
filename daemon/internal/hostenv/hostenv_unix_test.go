//go:build !windows

package hostenv

import (
	"context"
	"os"
	"path/filepath"
	"testing"
	"time"
)

func TestUnixProbeHandlesNoisyShellAndTimeout(t *testing.T) {
	// Fake "self" executable that outputs framed env using printf.
	tmp := t.TempDir()
	fakeSelf := filepath.Join(tmp, "fake-tukad")
	fakeSelfScript := "#!/bin/sh\nprintf '__TUKA_HOSTENV_START__\\0PATH=/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin\\0CUSTOM_TOOL_HOME=/opt/tool\\0__TUKA_HOSTENV_END__\\0'\n"
	if err := os.WriteFile(fakeSelf, []byte(fakeSelfScript), 0o755); err != nil {
		t.Fatal(err)
	}

	// Fake login shell that prints noisy banner before running the -c command.
	fakeShell := filepath.Join(tmp, "zsh")
	fakeShellScript := "#!/bin/sh\necho 'noisy banner before env'\nshift\ncmd=\"$1\"\nshift\nexec /bin/sh -c \"$cmd\" \"$@\"\n"
	if err := os.WriteFile(fakeShell, []byte(fakeShellScript), 0o755); err != nil {
		t.Fatal(err)
	}

	captured, ok := probeUnixShell(context.Background(), fakeShell, fakeSelf, []string{"PATH=/usr/bin:/bin"})
	if !ok {
		t.Fatal("probeUnixShell returned ok=false")
	}
	if got := captured["PATH"]; got != "/opt/homebrew/opt/node@24/bin:/opt/homebrew/bin:/usr/bin:/bin" {
		t.Fatalf("captured PATH = %q", got)
	}
	if got := captured["CUSTOM_TOOL_HOME"]; got != "/opt/tool" {
		t.Fatalf("captured CUSTOM_TOOL_HOME = %q", got)
	}

	// Hanging shell must terminate within timeout without leaking child processes.
	hangingShell := filepath.Join(tmp, "hang-sh")
	if err := os.WriteFile(hangingShell, []byte("#!/bin/sh\nsleep 10\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	start := time.Now()
	if _, ok := runUnixShellProbe(context.Background(), hangingShell, []string{"-lc", "true"}, nil, 80*time.Millisecond); ok {
		t.Fatal("hanging shell should not return ok=true")
	}
	if elapsed := time.Since(start); elapsed > 2*time.Second {
		t.Fatalf("hanging shell timeout took too long: %s", elapsed)
	}
}
