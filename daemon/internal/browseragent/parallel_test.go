package browseragent

import (
	"bytes"
	"context"
	"encoding/json"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"
)

// Exercise the packaged worker, both relay WebSockets and real pinned CLI
// sessions. Only chrome.* is simulated, so this never connects to a real profile.
func TestParallelBridge(t *testing.T) {
	if exec.Command("node", "-e", "process.exit(typeof WebSocket === 'function' ? 0 : 1)").Run() != nil {
		t.Skip("needs node with WebSocket")
	}
	bin, err := exec.LookPath("agent-browser")
	if err != nil {
		t.Skip("requires agent-browser")
	}
	home := t.TempDir()
	if err := os.Mkdir(filepath.Join(home, "Default"), 0700); err != nil {
		t.Fatal(err)
	}
	t.Setenv("HOME", home)
	m := NewManager(ManagerConfig{EnableRelay: true, RelayAddr: "127.0.0.1:0", allowEmptyExtOrigin: true,
		PreferredBrowser: BrowserChrome, ExecutablePath: bin, AgentBrowserBin: bin, UserDataDir: home})
	defer m.Close(context.Background())
	r := m.relay
	if r == nil {
		t.Fatal("relay not listening")
	}
	ctx, cancel := context.WithTimeout(t.Context(), 20*time.Second)
	defer cancel()
	cfg, _ := json.Marshal(map[string]string{"relayUrl": "ws://" + r.Addr() + "/extension", "token": r.Token()})
	worker := exec.CommandContext(ctx, "node", "tests/parallel-bridge.cjs")
	worker.Stdin = bytes.NewReader(cfg)
	worker.Stderr = os.Stderr
	if err := worker.Start(); err != nil {
		t.Fatal(err)
	}
	defer func() { cancel(); _ = worker.Wait() }()
	for !r.supportsParallelRuns("auto") {
		select {
		case <-ctx.Done():
			t.Fatal("missing extension handshake")
		case <-time.After(10 * time.Millisecond):
		}
	}
	var finish []func()
	var targets []string
	var sessions []*ManagedSession
	takeover := make(chan string, 2)
	open := func(group string) {
		t.Helper()
		spec := resolveTabGroup(group, "", "")
		child, err := r.openRun(ctx, "auto", spec, func() { takeover <- group })
		if err != nil {
			t.Fatal(err)
		}
		if err = child.SetControl(ctx, true); err != nil {
			r.closeRun(child)
			t.Fatal(err)
		}
		sess, _, err := m.openRunSession(ctx, child, SessionRequest{})
		end := child.BeginTakeover()
		closeSession := sync.OnceFunc(func() {
			defer r.closeRun(child)
			end()
			if err := child.SetControl(ctx, false); err != nil {
				t.Error(err)
			}
			if sess != nil {
				if err := m.closeRunSession(bin, sess); err != nil {
					t.Error(err)
				}
			}
		})
		finish = append(finish, closeSession)
		if err != nil {
			t.Fatal(err)
		}
		sessions = append(sessions, sess)
		res, err := child.PrepareTabGroup(ctx, spec)
		if err != nil || !res.Found {
			t.Fatal(res, err)
		}
		targets = append(targets, res.TargetID)
		out, err := m.executeCLI(ctx, sess, bin, SubagentCLIInput{Args: []string{"tab", "list", "--json"}}, 0)
		if err != nil || out.ExitCode != 0 {
			t.Fatalf("list tabs: %v %s %s", err, out.Stdout, out.Stderr)
		}
		var list struct {
			Data struct {
				Tabs []struct{ TargetID string }
			}
		}
		if err := json.Unmarshal([]byte(extractJSONBody(out.Stdout)), &list); err != nil {
			t.Fatal(err, out.Stdout)
		}
		refs := 0
		for _, tab := range list.Data.Tabs {
			if tab.TargetID == res.TargetID {
				refs++
			}
		}
		if refs != 1 {
			t.Fatalf("expected one reference for %s: %s", res.TargetID, out.Stdout)
		}
	}
	defer func() {
		for _, f := range finish {
			f()
		}
	}()
	open("alpha")
	open("beta")
	if sessions[0].ABSession == sessions[1].ABSession {
		t.Fatal("shared CLI session")
	}
	list, err := m.executeCLI(ctx, sessions[1], bin, SubagentCLIInput{Args: []string{"tab", "list", "--json"}}, 0)
	if err != nil || list.ExitCode != 0 || !strings.Contains(list.Stdout, targets[1]) || strings.Contains(list.Stdout, targets[0]) {
		t.Fatalf("overlapping targets: %v %s %s", err, list.Stdout, list.Stderr)
	}
	eval := func(i int, expr string) string {
		res, err := m.executeCLI(ctx, sessions[i], bin, SubagentCLIInput{Args: []string{"eval", expr}}, 1)
		if err != nil || res.ExitCode != 0 {
			t.Errorf("eval failed: %v (exit=%d) %s", err, res.ExitCode, res.Stderr)
			return ""
		}
		return res.Stdout
	}
	// A lost discovery socket must not dispose or restart healthy children.
	r.mu.RLock()
	discovery := r.extConn
	r.mu.RUnlock()
	r.dropExtensionConn(discovery, "simulate discovery reconnect")
	for !r.supportsParallelRuns("auto") {
		select {
		case <-ctx.Done():
			t.Fatal("discovery did not reconnect")
		case <-time.After(10 * time.Millisecond):
		}
	}
	for _, sess := range sessions {
		if !sess.runRelay.Connected() {
			t.Fatal("discovery reconnect disposed a child")
		}
	}
	out := make(chan string, 1)
	go func() { out <- eval(0, "'probe'") }()
	b := eval(1, "'probe'")
	if a := <-out; !strings.Contains(a, "alpha") || !strings.Contains(b, "beta") {
		t.Fatalf("a=%s b=%s", a, b)
	}
	_, _ = m.executeCLI(ctx, sessions[0], bin, SubagentCLIInput{Args: []string{"eval", "'handoverProbe'"}}, 2)
	select {
	case group := <-takeover:
		if group != "alpha" {
			t.Fatal(group)
		}
	case <-ctx.Done():
		t.Fatal("handover not delivered")
	}
	finish[0]()
	if b := eval(1, "'probe'"); !strings.Contains(b, "beta") {
		t.Fatalf("survivor: %s", b)
	}
	open("alpha")
	if targets[2] != targets[0] || !strings.Contains(eval(2, "'followup'"), "alpha") {
		t.Fatal("follow-up lost original tab", targets)
	}

	// A stale reference can predate another group's ownership. Start gamma
	// while beta's tab is free, then hand it over during a new beta run.
	finish[1]()
	open("gamma")
	list, err = m.executeCLI(ctx, sessions[3], bin, SubagentCLIInput{Args: []string{"tab", "list", "--json"}}, 0)
	stale, _, found := parseTabRefFromListJSON(list.Stdout, targets[1])
	if err != nil || !found {
		t.Fatal("missing pre-handover tab", err, list.Stdout)
	}
	open("beta")
	if targets[4] != targets[1] {
		t.Fatal("did not resume beta", targets)
	}
	_ = eval(4, "'probe'")
	_, _ = m.executeCLI(ctx, sessions[4], bin, SubagentCLIInput{Args: []string{"eval", "'handoverProbe'"}}, 2)
	select {
	case group := <-takeover:
		if group != "beta" {
			t.Fatal(group)
		}
	case <-ctx.Done():
		t.Fatal("missing second handover")
	}
	finish[4]()
	switched, err := m.executeCLI(ctx, sessions[3], bin, SubagentCLIInput{Args: []string{"tab", stale}}, 3)
	if err != nil || switched.ExitCode == 0 || !strings.Contains(eval(3, "'probe'"), "gamma") {
		t.Fatalf("stale tab accepted after handover: %v %+v", err, switched)
	}
}
