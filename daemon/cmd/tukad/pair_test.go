package main

import (
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"net/url"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/computerclient"
)

func TestPairCommand(t *testing.T) {
	id := strings.Repeat("a", 64)
	base := "https://relay.example/i/" + id
	link := "tuka://connect?name=Test&pair=" + strings.Repeat("b", 64) + "&url=" + url.QueryEscape(base) + "&v=2"
	admin := strings.Repeat("c", 64)
	for _, tc := range []struct {
		name, state, reply string
		wantPost, wantLink bool
	}{
		{"connected", "connected", link, true, true},
		{"offline", "connecting", "", false, false},
		{"disabled", "disabled", "", false, false},
		{"legacy response", "connected", "tuka://connect?v=1&token=private", true, false},
		{"mixed credentials", "connected", link + "&token=private", true, false},
		{"other instance", "connected", strings.Replace(link, id, strings.Repeat("d", 64), 1), true, false},
		{"malformed", "connected", "tuka://connect?pair=%private", true, false},
		{"HTTP error", "connected", "", true, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			var posts atomic.Int32
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				if r.Header.Get("Authorization") != "Bearer "+admin {
					t.Error("missing local authentication")
					http.Error(w, "unauthorized", 401)
					return
				}
				switch r.Method + " " + r.URL.Path {
				case "GET /api/chat/settings":
					fmt.Fprintf(w, `{"settings":{"remoteAccess":{"tunnel":{"enabled":%t,"instanceId":%q,"publicBaseUrl":%q}}}}`, tc.state != "disabled", id, base)
				case "GET /api/chat/remote/status":
					fmt.Fprintf(w, `{"remote":{"tunnel":{"state":%q,"instanceId":%q}}}`, tc.state, id)
				case "POST /api/chat/remote/token/reveal":
					posts.Add(1)
					if tc.reply == "" {
						http.Error(w, "private", 500)
						return
					}
					json.NewEncoder(w).Encode(map[string]string{"relayConnectUrl": tc.reply, "token": "private", "connectUrl": "private"})
				default:
					t.Errorf("unexpected request %s %s", r.Method, r.URL.Path)
					http.NotFound(w, r)
				}
			}))
			defer server.Close()
			dir := t.TempDir()
			cleanup, err := computerclient.Publish(dir, server.Listener.Addr().String(), admin)
			if err != nil {
				t.Fatal(err)
			}
			defer cleanup()
			got, err := pairCommand([]string{"--data-dir", dir})
			if tc.wantLink {
				if err != nil || got != link {
					t.Fatal("expected only the V2 pairing link")
				}
			} else if err == nil || got != "" || strings.Contains(err.Error(), "private") {
				t.Fatal("expected an error without credentials")
			}
			if n := posts.Load(); n > 1 || (n == 1) != tc.wantPost {
				t.Fatalf("unexpected number of reveal requests: %d", n)
			}
		})
	}
}

func TestPairCommandTTL(t *testing.T) {
	id := strings.Repeat("a", 64)
	base := "https://relay.example/i/" + id
	link := "tuka://connect?name=Test&pair=" + strings.Repeat("b", 64) + "&url=" + url.QueryEscape(base) + "&v=2"
	admin := strings.Repeat("c", 64)
	var gotTTL []string
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		switch r.Method + " " + r.URL.Path {
		case "GET /api/chat/settings":
			fmt.Fprintf(w, `{"settings":{"remoteAccess":{"tunnel":{"enabled":true,"instanceId":%q,"publicBaseUrl":%q}}}}`, id, base)
		case "GET /api/chat/remote/status":
			fmt.Fprintf(w, `{"remote":{"tunnel":{"state":"connected","instanceId":%q}}}`, id)
		case "POST /api/chat/remote/token/reveal":
			gotTTL = append(gotTTL, r.URL.RawQuery)
			json.NewEncoder(w).Encode(map[string]string{"relayConnectUrl": link})
		default:
			http.NotFound(w, r)
		}
	}))
	defer server.Close()
	dir := t.TempDir()
	cleanup, err := computerclient.Publish(dir, server.Listener.Addr().String(), admin)
	if err != nil {
		t.Fatal(err)
	}
	defer cleanup()
	if _, err := pairCommand([]string{"--data-dir", dir}); err != nil {
		t.Fatal(err)
	}
	if _, err := pairCommand([]string{"--data-dir", dir, "--ttl", "5m"}); err != nil {
		t.Fatal(err)
	}
	if _, err := pairCommand([]string{"--data-dir", dir, "--ttl", "24h"}); err != nil {
		t.Fatal(err)
	}
	if _, err := pairCommand([]string{"--data-dir", dir, "--ttl", "30s"}); err == nil {
		t.Fatal("expected short ttl to be rejected")
	}
	if len(gotTTL) != 3 || gotTTL[0] != "ttl=4h" || gotTTL[1] != "" || gotTTL[2] != "ttl=24h" {
		t.Fatalf("unexpected reveal queries: %q", gotTTL)
	}
}
