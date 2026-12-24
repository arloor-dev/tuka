//go:build unix

package api

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/binary"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/terminal"
	"github.com/arloor/tuka/daemon/internal/tunnel"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/session"
)

const terminalCreate = `{"cols":80,"rows":24}`

func TestTerminalAccessAndLimits(t *testing.T) {
	s, admin, root, _ := newTestPhase1Server(t, false)
	s.cfg.Terminals = terminal.NewManager(terminal.Options{Command: []string{"/bin/cat"}})
	defer s.cfg.Terminals.CloseAll(t.Context())
	s.cfg.WorkDataDir = filepath.Join(root, "data")
	denied := filepath.Join(root, "denied")
	s.cfg.WorkspaceLoader.Denied = append(s.cfg.WorkspaceLoader.Denied, denied)
	subdir := filepath.Join(root, "sub dir")
	for _, d := range []string{s.cfg.WorkDataDir, denied, subdir} {
		if err := os.Mkdir(d, 0700); err != nil {
			t.Fatal(err)
		}
	}
	cfg := pairingConfig(t, s)
	s.SetRemoteRuntime(cfg.Token, nil)
	link, err := url.Parse(s.pairingPayload(cfg, DefaultPairingTTL)["connectUrl"])
	if err != nil {
		t.Fatal(err)
	}
	pin := cfg.Tunnel.InstanceID
	relay := "Bearer t2." + pin + "." + link.Query().Get("pair") + "." + strings.Repeat("e", 64)
	direct := "Tuka-Instance " + cfg.Token
	bearer := "Bearer " + cfg.Token
	call := func(method, path, auth, body string, want int) []byte {
		t.Helper()
		r := httptest.NewRequest(method, "https://tuka.invalid/api/chat/"+path, strings.NewReader(body))
		r.Header.Set("Authorization", auth)
		r.Header.Set("X-Terminal-Protocol", "2")
		if auth == relay {
			r = r.WithContext(context.WithValue(r.Context(), tunnel.DeviceIDKey{}, pin))
		}
		rec := httptest.NewRecorder()
		s.RemoteHandler().ServeHTTP(rec, r)
		if rec.Code != want {
			t.Fatalf("%s %s: got %d, want %d", method, path, rec.Code, want)
		}
		return rec.Body.Bytes()
	}
	for _, tc := range []struct{ method, path string }{
		{"POST", "terminals"}, {"GET", "terminals"}, {"GET", "terminals/id/stream"},
		{"POST", "terminals/id/input"}, {"POST", "terminals/id/resize"}, {"DELETE", "terminals/id"},
	} {
		call(tc.method, tc.path, bearer, "", 403)
	}
	checkCaps := func(auth string, feature, permission bool) {
		t.Helper()
		var caps struct{ Features, Permissions map[string]bool }
		if json.Unmarshal(call("GET", "capabilities", auth, "", 200), &caps) != nil {
			t.Fatal("capabilities")
		}
		f, ok := caps.Features["remoteTerminal"]
		p, exists := caps.Permissions["useTerminal"]
		if !caps.Features["remoteTerminalV2"] || !ok || !exists || f != feature || p != permission {
			t.Fatal("unexpected terminal capabilities")
		}
	}
	checkCaps(bearer, true, false)
	checkCaps(direct, true, true)
	r := httptest.NewRequest("POST", "/api/chat/terminals", strings.NewReader(terminalCreate))
	r.Header.Set("Authorization", direct)
	legacy := httptest.NewRecorder()
	s.RemoteHandler().ServeHTTP(legacy, r)
	if legacy.Code != 426 {
		t.Fatalf("V1 create: %d", legacy.Code)
	}
	r.Header.Set("X-Terminal-Protocol", "2")
	r.Header.Set("Tuka-Expected-Instance", "different")
	rec := httptest.NewRecorder()
	s.RemoteHandler().ServeHTTP(rec, r)
	if rec.Code != 409 {
		t.Fatalf("wrong instance: %d", rec.Code)
	}
	for _, body := range []string{`{"cols":1,"rows":1}`, `{"cols":501,"rows":2}`, `{"cols":2,"rows":201}`, `{"cols":2,"rows":0}`, `{"cols":2,"rows":1,"command":"other"}`} {
		call("POST", "terminals", direct, body, 400)
	}
	outside := t.TempDir()
	linkPath := filepath.Join(root, "escape")
	if err := os.Symlink(outside, linkPath); err != nil {
		t.Fatal(err)
	}
	withCwd := func(dir string) string { return fmt.Sprintf(`{"cwd":%q,"cols":2,"rows":1}`, dir) }
	for _, dir := range []string{outside, linkPath, denied, s.cfg.WorkDataDir, "."} {
		call("POST", "terminals", direct, withCwd(dir), 403)
	}
	call("POST", "terminals", direct, withCwd(filepath.Join(root, "missing")), 400)

	db, err := sql.Open("sqlite3", filepath.Join(t.TempDir(), "projects.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	s.cfg.Projects, err = workspace.NewStore(t.Context(), db, nil)
	if err != nil {
		t.Fatal(err)
	}
	project, err := s.cfg.Projects.Save(t.Context(), "local", "", "p", []string{outside})
	if err != nil {
		t.Fatal(err)
	}
	_, err = s.cfg.Sessions.Create(t.Context(), &session.CreateRequest{AppName: s.cfg.AppName, UserID: "local", SessionID: "chat", State: map[string]any{workspace.RootsKey: []string{outside}}})
	if err != nil {
		t.Fatal(err)
	}
	for _, body := range []string{fmt.Sprintf(`{"cols":80,"rows":24,"projectId":%q}`, project.ID), `{"cols":80,"rows":24,"sessionId":"chat"}`} {
		var info terminal.Info
		canonical, _ := filepath.EvalSymlinks(outside)
		if json.Unmarshal(call("POST", "terminals", direct, body, 201), &info) != nil || info.Cwd != canonical {
			t.Fatal("wrong scoped default root")
		}
	}
	call("POST", "terminals", relay, terminalCreate, 201)
	checkCaps(relay, true, true)
	// Two scoped terminals and one relay terminal already occupy three slots.
	for i := 3; i < terminal.MaxLive; i++ {
		call("POST", "terminals", direct, withCwd(subdir), 201)
	}
	call("POST", "terminals", direct, terminalCreate, 429)
	var list struct {
		Terminals []terminal.Info
		Limits    struct{ MaxLive, MaxPerWorkspace int }
	}
	if json.Unmarshal(call("GET", "terminals", direct, "", 200), &list) != nil || len(list.Terminals) != terminal.MaxLive || list.Limits.MaxPerWorkspace != terminal.MaxLive || list.Limits.MaxLive != terminal.MaxLive {
		t.Fatal("wrong terminal list")
	}
	for _, enabled := range []bool{false, true} {
		r := httptest.NewRequest("PUT", "/api/chat/settings", strings.NewReader(fmt.Sprintf(`{"remoteAccess":{"allowRemoteTerminal":%t}}`, enabled)))
		r.Header.Set("Authorization", "Bearer "+admin)
		rec := httptest.NewRecorder()
		s.ServeHTTP(rec, r)
		if rec.Code != 200 || !bytes.Contains(rec.Body.Bytes(), fmt.Appendf(nil, `"allowRemoteTerminal":%t`, enabled)) {
			t.Fatalf("settings: %d", rec.Code)
		}
		s.SetRemoteRuntime(cfg.Token, nil)
		checkCaps(direct, enabled, enabled)
		if len(s.cfg.Terminals.List()) != 0 {
			t.Fatal("disabled sessions still live")
		}
		if !enabled {
			call("POST", "terminals", direct, terminalCreate, 403)
			call("GET", "terminals/"+list.Terminals[0].ID+"/stream", direct, "", 403)
		} else {
			call("POST", "terminals", direct, terminalCreate, 201)
		}
	}
}

func readTerminalFrame(t *testing.T, r io.Reader) terminal.Frame {
	t.Helper()
	var h [13]byte
	if _, err := io.ReadFull(r, h[:]); err != nil {
		t.Fatal(err)
	}
	n := binary.BigEndian.Uint32(h[9:])
	if n > 64<<10 {
		t.Fatalf("frame length %d", n)
	}
	f := terminal.Frame{Type: h[0], Seq: binary.BigEndian.Uint64(h[1:9]), Payload: make([]byte, n)}
	if _, err := io.ReadFull(r, f.Payload); err != nil {
		t.Fatal(err)
	}
	return f
}

func TestTerminalHTTPStream(t *testing.T) {
	s, _, _, _ := newTestPhase1Server(t, false)
	s.cfg.SSEKeepaliveInterval = 50 * time.Millisecond
	s.cfg.Terminals = terminal.NewManager(terminal.Options{Command: []string{"/bin/sh", "-c", `
stty -echo
echo READY
read line
printf 'reply:%s\n' "$line"
stty size
read line
head -c 300000 /dev/zero
echo END
read line
echo TAIL
exit 19`}})
	key := strings.Repeat("t", 64)
	s.SetRemoteRuntime(key, nil)
	srv := httptest.NewServer(s.RemoteHandler())
	defer srv.Close()
	defer s.cfg.Terminals.CloseAll(t.Context())
	client := srv.Client()
	client.Timeout = 10 * time.Second
	request := func(method, path, body, seq string, want int) *http.Response {
		t.Helper()
		req, err := http.NewRequestWithContext(t.Context(), method, srv.URL+"/api/chat/terminals"+path, strings.NewReader(body))
		if err != nil {
			t.Fatal(err)
		}
		req.Header.Set("X-Terminal-Protocol", "2")
		req.Header.Set("X-Terminal-Generation", "0")
		req.Header.Set("Authorization", "Tuka-Instance "+key)
		req.Header.Set("Accept-Encoding", "gzip")
		if seq != "" {
			req.Header.Set("X-Terminal-Seq", seq)
		}
		if strings.HasSuffix(path, "/input") {
			req.Header.Set("Content-Type", "application/octet-stream")
		}
		resp, err := client.Do(req)
		if err != nil {
			t.Fatal(err)
		}
		if resp.StatusCode != want {
			resp.Body.Close()
			t.Fatalf("%s got %d want %d", path, resp.StatusCode, want)
		}
		if want != 200 && want != 201 {
			resp.Body.Close()
		}
		return resp
	}
	res := request("POST", "", terminalCreate, "", 201)
	var info terminal.Info
	if json.NewDecoder(res.Body).Decode(&info) != nil || info.ID == "" || info.Shell != "sh" || info.Status != "running" {
		t.Fatal("bad create response")
	}
	res.Body.Close()
	path := "/" + info.ID
	request("GET", path+"/stream?afterSeq=-1", "", "", 400)
	request("GET", path+"/stream?afterSeq=999999", "", "", 409)
	first := request("GET", path+"/stream", "", "", 200)
	defer first.Body.Close()
	if first.Header.Get("Content-Type") != "application/vnd.tuka.terminal-stream" || first.Header.Get("X-Accel-Buffering") != "no" || first.Header.Get("Cache-Control") != "no-store" || first.Header.Get("Content-Encoding") != "" {
		t.Fatal("wrong stream headers")
	}
	f := readTerminalFrame(t, first.Body)
	var state terminal.State
	if f.Type != 0x02 || json.Unmarshal(f.Payload, &state) != nil || state != info.State {
		t.Fatal("bad initial state")
	}
	var output []byte
	for {
		f = readTerminalFrame(t, first.Body)
		if f.Type == 0x03 {
			if len(f.Payload) != 0 {
				t.Fatal("ping payload")
			}
			if bytes.HasSuffix(output, []byte("READY\r\n")) {
				break
			}
		} else if f.Type == 0x01 {
			output = append(output, f.Payload...)
		} else {
			t.Fatal("unexpected frame")
		}
	}
	offset := len(output)
	request("POST", path+"/resize", `{"cols":501,"rows":15}`, "", 400)
	request("POST", path+"/resize", `{"cols":99,"rows":15}`, "", 204)
	request("POST", path+"/input", strings.Repeat("x", terminal.MaxInput+1), "1", 413)
	request("POST", path+"/input", "x", "bad", 400)
	request("POST", path+"/input", "hello\r", "1", 204)
	request("POST", path+"/input", "hello\r", "1", 204)
	request("POST", path+"/input", "skip\r", "3", 409)
	second := request("GET", fmt.Sprintf("%s/stream?afterSeq=%d", path, offset), "", "", 200)
	defer second.Body.Close()
	if _, err := io.Copy(io.Discard, first.Body); err != nil {
		t.Fatalf("preemption: %v", err)
	}
	if f = readTerminalFrame(t, second.Body); f.Type != 0x02 {
		t.Fatal("missing state")
	}
	for !bytes.HasSuffix(output, []byte("15 99\r\n")) {
		f = readTerminalFrame(t, second.Body)
		if f.Type == 0x03 {
			continue
		}
		output = append(output, f.Payload...)
		if f.Type != 0x01 || f.Seq != uint64(len(output)) {
			t.Fatal("non-contiguous replay")
		}
	}
	if string(output[offset:]) != "reply:hello\r\n15 99\r\n" {
		t.Fatal("incorrect replay")
	}
	request("POST", path+"/input", "bulk\r", "2", 204)
	for len(output) < offset+300000 || !bytes.HasSuffix(output, []byte("END\r\n")) {
		f = readTerminalFrame(t, second.Body)
		if f.Type == 0x03 {
			continue
		}
		if f.Type != 0x01 && f.Type != 0x04 {
			t.Fatal("unexpected bulk frame")
		}
		output = append(output, f.Payload...)
		if f.Type == 0x04 {
			output = append(make([]byte, int(f.Seq)-len(f.Payload)), f.Payload...)
		}
	}
	second.Body.Close()
	last := request("GET", path+"/stream?afterSeq=0", "", "", 200)
	defer last.Body.Close()
	readTerminalFrame(t, last.Body)
	if last.Header.Get("X-Terminal-Replay-End") != fmt.Sprint(len(output)) {
		t.Fatal("wrong replay end")
	}
	var replay []byte
	for len(replay) < len(output) {
		f = readTerminalFrame(t, last.Body)
		if f.Type == terminal.Ping {
			continue
		}
		if f.Type != terminal.Output || f.Seq != uint64(len(replay)+len(f.Payload)) {
			t.Fatal("non-contiguous replay")
		}
		replay = append(replay, f.Payload...)
	}
	if !bytes.Equal(replay, output) {
		t.Fatal("incomplete replay")
	}
	request("POST", path+"/input", "done\r", "3", 204)
	var tail []byte
	for {
		f = readTerminalFrame(t, last.Body)
		if f.Type == 0x05 {
			break
		}
		if f.Type == 0x01 {
			tail = append(tail, f.Payload...)
		}
	}
	var exit terminal.Exit
	if string(tail) != "TAIL\r\n" || json.Unmarshal(f.Payload, &exit) != nil || exit.ExitCode != 19 || exit.Reason != "exited" {
		t.Fatal("exit did not follow final output")
	}
	if _, err := io.ReadFull(last.Body, make([]byte, 1)); err != io.EOF {
		t.Fatal("stream still open")
	}
}

func TestTerminalStreamClosure(t *testing.T) {
	for _, reason := range []string{"closed", "daemon_shutdown"} {
		t.Run(reason, func(t *testing.T) {
			s, key, _, _ := newTestPhase1Server(t, true)
			s.cfg.Terminals = terminal.NewManager(terminal.Options{Command: []string{"/bin/cat"}})
			server := httptest.NewServer(s)
			defer server.Close()
			defer s.cfg.Terminals.CloseAll(t.Context())
			client := server.Client()
			client.Timeout = 5 * time.Second
			request := func(method, path string, status int) *http.Response {
				t.Helper()
				req, err := http.NewRequestWithContext(t.Context(), method, server.URL+"/api/chat/terminals"+path, nil)
				if err != nil {
					t.Fatal(err)
				}
				if method == "POST" {
					req.Body = io.NopCloser(strings.NewReader(terminalCreate))
				}
				req.Header.Set("X-Terminal-Protocol", "2")
				req.Header.Set("X-Terminal-Generation", "0")
				req.Header.Set("Authorization", "Tuka-Instance "+key)
				resp, err := client.Do(req)
				if err != nil {
					t.Fatal(err)
				}
				if resp.StatusCode != status {
					resp.Body.Close()
					t.Fatalf("status %d", resp.StatusCode)
				}
				return resp
			}
			created := request("POST", "", 201)
			var info terminal.Info
			err := json.NewDecoder(created.Body).Decode(&info)
			created.Body.Close()
			if err != nil {
				t.Fatal(err)
			}
			stream := request("GET", "/"+info.ID+"/stream", 200)
			defer stream.Body.Close()
			if readTerminalFrame(t, stream.Body).Type != 0x02 {
				t.Fatal("expected state")
			}
			if reason == "closed" {
				request("DELETE", "/"+info.ID+"?force=1", 202).Body.Close()
			} else {
				s.SetRemoteTerminalEnabled(false)
				request("GET", "", 403).Body.Close()
			}
			for {
				f := readTerminalFrame(t, stream.Body)
				if f.Type == 0x02 {
					continue
				}
				var exit terminal.Exit
				if f.Type != 0x05 || json.Unmarshal(f.Payload, &exit) != nil || exit.Reason != reason {
					t.Fatalf("wrong exit, frame %d reason %q", f.Type, exit.Reason)
				}
				break
			}
		})
	}
}

func TestDirectTerminalTokenRotation(t *testing.T) {
	s, admin, root, _ := newTestPhase1Server(t, false)
	cfg := pairingConfig(t, s)
	s.SetRemoteRuntime(cfg.Token, nil)
	s.cfg.Terminals = terminal.NewManager(terminal.Options{Command: []string{"/bin/cat"}})
	defer s.cfg.Terminals.CloseAll(t.Context())
	root, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	term, err := s.cfg.Terminals.Create(root, "instance", terminal.Size{Cols: 80, Rows: 24})
	if err != nil {
		t.Fatal(err)
	}
	srv := httptest.NewServer(s.RemoteHandler())
	defer srv.Close()
	client := srv.Client()
	client.Timeout = 5 * time.Second
	req, err := http.NewRequestWithContext(t.Context(), "GET", srv.URL+"/api/chat/terminals/"+term.Info().ID+"/stream", nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("X-Terminal-Protocol", "2")
	req.Header.Set("X-Terminal-Generation", "0")
	req.Header.Set("Authorization", "Tuka-Instance "+cfg.Token)
	res, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer res.Body.Close()
	if res.StatusCode != 200 || readTerminalFrame(t, res.Body).Type != terminal.StateFrame {
		t.Fatal("missing initial state")
	}

	// Refreshing CORS with the same token must not interrupt the stream.
	s.SetRemoteRuntime(cfg.Token, []string{"https://example.test"})
	if err := term.Input(t.Context(), []byte("marker"), nil); err != nil {
		t.Fatal(err)
	}
	var echoed []byte
	for len(echoed) < len("marker") {
		f := readTerminalFrame(t, res.Body)
		if f.Type != terminal.Output {
			t.Fatal("unexpected frame")
		}
		echoed = append(echoed, f.Payload...)
	}
	if string(echoed) != "marker" {
		t.Fatal("unexpected echo")
	}

	rot := httptest.NewRequest("POST", "/api/chat/remote/token/rotate", nil)
	rot.Header.Set("Authorization", "Bearer "+admin)
	rec := httptest.NewRecorder()
	s.ServeHTTP(rec, rot)
	if rec.Code != 200 {
		t.Fatalf("rotate: %d", rec.Code)
	}
	if err := term.Input(t.Context(), []byte("after"), nil); err != nil {
		t.Fatal(err)
	}
	if b, err := io.ReadAll(res.Body); err != nil || len(b) != 0 {
		t.Fatalf("old stream still open: %d bytes, %v", len(b), err)
	}
	stale, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer stale.Body.Close()
	if stale.StatusCode != 401 {
		t.Fatalf("old token: %d", stale.StatusCode)
	}
	latest, err := s.cfg.Settings.RemoteAccess(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("X-Terminal-Protocol", "2")
	req.Header.Set("X-Terminal-Generation", "0")
	req.Header.Set("Authorization", "Tuka-Instance "+latest.Token)
	renewed, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer renewed.Body.Close()
	if renewed.StatusCode != 200 || renewed.Header.Get("X-Terminal-Replay") != "output" {
		t.Fatal("new credential cannot resume")
	}
}

func TestTerminalReplayAfterDetachedExit(t *testing.T) {
	s, key, root, _ := newTestPhase1Server(t, true)
	m := terminal.NewManager(terminal.Options{Command: []string{"/bin/sh", "-c", "stty -echo; echo READY; read line; echo FINISHED; exit 17"}})
	s.cfg.Terminals = m
	defer m.CloseAll(t.Context())
	root, err := filepath.EvalSymlinks(root)
	if err != nil {
		t.Fatal(err)
	}
	term, err := m.Create(root, "instance", terminal.Size{Cols: 80, Rows: 24})
	if err != nil {
		t.Fatal(err)
	}
	id := term.Info().ID
	a, err := term.Attach(0)
	if err != nil {
		t.Fatal(err)
	}
	var seq uint64
	var initial []byte
	timeout := time.After(5 * time.Second)
	for !bytes.HasSuffix(initial, []byte("READY\r\n")) {
		f, ok := a.Next()
		if !ok || f.Type == terminal.ExitFrame {
			t.Fatal("early exit")
		}
		if f.Type == 0 {
			select {
			case <-a.Wake():
			case <-timeout:
				t.Fatal("no ready frame")
			}
		} else if f.Type == terminal.Output {
			seq = f.Seq
			initial = append(initial, f.Payload...)
		}
	}
	a.Detach()
	if err := term.Input(t.Context(), []byte("finish\r"), nil); err != nil {
		t.Fatal(err)
	}
	for m.Get(id) != nil {
		select {
		case <-timeout:
			t.Fatal("still live")
		case <-time.After(5 * time.Millisecond):
		}
	}
	if len(m.List()) != 0 {
		t.Fatal("exit counts as live")
	}
	call := func(method, path string) *httptest.ResponseRecorder {
		req := httptest.NewRequest(method, "/api/chat/terminals/"+id+path, nil)
		req.Header.Set("X-Terminal-Protocol", "2")
		req.Header.Set("X-Terminal-Generation", "0")
		req.Header.Set("Authorization", "Tuka-Instance "+key)
		rec := httptest.NewRecorder()
		s.ServeHTTP(rec, req)
		return rec
	}
	for _, path := range []string{"/input", "/resize"} {
		if call("POST", path).Code != 404 {
			t.Fatalf("exited session allowed %s", path)
		}
	}
	rec := call("GET", fmt.Sprintf("/stream?afterSeq=%d", seq))
	if rec.Code != 200 || rec.Header().Get("X-Terminal-Replay") != "exit" {
		t.Fatalf("replay: %d", rec.Code)
	}
	f := readTerminalFrame(t, rec.Body)
	if f.Type != terminal.Output || string(f.Payload) != "FINISHED\r\n" || f.Seq != seq+uint64(len(f.Payload)) {
		t.Fatal("wrong tail")
	}
	var exit terminal.Exit
	last := readTerminalFrame(t, rec.Body)
	if last.Type != terminal.ExitFrame || last.Seq != f.Seq || json.Unmarshal(last.Payload, &exit) != nil || exit.ExitCode != 17 || rec.Body.Len() != 0 {
		t.Fatal("wrong exit")
	}
	m.CloseAll(t.Context())
	m.Enable()
	if call("GET", "/stream").Code != 404 {
		t.Fatal("replay survived disable")
	}
}
