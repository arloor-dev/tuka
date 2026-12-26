package api

import (
	"database/sql"
	"encoding/json"
	"net/http/httptest"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"google.golang.org/adk/v2/session"
)

func TestAsyncShellOutputHTTP(t *testing.T) {
	db, err := sql.Open("sqlite3", filepath.Join(t.TempDir(), "tasks.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if err := asynctask.Migrate(t.Context(), db); err != nil {
		t.Fatal(err)
	}
	m := asynctask.New(db, nil, nil)
	m.LogRoot = t.TempDir()
	s, sessions := testServer(t, func(c *Config) { c.Async = m })
	for _, user := range []string{"owner", "other"} {
		if _, err := sessions.Create(t.Context(), &session.CreateRequest{AppName: "tuka", UserID: user, SessionID: "chat"}); err != nil {
			t.Fatal(err)
		}
	}
	text := strings.Repeat("line\n", 13107) + "\x1b[31mold\rnew\x1b[0m\r\n"
	path := filepath.Join(m.LogRoot, "stdout.log")
	if err := os.WriteFile(path, []byte(text), 0600); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{"shell", "expired", "agent"} {
		tool := "shell"
		if id == "agent" {
			tool = "browser_agent"
		}
		finished := time.Now().UnixMilli()
		rec := map[string]any{"taskId": id, "invocationId": "inv", "callId": id, "Owner": s.asyncOwner("owner", "chat"), "Background": true, "tool": tool, "finishedAt": finished, "outputExpired": id == "expired"}
		if id == "shell" {
			rec["stdoutPath"] = path
			rec["Saved"] = [2]asynctask.Buffer{{Bytes: []byte(text[len(text)-65536:]), Total: int64(len(text))}, {Bytes: []byte("err"), Total: 3}}
		}
		body, err := json.Marshal(rec)
		if err != nil {
			t.Fatal(err)
		}
		if _, err = db.Exec("INSERT INTO tuka_async_tasks VALUES(?,?,?,?,?,?)", id, "owner", "anchor", id, finished, body); err != nil {
			t.Fatal(err)
		}
	}
	if err := m.Recover(t.Context()); err != nil {
		t.Fatal(err)
	}
	request := func(user, path string, status int) *httptest.ResponseRecorder {
		t.Helper()
		req := httptest.NewRequest("GET", "/api/chat/sessions/chat/"+path, nil)
		if user != "" {
			setTestIdentity(req, user)
		}
		w := httptest.NewRecorder()
		s.ServeHTTP(w, req)
		if w.Code != status {
			t.Fatalf("%s: status %d, want %d: %.100s", path, w.Code, status, w.Body.String())
		}
		return w
	}
	const output = "async-tasks/shell/output"
	const raw = output + "/raw"
	w := request("owner", raw, 200)
	if w.Body.String() != text {
		t.Fatal("raw bytes changed")
	}
	for name, want := range map[string]string{"Content-Type": "text/plain; charset=utf-8", "Cache-Control": "no-store", "X-Tuka-Total-Bytes": strconv.Itoa(len(text)), "X-Tuka-From-Bytes": "0", "X-Tuka-Log-Truncated": "false", "X-Tuka-Logs-Expired": "false"} {
		if got := w.Header().Get(name); got != want {
			t.Errorf("%s=%q, want %q", name, got, want)
		}
	}
	if request("owner", raw+"?stripAnsi=1", 200).Body.String() != strings.Repeat("line\n", 13107)+"new\n" {
		t.Fatal("ANSI/CR normalization")
	}
	if request("owner", raw+"?stream=stderr&maxBytes=2&stripAnsi=true", 200).Body.String() != "er" {
		t.Fatal("stderr limit")
	}
	request("", raw, 401)
	request("other", raw, 404)
	request("owner", "async-tasks/unknown/output/raw", 404)
	request("owner", "async-tasks/agent/output/raw", 400)
	for _, suffix := range []string{"", "/raw"} {
		if !strings.Contains(request("owner", "async-tasks/expired/output"+suffix, 410).Body.String(), "output_expired") {
			t.Fatal("missing error code")
		}
	}
	for _, query := range []string{"stream=bad", "maxBytes=0", "maxBytes=-1", "maxBytes=33554433", "maxBytes=x", "stripAnsi=x"} {
		request("owner", raw+"?"+query, 400)
	}
	for _, query := range []string{"cursor=1&before=2", "before=-1", "before=x", "before=0", "before=999999", "limit=3", "limit=262145", "alignLine=x"} {
		request("owner", output+"?"+query, 400)
	}
	var chunk asynctask.Chunk
	if err := json.Unmarshal(request("owner", output+"?limit=262144", 200).Body.Bytes(), &chunk); err != nil || chunk.From != 0 || chunk.Text != text {
		t.Fatal("full page", err)
	}
	if err := json.Unmarshal(request("owner", output+"?limit=21&before=40&alignLine=1", 200).Body.Bytes(), &chunk); err != nil || chunk.From != 20 || chunk.Next != 40 || chunk.Text != text[20:40] {
		t.Fatal(chunk, err)
	}
	const inline = "shell-output?invocationId=inv&callId=shell"
	request("owner", inline+"&limit=65537", 400)
	if err := json.Unmarshal(request("owner", inline+"&limit=65536&alignLine=true", 200).Body.Bytes(), &chunk); err != nil || chunk.Next-chunk.From > 65536 || !strings.HasPrefix(chunk.Text, "line\n") {
		t.Fatal("inline limit", err)
	}
	if err := os.Remove(path); err != nil {
		t.Fatal(err)
	}
	w = request("owner", raw, 200)
	if w.Header().Get("X-Tuka-Logs-Expired") != "true" || w.Header().Get("X-Tuka-From-Bytes") != strconv.Itoa(len(text)-65536) || w.Body.Len() != 65536 {
		t.Fatal("missing file fallback")
	}
}
