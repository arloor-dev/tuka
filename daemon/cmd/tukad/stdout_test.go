package main

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"os"
	"os/exec"
	"strings"
	"testing"

	larkcore "github.com/larksuite/oapi-sdk-go/v3/core"
)

func TestReserveHandshakeStdoutRedirectsThirdPartyLogsToStderr(t *testing.T) {
	if os.Getenv("TUKA_TEST_HANDSHAKE_HELPER") == "1" {
		handshakeOut := reserveHandshakeStdout()
		// Simulate third-party SDK loggers writing directly to os.Stdout (like oapi-sdk-go).
		larkcore.NewEventLogger().Info(context.Background(), "event-dispatch is ready")
		_, _ = fmt.Fprintln(os.Stdout, "stray stdout line")

		payload, _ := json.Marshal(map[string]any{
			"ready": true,
			"addr":  "127.0.0.1:18789",
			"pid":   os.Getpid(),
		})
		_, _ = fmt.Fprintln(handshakeOut, string(payload))
		_ = handshakeOut.Sync()
		if handshakeOut != os.Stderr {
			_ = handshakeOut.Close()
		}
		// Subsequent writes to os.Stdout must still go to stderr without crashing.
		larkcore.NewEventLogger().Info(context.Background(), "post-handshake sdk log")
		return
	}

	cmd := exec.Command(os.Args[0], "-test.run=^TestReserveHandshakeStdoutRedirectsThirdPartyLogsToStderr$")
	cmd.Env = append(os.Environ(), "TUKA_TEST_HANDSHAKE_HELPER=1")
	var stdoutBuf, stderrBuf bytes.Buffer
	cmd.Stdout = &stdoutBuf
	cmd.Stderr = &stderrBuf

	if err := cmd.Run(); err != nil {
		t.Fatalf("helper process failed: %v\nstdout: %s\nstderr: %s", err, stdoutBuf.String(), stderrBuf.String())
	}

	stdoutLines := strings.Split(strings.TrimSpace(stdoutBuf.String()), "\n")
	if len(stdoutLines) != 1 {
		t.Fatalf("expected exactly 1 handshake line on stdout, got %d:\n%s", len(stdoutLines), stdoutBuf.String())
	}
	var handshake struct {
		Ready bool   `json:"ready"`
		Addr  string `json:"addr"`
		PID   int    `json:"pid"`
	}
	if err := json.Unmarshal([]byte(stdoutLines[0]), &handshake); err != nil {
		t.Fatalf("stdout line is not valid handshake JSON: %v (line=%q)", err, stdoutLines[0])
	}
	if !handshake.Ready || handshake.Addr != "127.0.0.1:18789" || handshake.PID == 0 {
		t.Fatalf("unexpected handshake payload: %+v", handshake)
	}

	stderrText := stderrBuf.String()
	for _, want := range []string{"event-dispatch is ready", "stray stdout line", "post-handshake sdk log"} {
		if !strings.Contains(stderrText, want) {
			t.Fatalf("expected stderr to contain %q, got:\n%s", want, stderrText)
		}
	}
}
