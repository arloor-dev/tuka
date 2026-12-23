//go:build windows

package terminal

import (
	"bytes"
	"context"
	"errors"
	"os"
	"path/filepath"
	"testing"
	"time"
)

// Run the compiled test beside the pinned conpty.dll and OpenConsole.exe.
// go test normally runs from a temporary folder without the distribution.
func TestWindowsConPTYGraphics(t *testing.T) {
	if _, err := loadConPTY(); err != nil {
		if os.Getenv("TUKA_TEST_CONPTY") == "1" {
			t.Fatal(err)
		}
		t.Skip("run the packaged Windows terminal test with TUKA_TEST_CONPTY=1")
	}
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	shell := filepath.Join(os.Getenv("SystemRoot"), "System32", "WindowsPowerShell", "v1.0", "powershell.exe")
	const script = `[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false);[Console]::Write("READY");$x=[Console]::ReadLine();[Console]::Write($x+"|"+$env:TERM_PROGRAM+"|"+[Console]::WindowWidth+"|"+[char]27+"_Ga=T,f=32,s=1,v=1,i=7,q=2;/wAA/w=="+[char]27+"\");Start-Sleep -Milliseconds 200`
	m := NewManager(Options{Command: []string{shell, "-NoProfile", "-Command", script}})
	defer m.CloseAll(context.Background())
	s, err := m.Create(dir, dir, "fixture", Size{Cols: 80, Rows: 24})
	if err != nil {
		t.Fatal(err)
	}
	a, err := s.Attach(0)
	if err != nil {
		t.Fatal(err)
	}
	defer a.Detach()
	ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
	defer cancel()
	var data []byte
	sent := false
	for {
		f, ok := a.Next()
		if !ok {
			t.Fatal("displaced")
		}
		switch f.Type {
		case Output:
			data = append(data, f.Payload...)
			if !sent && bytes.Contains(data, []byte("READY")) {
				if err := s.Resize(Size{Cols: 101, Rows: 30}); err != nil {
					t.Fatal(err)
				}
				if err := s.InputAt(ctx, []byte("bad\r"), nil, 1); !errors.Is(err, ErrGeneration) {
					t.Fatal("generation", err)
				}
				if err := s.Input(ctx, []byte("test42\r"), nil); err != nil {
					t.Fatal(err)
				}
				sent = true
			}
		case ExitFrame:
			if !bytes.Contains(data, []byte("test42|ghostty|101|")) || !bytes.Contains(data, []byte("\x1b_Ga=T,f=32,s=1,v=1,i=7,q=2;/wAA/w==\x1b\\")) {
				t.Fatalf("missing output: %q", data)
			}
			return
		case 0:
			select {
			case <-a.Wake():
			case <-ctx.Done():
				t.Fatalf("timeout: %q", data)
			}
		}
	}
}
