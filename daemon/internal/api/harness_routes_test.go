package api

import (
	"encoding/csv"
	"encoding/json"
	"net/http"
	"net/http/httptest"
	"os"
	"regexp"
	"strings"
	"testing"
)

// The same inventory and checks run against both isolated hosts. Exercise
// the real middleware, stopping at an invalid instance before a write,
// stream, OAuth or external controller could start.
func TestHarnessRouteBoundaries(t *testing.T) {
	file, err := os.Open("../../../testdata/harness/v1/routes.tsv")
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	table := csv.NewReader(file)
	table.Comma = '\t'
	table.FieldsPerRecord = 6
	rows, err := table.ReadAll()
	if err != nil || len(rows) != 108 {
		t.Fatalf("review v1 route inventory (%d, %v)", len(rows), err)
	}
	// Match literal registrations, the MCP pattern list and the two
	// queue-action closures. Any new registration form needs review.
	declared := map[string]string{}
	pattern := regexp.MustCompile(`(?:[.]HandleFunc\("([^"]+)", (?:server[.]|s[.])?(\w+)|^\s*"([A-Z]+ /api/chat/mcp/[^"]+)",)`)
	for _, name := range []string{"server.go", "session_runs.go"} {
		source, err := os.ReadFile(name)
		if err != nil {
			t.Fatal(err)
		}
		for _, line := range strings.Split(string(source), "\n") {
			m := pattern.FindStringSubmatch(line)
			if m == nil {
				if strings.Contains(line, ".HandleFunc(") && !strings.Contains(line, "HandleFunc(pattern, server.mcp)") {
					t.Fatal("unreviewed registration")
				}
				continue
			}
			route, handler := m[1], m[2]
			if m[3] != "" {
				route, handler = m[3], "mcp"
			}
			if handler == "func" {
				switch {
				case route == "GET /healthz":
					handler = "health"
				case strings.Contains(line, "s.runAction("):
					handler = "runAction"
				default:
					t.Fatal("unreviewed handler")
				}
			}
			if declared[route] != "" {
				t.Fatalf("duplicate route %q", route)
			}
			declared[route] = handler
		}
	}
	for _, row := range rows[1:] {
		key := row[0] + " " + row[1]
		if declared[key] != row[2] || row[3] == "" || row[4] == "" || row[5] == "" {
			t.Fatalf("review route %q", key)
		}
		delete(declared, key)
	}
	if len(declared) != 0 {
		t.Fatalf("new routes: %v", declared)
	}

	variable := regexp.MustCompile(`[{][^}]+[}]`)
	for _, headless := range []bool{false, true} {
		srv, local, _, _ := newTestPhase1Server(t, headless)
		remote := strings.Repeat("b", 64)
		srv.SetRemoteRuntime(remote, nil)
		for _, entry := range []struct {
			handler http.Handler
			token   string
		}{{srv, local}, {srv.RemoteHandler(), remote}} {
			for _, row := range rows[1:] {
				method, path, access := row[0], variable.ReplaceAllString(row[1], "fixture"), row[3]
				probe := func(token string, stale bool, status int, code string) {
					t.Helper()
					r := httptest.NewRequest(method, path, nil)
					if token != "" {
						r.Header.Set("Authorization", "Bearer "+token)
					}
					if stale {
						r.Header.Set("Tuka-Expected-Instance", "old-boot-instance")
					}
					w := httptest.NewRecorder()
					entry.handler.ServeHTTP(w, r)
					if w.Code != status {
						t.Fatalf("%s %s headless=%v remote=%v got HTTP %d, want %d", method, path, headless, entry.token == remote, w.Code, status)
					}
					if code != "" {
						var view ErrorView
						if json.Unmarshal(w.Body.Bytes(), &view) != nil || view.Code != code || view.Message == "" || strings.Contains(w.Body.String(), entry.token) {
							t.Fatalf("unexpected error envelope for %s %s", method, path)
						}
					}
				}
				if access == "public" {
					if path != "/healthz" {
						t.Fatal("unexpected public route")
					}
					probe("", false, 200, "")
				} else {
					probe("", false, 401, "unauthorized")
					probe("incorrect", true, 401, "unauthorized")
				}
				probe(entry.token, true, 409, "instance_changed")
				if access == "run_authority" {
					probe(entry.token, false, 404, "")
				} // no controller installed
				if !headless && entry.token == local {
					continue
				}
				switch access {
				case "local_admin", "local_mcp", "terminal_manager", "manager", "desktop_manager":
					if strings.Contains(path, "/auth/openai/") {
						probe(entry.token, false, 503, "unavailable") // controller absent
					} else {
						probe(entry.token, false, 403, "forbidden")
					}
				}
			}
		}
	}
}
