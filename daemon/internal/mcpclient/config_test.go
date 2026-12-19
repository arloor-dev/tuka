package mcpclient

import (
	"context"
	"encoding/json"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/modelcontextprotocol/go-sdk/mcp"
)

func TestConfig(t *testing.T) {
	dir := filepath.Join(t.TempDir(), "data")
	m := New(dir)
	defer m.Close(context.Background())
	for _, raw := range []string{
		`{"a":{"command":"a"},"A":{"command":"b"}}`,
		`{"x":{"url":"http://example.com"}}`,
		`{"x":{"command":"echo","headers":{}}}`,
		`{"x":{"command":"echo","cwd":"."}}`,
		`{"x":{"command":"echo","auth":"secret"}}`,
		`{"x":{"command":"echo","env":{"KEY":"${MISSING}"}}}`,
		`{"x":{"url":"https://host","headers":{"Host":"other"}}}`,
		`{"x":{"url":"https://host","headers":{"Idempotency-Key":"fixed"}}}`,
		`{"x":{"url":"https://host","headers":{"Authorization":"a\nb"}}}`,
		`{"x":{"command":"echo","command":"diff"}}`,
		`{"a":{"command":"echo"},"..":{"command":"echo"}}`,
	} {
		var in Import
		if Decode([]byte(`{"mcpServers":`+raw+"}"), &in) == nil && m.Import(in) == nil {
			t.Fatal(raw)
		}
		if rows, _ := m.List(); len(rows) != 0 {
			t.Fatal("partial save")
		}
	}
	var in Import
	if e := Decode([]byte(`{"mcpServers":{"a":{"command":"test","args":["hidden"],"env":{"ONE":"${env:MCP_MISSING_FIXTURE}","TWO":"private"}}}}`), &in); e != nil {
		t.Fatal(e)
	}
	if e := m.Import(in); e != nil {
		t.Fatal(e)
	}
	list, _ := m.List()
	v := list[0]
	v, e := m.Change(t.Context(), "a", v.Revision, "enable", Action{Confirm: true})
	if e != nil || !strings.Contains(v.Error, "MCP_MISSING_FIXTURE") {
		t.Fatal(v, e)
	}
	v.KeepEnv = []string{"ONE"}
	v.Command = "other"
	if e = m.Import(Import{Servers: map[string]Draft{"a": v.Draft}, Expected: map[string]string{"a": v.Revision}}); e != nil {
		t.Fatal(e)
	}
	r := m.entries["a"].record
	if r.Trust != "" || r.Enabled || len(r.Config.Env) != 1 || r.Config.Args[0] != "hidden" {
		t.Fatal("edit")
	}
	path := filepath.Join(dir, "mcp.json")
	if e = os.Remove(path); e != nil {
		t.Fatal(e)
	}
	if e = os.Mkdir(path, 0700); e != nil {
		t.Fatal(e)
	}
	if _, e = m.Change(t.Context(), "a", r.Revision, "delete", Action{}); !errors.Is(e, ErrStore) || m.entries["a"] == nil {
		t.Fatal("failed write published")
	}
	if e = os.Remove(path); e != nil {
		t.Fatal(e)
	}
	if e = os.WriteFile(path, []byte("{"), 0600); e != nil {
		t.Fatal(e)
	}
	broken := New(dir)
	if _, e = broken.List(); !errors.Is(e, ErrStore) {
		t.Fatal("corrupt store accepted")
	}
}

func TestBudget(t *testing.T) {
	r := credentials{}.result(&mcp.CallToolResult{Content: []mcp.Content{&mcp.TextContent{Text: strings.Repeat("x", 100000)}, &mcp.ImageContent{Data: []byte("photo")}}})
	b, _ := json.Marshal(r)
	if len(b) > budget || r["truncated"] != true || r["error"] != nil {
		t.Fatal(len(b))
	}
}
