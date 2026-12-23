//go:build unix

package terminal

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"os"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func openTestSession(t *testing.T, opts Options) (*Manager, *Session, *Attachment) {
	t.Helper()
	dir, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	m := NewManager(opts)
	t.Cleanup(func() {
		ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
		defer cancel()
		m.CloseAll(ctx)
	})
	s, err := m.Create(dir, dir, "test", Size{Cols: 80, Rows: 24})
	if err != nil {
		t.Fatal(err)
	}
	a, err := s.Attach(0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(a.Detach)
	return m, s, a
}

func nextFrame(t *testing.T, a *Attachment) Frame {
	t.Helper()
	timer := time.NewTimer(5 * time.Second)
	defer timer.Stop()
	for {
		f, ok := a.Next()
		if !ok {
			t.Fatal("unexpected preemption")
		}
		if f.Type != 0 {
			return f
		}
		select {
		case <-a.Wake():
		case <-timer.C:
			t.Fatal("timed out waiting for PTY frame")
		}
	}
}

func TestPTYRoundTrip(t *testing.T) {
	for _, key := range []string{"OPENAI_API_KEY", "TUKA_REMOTE_TOKEN", "TuKa_INTERNAL_API_KEY", "DYLD_INSERT_LIBRARIES", "UNLISTED_KEY"} {
		t.Setenv(key, "private-sentinel")
	}
	t.Setenv("LANG", "")
	os.Unsetenv("LANG")
	t.Setenv("TERM", "wrong")
	cmd, err := defaultCommand()
	if err != nil || !filepath.IsAbs(cmd[0]) || cmd[1] != "-il" {
		t.Fatal("invalid default shell")
	}
	var logs bytes.Buffer
	m, s, a := openTestSession(t, Options{
		Logger: slog.New(slog.NewTextHandler(&logs, nil)),
		Command: []string{"/bin/sh", "-c", `
stty -echo
printf '%s/%s/%s/%s/%s\n' "$TERM" "$COLORTERM" "$TERM_PROGRAM" "$SHELL" "$LANG"
for key in OPENAI_API_KEY TUKA_REMOTE_TOKEN TuKa_INTERNAL_API_KEY DYLD_INSERT_LIBRARIES UNLISTED_KEY; do
  if printenv "$key" >/dev/null; then echo LEAK; fi
done
echo READY
read line
stty size
echo "ack-$line"
read line
echo "end-$line"
exit 17`},
	})
	if f := nextFrame(t, a); f.Type != StateFrame {
		t.Fatal("missing initial state")
	}
	var out strings.Builder
	for !strings.Contains(out.String(), "READY") {
		f := nextFrame(t, a)
		if f.Type != Output {
			t.Fatalf("early frame %d", f.Type)
		}
		out.Write(f.Payload)
	}
	if !strings.Contains(out.String(), "xterm-256color/truecolor/ghostty//bin/sh/en_US.UTF-8") || strings.Contains(out.String(), "LEAK") {
		t.Fatal("unexpected child environment")
	}
	if err := s.Resize(Size{Cols: 113, Rows: 37, PixelWidth: 1024, PixelHeight: 768}); err != nil {
		t.Fatal(err)
	}
	if err := s.Input(t.Context(), make([]byte, MaxInput+1), nil); err != ErrInputSize {
		t.Fatal(err)
	}
	for _, n := range []uint64{1, 1, 3, 2} {
		data := "first-marker\r"
		if n == 2 {
			data = "last-marker\r"
		}
		err := s.Input(t.Context(), []byte(data), &n)
		if n == 3 && err == ErrSequence {
			continue
		}
		if err != nil || n == 3 {
			t.Fatalf("seq %d err %v", n, err)
		}
	}
	for {
		f := nextFrame(t, a)
		if f.Type == ExitFrame {
			var exit Exit
			if json.Unmarshal(f.Payload, &exit) != nil || exit != (Exit{17, "exited"}) || f.Seq != uint64(out.Len()) {
				t.Fatalf("bad exit %v", exit)
			}
			break
		}
		if f.Type == Output {
			out.Write(f.Payload)
		}
	}
	if !strings.Contains(out.String(), "37 113\r\nack-first-marker\r\nend-last-marker") {
		t.Fatal("bad size, duplicate input or missing tail")
	}
	<-s.done
	if len(m.List()) != 0 || strings.Contains(logs.String(), "marker") || strings.Contains(logs.String(), "READY") {
		t.Fatal("session leaked or logged terminal data")
	}
}

func TestForegroundStateAndHUPResistantJob(t *testing.T) {
	t.Setenv("HOME", t.TempDir())
	_, s, a := openTestSession(t, Options{Command: []string{"/bin/bash", "--noprofile", "--norc", "-i"}})
	if err := s.Input(t.Context(), []byte(`/bin/sh -c 'trap "" HUP; echo "child=$$!"; exec sleep 30'`+"\r"), nil); err != nil {
		t.Fatal(err)
	}
	var out strings.Builder
	var busy bool
	re := regexp.MustCompile(`child=([0-9]+)!`)
	for !busy || !re.MatchString(out.String()) {
		f := nextFrame(t, a)
		if f.Type == StateFrame {
			var state State
			if err := json.Unmarshal(f.Payload, &state); err != nil {
				t.Fatal(err)
			}
			busy = state.Busy
		} else if f.Type == Output {
			out.Write(f.Payload)
		} else {
			t.Fatal("unexpected exit")
		}
	}
	pid, _ := strconv.Atoi(re.FindStringSubmatch(out.String())[1])
	start := time.Now()
	s.Close(false)
	select {
	case <-s.done:
	case <-time.After(3 * time.Second):
		t.Fatal("shell did not exit")
	}
	if time.Since(start) < gracePeriod-20*time.Millisecond {
		t.Fatal("missed grace period")
	}
	for end := time.Now().Add(2 * time.Second); time.Now().Before(end); {
		if unix.Kill(pid, 0) == unix.ESRCH {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatal("foreground process survived escalation")
}

func TestOrphanAndResume(t *testing.T) {
	const ttl = 150 * time.Millisecond
	m, s, old := openTestSession(t, Options{Command: []string{"/bin/cat"}, OrphanTTL: ttl, DetachTTL: ttl})
	if _, err := s.Attach(1); err != ErrSequence {
		t.Fatal("future cursor accepted")
	}
	if err := s.Input(t.Context(), []byte("abc"), nil); err != nil {
		t.Fatal(err)
	}
	nextFrame(t, old)
	first := nextFrame(t, old)
	if first.Type != Output || first.Seq == 0 {
		t.Fatal("missing echo")
	}
	a, err := s.Attach(first.Seq)
	if err != nil {
		t.Fatal(err)
	}
	if _, ok := old.Next(); ok {
		t.Fatal("old stream still active")
	}
	old.Detach()
	time.Sleep(2 * ttl)
	if len(m.List()) != 1 {
		t.Fatal("displaced stream started timer")
	}
	a.Detach()
	if err := s.Input(t.Context(), []byte("def\r"), nil); err != nil {
		t.Fatal(err)
	}
	a, err = s.Attach(first.Seq)
	if err != nil {
		t.Fatal(err)
	}
	nextFrame(t, a)
	var data []byte
	for !bytes.Contains(data, []byte("abcdef\r\n")) {
		f := nextFrame(t, a)
		if f.Type != Output || f.Seq != first.Seq+uint64(len(data)+len(f.Payload)) {
			t.Fatal("wrong resumed offset")
		}
		data = append(data, f.Payload...)
	}
	time.Sleep(2 * ttl)
	if s.Info().Status != "running" {
		t.Fatal("reconnect failed to cancel orphan timer")
	}
	a.Detach()
	select {
	case <-s.done:
	case <-time.After(2 * time.Second):
		t.Fatal("orphan not reclaimed")
	}
	if m.Get(s.Info().ID) != nil {
		t.Fatal("orphan still registered")
	}
}

func TestBlockedInputTimeout(t *testing.T) {
	_, s, a := openTestSession(t, Options{Command: []string{"/bin/sh", "-c", "stty raw -echo; echo READY; exec sleep 20"}})
	nextFrame(t, a)
	if nextFrame(t, a).Type != Output {
		t.Fatal("no ready message")
	}
	start := time.Now()
	err := s.Input(t.Context(), bytes.Repeat([]byte("x"), MaxInput), nil)
	if !errors.Is(err, ErrTimeout) || time.Since(start) > 3*time.Second {
		t.Fatalf("blocked input: %v", err)
	}
	select {
	case <-s.done:
	case <-time.After(2 * time.Second):
		t.Fatal("blocked writer prevented cleanup")
	}
}

func TestGlobalQuotaAndShutdown(t *testing.T) {
	m, _, a := openTestSession(t, Options{Command: []string{"/bin/cat"}})
	for i := 1; i <= MaxLive; i++ {
		dir, err := filepath.EvalSymlinks(t.TempDir())
		if err != nil {
			t.Fatal(err)
		}
		_, err = m.Create(dir, dir, "test", Size{Cols: 80, Rows: 24})
		if i == MaxLive && err == ErrLimit {
			break
		}
		if err != nil || i == MaxLive {
			t.Fatalf("admission %d: %v", i, err)
		}
	}
	ctx, cancel := context.WithTimeout(t.Context(), ShutdownTimeout)
	defer cancel()
	closed := make(chan struct{})
	go func() {
		m.CloseAll(ctx)
		close(closed)
	}()
	f := nextFrame(t, a)
	for f.Type == StateFrame {
		f = nextFrame(t, a)
	}
	a.Detach()
	<-closed
	if ctx.Err() != nil || len(m.List()) != 0 || m.Enabled() {
		t.Fatal("shutdown failed")
	}
	var exit Exit
	if f.Type != ExitFrame || json.Unmarshal(f.Payload, &exit) != nil || exit.Reason != "daemon_shutdown" {
		t.Fatal("shutdown frame")
	}
}

func TestCompletedSessionExpiry(t *testing.T) {
	m, s, a := openTestSession(t, Options{Command: []string{"/bin/sh", "-c", "exit 17"}, OrphanTTL: 300 * time.Millisecond})
	a.Detach()
	select {
	case <-s.done:
	case <-time.After(3 * time.Second):
		t.Fatal("no exit")
	}
	id := s.Info().ID
	if m.Get(id) != nil || m.Exited(id) != s || len(m.List()) != 0 {
		t.Fatal("wrong completed session state")
	}
	deadline := time.Now().Add(2 * time.Second)
	for m.Exited(id) != nil && time.Now().Before(deadline) {
		time.Sleep(10 * time.Millisecond)
	}
	if m.Exited(id) != nil {
		t.Fatal("completed session did not expire")
	}
}

func TestCompletedSessionsBoundedOutsideLiveQuota(t *testing.T) {
	root, err := filepath.EvalSymlinks(t.TempDir())
	if err != nil {
		t.Fatal(err)
	}
	m := NewManager(Options{Command: []string{"/bin/sh", "-c", "exit 0"}})
	defer m.CloseAll(t.Context())
	var ids []string
	for i := 0; i <= MaxLive; i++ {
		s, err := m.Create(root, root, "test", Size{Cols: 80, Rows: 24})
		if err != nil {
			t.Fatal(err)
		}
		select {
		case <-s.done:
		case <-time.After(3 * time.Second):
			t.Fatal("no exit")
		}
		ids = append(ids, s.Info().ID)
	}
	if m.Exited(ids[0]) != nil || len(m.List()) != 0 {
		t.Fatal("oldest completion was not evicted or still listed")
	}
	for _, id := range ids[1:] {
		if m.Exited(id) == nil {
			t.Fatal("evicted a recent completion")
		}
	}
}

func TestDetachedOverflowKeepsProcessAndFencesInput(t *testing.T) {
	// Write more than the entire ring while detached, then wait for a command.
	dir := t.TempDir()
	signal := filepath.Join(dir, "finished")
	cmd := `read first; dd if=/dev/zero bs=65536 count=130 2>/dev/null | tr '\000' x; printf READY; touch "$1"; read line; printf 'AFTER:%s' "$line"`
	_, s, a := openTestSession(t, Options{Command: []string{"/bin/sh", "-c", cmd, "test", signal}})
	if s.detachTTL != 30*time.Minute {
		t.Fatal("wrong retention")
	}
	a.Detach()
	if err := s.Input(t.Context(), []byte("go\r"), new(uint64(1))); err != nil {
		t.Fatal(err)
	}
	deadline := time.Now().Add(10 * time.Second)
	for {
		if _, err := os.Stat(signal); err == nil {
			break
		}
		if time.Now().After(deadline) {
			t.Fatal("PTY blocked on full ring")
		}
		time.Sleep(10 * time.Millisecond)
	}
	resumed, err := s.Attach(0)
	if err != nil {
		t.Fatal(err)
	}
	defer resumed.Detach()
	for f := nextFrame(t, resumed); ; f = nextFrame(t, resumed) {
		if f.Type == StateFrame {
			continue
		}
		if f.Type != Reset || len(f.Payload) != 16 || resumed.Generation != 1 || resumed.ReplayEnd < bufferSize {
			t.Fatal("missing V2 reset")
		}
		break
	}
	if !errors.Is(s.InputAt(t.Context(), []byte("stale\r"), new(uint64(2)), 0), ErrGeneration) {
		t.Fatal("stale input admitted")
	}
	if err := s.InputAt(t.Context(), []byte("valid\r"), new(uint64(2)), 1); err != nil {
		t.Fatal(err)
	}
	var tail []byte
	for {
		f := nextFrame(t, resumed)
		if f.Type == ExitFrame {
			break
		}
		if f.Type == Output {
			tail = append(tail, f.Payload...)
			if len(tail) > 128 {
				tail = tail[len(tail)-128:]
			}
		}
	}
	if !bytes.Contains(tail, []byte("AFTER:valid")) || bytes.Contains(tail, []byte("stale")) {
		t.Fatalf("unexpected tail: %q", tail)
	}
}
