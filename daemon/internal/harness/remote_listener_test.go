package harness

import (
	"context"
	"net/http"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/api"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/terminal"
	"google.golang.org/adk/v2/session"
)

func TestRemoteListenerManagerHotLifecycle(t *testing.T) {
	terminals := terminal.NewManager(terminal.Options{})
	srv, err := api.NewServer(api.Config{
		Terminals:      terminals,
		AppName:        "tuka",
		Sessions:       session.InMemoryService(),
		InternalAPIKey: strings.Repeat("a", 64),
		DefaultUserID:  "local",
	})
	if err != nil {
		t.Fatal(err)
	}
	hub := api.NewEventHub()
	defer hub.Close()
	mgr := newRemoteListenerManager(context.Background(), srv, hub, nil)
	defer mgr.Close(context.Background())

	token1 := strings.Repeat("1", 64)
	st := mgr.Apply(context.Background(), localsettings.RemoteAccessConfig{
		Enabled:             true,
		Addr:                "127.0.0.1:0",
		Token:               token1,
		AllowRemoteTerminal: new(false),
	})
	if st.State != "listening" || st.BoundAddr == "" {
		t.Fatalf("expected listening state, got %+v", st)
	}

	if terminals.Enabled() {
		t.Fatal("terminal policy not applied")
	}
	client := &http.Client{Timeout: 3 * time.Second}
	req, _ := http.NewRequest(http.MethodGet, "http://"+st.BoundAddr+"/api/chat/capabilities", nil)
	req.Header.Set("Authorization", "Bearer "+token1)
	resp, err := client.Do(req)
	if err != nil {
		t.Fatalf("request remote listener: %v", err)
	}
	_ = resp.Body.Close()
	if resp.StatusCode != http.StatusOK {
		t.Fatalf("expected 200 with token1, got %d", resp.StatusCode)
	}

	// Rotate token in-place on the same listener.
	token2 := strings.Repeat("2", 64)
	st2 := mgr.Apply(context.Background(), localsettings.RemoteAccessConfig{
		Enabled: true,
		Addr:    "127.0.0.1:0",
		Token:   token2,
	})
	if !terminals.Enabled() {
		t.Fatal("default terminal policy not restored")
	}
	if st2.State != "listening" || st2.BoundAddr != st.BoundAddr {
		t.Fatalf("expected same listener kept alive, got %+v vs %+v", st2, st)
	}

	reqOld, _ := http.NewRequest(http.MethodGet, "http://"+st.BoundAddr+"/api/chat/capabilities", nil)
	reqOld.Header.Set("Authorization", "Bearer "+token1)
	respOld, err := client.Do(reqOld)
	if err != nil {
		t.Fatal(err)
	}
	_ = respOld.Body.Close()
	if respOld.StatusCode != http.StatusUnauthorized {
		t.Fatalf("expected 401 for rotated old token, got %d", respOld.StatusCode)
	}

	reqNew, _ := http.NewRequest(http.MethodGet, "http://"+st.BoundAddr+"/api/chat/capabilities", nil)
	reqNew.Header.Set("Authorization", "Bearer "+token2)
	respNew, err := client.Do(reqNew)
	if err != nil {
		t.Fatal(err)
	}
	_ = respNew.Body.Close()
	if respNew.StatusCode != http.StatusOK {
		t.Fatalf("expected 200 for rotated new token, got %d", respNew.StatusCode)
	}

	// Disabling stops the listener cleanly.
	stOff := mgr.Apply(context.Background(), localsettings.RemoteAccessConfig{
		Enabled: false,
		Addr:    "127.0.0.1:0",
		Token:   token2,
	})
	if stOff.State != "disabled" {
		t.Fatalf("expected disabled state, got %+v", stOff)
	}

	// Reuse the actual port immediately, even if the previous Serve goroutine
	// has not started accepting connections yet.
	cfg := localsettings.RemoteAccessConfig{Addr: st.BoundAddr, Token: token2}
	for i := range 10 {
		cfg.Enabled = true
		if s := mgr.Apply(t.Context(), cfg); s.State != "listening" || s.BoundAddr != cfg.Addr {
			t.Fatalf("re-enable %d on %s: %+v", i, cfg.Addr, s)
		}
		cfg.Enabled = false
		mgr.Apply(t.Context(), cfg)
	}
}
