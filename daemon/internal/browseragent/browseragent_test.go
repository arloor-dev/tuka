package browseragent

import (
	"bufio"
	"bytes"
	"context"
	"crypto/sha1"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/png"
	"io"
	"iter"
	"log/slog"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"slices"
	"strconv"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/controlrun"
	"github.com/arloor/tuka/daemon/internal/hitl"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/subagentrun"
	"github.com/arloor/tuka/daemon/internal/tools"
	"github.com/gorilla/websocket"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/session/compaction"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func TestDarwinAppBundlePath(t *testing.T) {
	for _, tc := range []struct {
		executable, want string
	}{
		{"/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge", "/Applications/Microsoft Edge.app"},
		{"/Users/foo/Applications/Google Chrome.app/Contents/MacOS/Google Chrome", "/Users/foo/Applications/Google Chrome.app"},
		{"/usr/bin/microsoft-edge", ""},
	} {
		if got := darwinAppBundlePath(tc.executable); got != tc.want {
			t.Errorf("darwinAppBundlePath(%q) = %q, want %q", tc.executable, got, tc.want)
		}
	}
}

func TestDetectBrowserPrefersEdgeOverChrome(t *testing.T) {
	home := t.TempDir()
	edgeProfileDir := filepath.Join(home, "Library", "Application Support", "Microsoft Edge", "Default")
	chromeProfileDir := filepath.Join(home, "Library", "Application Support", "Google", "Chrome", "Default")
	if err := os.MkdirAll(edgeProfileDir, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(chromeProfileDir, 0o700); err != nil {
		t.Fatal(err)
	}

	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"
	chromeBin := "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

	m := NewManager(ManagerConfig{
		goos:    "darwin",
		homeDir: func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == chromeBin {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		lookPath: func(string) (string, error) { return "", errors.New("not found") },
	})
	defer m.Close(context.Background())

	spec, err := m.DetectBrowser(SessionRequest{})
	if err != nil {
		t.Fatalf("DetectBrowser: %v", err)
	}
	if spec.Kind != BrowserEdge {
		t.Fatalf("Kind = %q, want %q", spec.Kind, BrowserEdge)
	}
	if spec.ExecutablePath != edgeBin {
		t.Fatalf("ExecutablePath = %q, want %q", spec.ExecutablePath, edgeBin)
	}
	wantDataDir := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if spec.UserDataDir != wantDataDir {
		t.Fatalf("UserDataDir = %q, want %q", spec.UserDataDir, wantDataDir)
	}
	if spec.ProfileDir != "Default" {
		t.Fatalf("ProfileDir = %q, want Default", spec.ProfileDir)
	}
}

func TestDetectBrowserFallsBackToChromeWhenEdgeMissing(t *testing.T) {
	home := t.TempDir()
	chromeProfileDir := filepath.Join(home, "Library", "Application Support", "Google", "Chrome", "Default")
	if err := os.MkdirAll(chromeProfileDir, 0o700); err != nil {
		t.Fatal(err)
	}

	chromeBin := "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
	m := NewManager(ManagerConfig{
		goos:    "darwin",
		homeDir: func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == chromeBin {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			if strings.HasPrefix(path, home) {
				return os.Stat(path)
			}
			return nil, os.ErrNotExist
		},
		lookPath: func(string) (string, error) { return "", errors.New("not found") },
	})
	defer m.Close(context.Background())

	spec, err := m.DetectBrowser(SessionRequest{})
	if err != nil {
		t.Fatalf("DetectBrowser: %v", err)
	}
	if spec.Kind != BrowserChrome {
		t.Fatalf("Kind = %q, want %q", spec.Kind, BrowserChrome)
	}
	if spec.ExecutablePath != chromeBin {
		t.Fatalf("ExecutablePath = %q, want %q", spec.ExecutablePath, chromeBin)
	}
	wantDataDir := filepath.Join(home, "Library", "Application Support", "Google", "Chrome")
	if spec.UserDataDir != wantDataDir {
		t.Fatalf("UserDataDir = %q, want %q", spec.UserDataDir, wantDataDir)
	}
}

func TestDetectBrowserNeitherInstalledReturnsUnavailable(t *testing.T) {
	home := t.TempDir()
	m := NewManager(ManagerConfig{
		goos:     "darwin",
		homeDir:  func() (string, error) { return home, nil },
		statFile: func(string) (os.FileInfo, error) { return nil, os.ErrNotExist },
		lookPath: func(string) (string, error) { return "", errors.New("not found") },
	})
	defer m.Close(context.Background())

	_, err := m.DetectBrowser(SessionRequest{})
	if code, ok := tools.ErrorCodeOf(err); !ok || code != tools.ErrorUnavailable {
		t.Fatalf("err = %v (code=%q, ok=%v), want unavailable", err, code, ok)
	}
}

func TestResolveProfileDirectoryUsesLastUsedAndDisplayNames(t *testing.T) {
	home := t.TempDir()
	userData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(userData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(filepath.Join(userData, "Profile 1"), 0o700); err != nil {
		t.Fatal(err)
	}
	localState := map[string]any{
		"profile": map[string]any{
			"last_used": "Profile 1",
			"info_cache": map[string]any{
				"Default":   map[string]any{"name": "Personal"},
				"Profile 1": map[string]any{"name": "Work"},
			},
		},
	}
	raw, _ := json.Marshal(localState)
	if err := os.WriteFile(filepath.Join(userData, "Local State"), raw, 0o600); err != nil {
		t.Fatal(err)
	}

	m := NewManager(ManagerConfig{goos: "darwin", homeDir: func() (string, error) { return home, nil }})
	defer m.Close(context.Background())

	// Default resolves last_used ("Profile 1").
	dir, display, err := m.resolveProfileDirectory(userData, "")
	if err != nil {
		t.Fatalf("resolve default: %v", err)
	}
	if dir != "Profile 1" || display != "Work" {
		t.Fatalf("got (%q, %q), want (Profile 1, Work)", dir, display)
	}

	// Display name lookup (case-insensitive).
	dir, display, err = m.resolveProfileDirectory(userData, "personal")
	if err != nil {
		t.Fatalf("resolve by display name: %v", err)
	}
	if dir != "Default" || display != "Personal" {
		t.Fatalf("got (%q, %q), want (Default, Personal)", dir, display)
	}

	// Path traversal rejected.
	if _, _, err := m.resolveProfileDirectory(userData, "../etc"); err == nil {
		t.Fatal("expected path traversal error")
	}

	// Unknown profile returns NotFound with hints.
	if _, _, err := m.resolveProfileDirectory(userData, "Ghost"); err == nil {
		t.Fatal("expected not found error")
	} else if code, ok := tools.ErrorCodeOf(err); !ok || code != tools.ErrorNotFound {
		t.Fatalf("error code = %q, want not_found", code)
	}
}

func TestStageUserProfileCopiesAuthAndSkipsCachesAndLocks(t *testing.T) {
	src := t.TempDir()
	defDir := filepath.Join(src, "Default")
	mustWrite := func(rel, content string) {
		t.Helper()
		full := filepath.Join(src, rel)
		if err := os.MkdirAll(filepath.Dir(full), 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(full, []byte(content), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	mustWrite("Local State", `{"profile":{"last_used":"Default"}}`)
	mustWrite("Default/Cookies", "cookie-db")
	mustWrite("Default/Preferences", `{"ok":true}`)
	mustWrite("Default/Network/Cookies", "win-cookie-db")
	mustWrite("Default/Local Storage/leveldb/000001.ldb", "ls-data")
	mustWrite("Default/Local Storage/leveldb/LOCK", "lockfile")
	mustWrite("Default/Cache/blob.bin", "huge-cache")
	mustWrite("Default/SingletonLock", "host-pid")
	_ = defDir

	staged, err := stageUserProfile(src, "Default", nil)
	if err != nil {
		t.Fatalf("stageUserProfile: %v", err)
	}
	defer func() { _ = os.RemoveAll(staged) }()

	for _, want := range []string{
		"Local State",
		"Default/Cookies",
		"Default/Preferences",
		"Default/Network/Cookies",
		"Default/Local Storage/leveldb/000001.ldb",
	} {
		if _, err := os.Stat(filepath.Join(staged, want)); err != nil {
			t.Fatalf("expected staged file %q to exist: %v", want, err)
		}
	}
	for _, skip := range []string{
		"Default/Local Storage/leveldb/LOCK",
		"Default/Cache/blob.bin",
		"Default/SingletonLock",
	} {
		if _, err := os.Stat(filepath.Join(staged, skip)); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("expected %q to be skipped, got err=%v", skip, err)
		}
	}
}

func TestValidateSubagentCLIArgs(t *testing.T) {
	got, err := validateSubagentCLIArgs([]string{"agent-browser", "open", "https://example.com"})
	if err != nil {
		t.Fatalf("valid args failed: %v", err)
	}
	if !slices.Equal(got, []string{"open", "https://example.com"}) {
		t.Fatalf("cleaned args = %v", got)
	}

	blocked := [][]string{
		{"--session", "other", "open", "https://example.com"},
		{"open", "--cdp=9222", "https://example.com"},
		{"open", "--pin-tab", "https://example.com"},
		{"open", "--no-pin-tab", "https://example.com"},
		{"open", "--profile", "Default"},
		{"--executable-path", "/bin/sh", "open"},
		{"connect", "ws://127.0.0.1:9222"},
		{"close"},
		{"install"},
	}
	for _, args := range blocked {
		if _, err := validateSubagentCLIArgs(args); err == nil {
			t.Fatalf("expected %v to be rejected", args)
		}
	}
}

func TestNormalizeScreenshotArgs(t *testing.T) {
	dir := t.TempDir()
	args, path := normalizeScreenshotArgs([]string{"screenshot", "--annotate"}, dir, 3)
	want := filepath.Join(dir, "shot-3.png")
	if path != want {
		t.Fatalf("path = %q, want %q", path, want)
	}
	if !slices.Equal(args, []string{"screenshot", "--annotate", want}) {
		t.Fatalf("args = %v", args)
	}

	args, path = normalizeScreenshotArgs([]string{"screenshot", "page.png"}, dir, 4)
	wantRel := filepath.Join(dir, "shot-4-page.png")
	if path != wantRel || !slices.Equal(args, []string{"screenshot", wantRel}) {
		t.Fatalf("relative screenshot = (%v, %q), want %q", args, path, wantRel)
	}

	args, path = normalizeScreenshotArgs([]string{"screenshot", ".menu-preview"}, dir, 5)
	wantSel := filepath.Join(dir, "shot-5.png")
	if path != wantSel || !slices.Equal(args, []string{"screenshot", ".menu-preview", wantSel}) {
		t.Fatalf("selector screenshot = (%v, %q), want selector preserved + %q", args, path, wantSel)
	}

	args, path = normalizeScreenshotArgs([]string{"screenshot", "#preview", "custom.png"}, dir, 6)
	wantSelPath := filepath.Join(dir, "shot-6-custom.png")
	if path != wantSelPath || !slices.Equal(args, []string{"screenshot", "#preview", wantSelPath}) {
		t.Fatalf("selector+path screenshot = (%v, %q), want %q", args, path, wantSelPath)
	}

	if isShot, full, hasSel := inspectScreenshotArgs([]string{"screenshot", ".menu-preview"}); !isShot || full || !hasSel {
		t.Fatalf("inspectScreenshotArgs selector = (%v,%v,%v)", isShot, full, hasSel)
	}
	if isShot, full, hasSel := inspectScreenshotArgs([]string{"screenshot", "--full"}); !isShot || !full || hasSel {
		t.Fatalf("inspectScreenshotArgs full = (%v,%v,%v)", isShot, full, hasSel)
	}
	if isShot, full, hasSel := inspectScreenshotArgs([]string{"screenshot", "--annotate"}); !isShot || full || hasSel {
		t.Fatalf("inspectScreenshotArgs viewport = (%v,%v,%v)", isShot, full, hasSel)
	}
}

func TestCleanBrowserEnvStripsSecrets(t *testing.T) {
	envMap := map[string]string{
		"HOME":              "/Users/alice",
		"PATH":              "/usr/bin:/opt/homebrew/bin",
		"HTTPS_PROXY":       "http://127.0.0.1:7890",
		"OPENAI_API_KEY":    "sk-secret-openai",
		"DEEPSEEK_API_KEY":  "sk-secret-deepseek",
		"GROK_API_KEY":      "sk-secret-grok",
		"TUKA_DAEMON_TOKEN": "secret-token",
		"FEISHU_APP_SECRET": "secret-feishu",
	}
	env := cleanBrowserEnv(func(k string) string { return envMap[k] })
	joined := strings.Join(env, "\n")
	for _, leaked := range []string{"sk-secret-openai", "sk-secret-deepseek", "sk-secret-grok", "secret-token", "secret-feishu"} {
		if strings.Contains(joined, leaked) {
			t.Fatalf("secret %q leaked into browser env", leaked)
		}
	}
	wantHTTPS := "HTTPS_PROXY=http://127.0.0.1:7890"
	wantNoProxy := "NO_PROXY=127.0.0.1,localhost,::1"
	wantMergedNoProxy := "NO_PROXY=.corp.internal,localhost,127.0.0.1,::1"
	if runtime.GOOS == "windows" {
		wantHTTPS = "https_proxy=http://127.0.0.1:7890"
		wantNoProxy = "no_proxy=127.0.0.1,localhost,::1"
		wantMergedNoProxy = "no_proxy=.corp.internal,localhost,127.0.0.1,::1"
	}
	for _, want := range []string{"HOME=/Users/alice", wantHTTPS, wantNoProxy, "AGENT_BROWSER_CONTENT_BOUNDARIES=1"} {
		if !strings.Contains(joined, want) {
			t.Fatalf("expected %q in browser env", want)
		}
	}

	// Existing NO_PROXY entries are preserved while loopback hosts are ensured.
	envWithNoProxy := cleanBrowserEnv(func(k string) string {
		if k == "NO_PROXY" {
			return ".corp.internal,localhost"
		}
		return envMap[k]
	})
	if !strings.Contains(strings.Join(envWithNoProxy, "\n"), wantMergedNoProxy) {
		t.Fatalf("expected merged NO_PROXY in env, got %v", envWithNoProxy)
	}
}

func TestSubagentContextIsolationAndBrowserReuse(t *testing.T) {
	home := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(edgeUserData, "Local State"),
		[]byte(`{"profile":{"last_used":"Default","info_cache":{"Default":{"name":"Work"}}}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	var launches atomic.Int32
	var closes atomic.Int32
	var capturedStagedDirs []string
	var lastLaunchedHeaded bool

	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: "/fake/agent-browser",
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == "/fake/agent-browser" {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		launchBrowser: func(_ context.Context, spec BrowserSpec, stagedDir string, headed bool, _ []string) (*launchedBrowser, error) {
			launches.Add(1)
			lastLaunchedHeaded = headed
			capturedStagedDirs = append(capturedStagedDirs, stagedDir)
			done := make(chan struct{})
			return &launchedBrowser{
				done:  done,
				wsURL: "ws://127.0.0.1:41234/devtools/browser/fake",
				stop: func() {
					closes.Add(1)
					select {
					case <-done:
					default:
						close(done)
					}
				},
			}, nil
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			// args = ["--session", "<id>", "--cdp", "<wsURL>", <subcmd>...]
			if len(args) < 5 || args[0] != "--session" || args[2] != "--cdp" || args[3] != "ws://127.0.0.1:41234/devtools/browser/fake" {
				return cliExecResult{ExitCode: 1, Stderr: "missing --session/--cdp flags"}, nil
			}
			subArgs := args[4:]
			switch subArgs[0] {
			case "open":
				return cliExecResult{Stdout: "✓ Example Domain\n  https://example.com/"}, nil
			case "snapshot":
				return cliExecResult{Stdout: "--- AGENT_BROWSER_PAGE_CONTENT nonce=abc ---\nVERBOSE_SNAPSHOT_ONLY_IN_SUBAGENT\n@e1 [heading] Example Domain\n--- END_AGENT_BROWSER_PAGE_CONTENT nonce=abc ---"}, nil
			case "get":
				if len(subArgs) >= 2 && subArgs[1] == "url" {
					return cliExecResult{Stdout: "--- AGENT_BROWSER_PAGE_CONTENT nonce=abc ---\nhttps://example.com/\n--- END_AGENT_BROWSER_PAGE_CONTENT nonce=abc ---"}, nil
				}
				if len(subArgs) >= 2 && subArgs[1] == "title" {
					return cliExecResult{Stdout: "Example Domain"}, nil
				}
			}
			return cliExecResult{Stdout: "ok"}, nil
		},
	})
	defer m.Close(context.Background())

	subModel := &scriptedSubagentModel{}
	var actions []string
	var progressInvocation string
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions
	browserTool, err := NewTool(ToolConfig{SessionService: parentSessions, ControlRuns: controlrun.New(),
		Manager:   m,
		Model:     subModel,
		RunLogDir: t.TempDir(),
		OnProgress: func(_, sid, inv, call string, step int, action string) {
			if sid != "conv-1" || inv == "" || call != "parent-br-call" || step != len(actions)+1 {
				t.Errorf("unexpected progress identity or sequence: %q %q %q %d", sid, inv, call, step)
			}
			progressInvocation = inv
			actions = append(actions, action)
		},
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &scriptedParentModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "tuka_main_test",
		Model: parentModel,
		Tools: []adktool.Tool{browserTool},
	})
	if err != nil {
		t.Fatalf("llmagent.New: %v", err)
	}

	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka_test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	// Turn 1: delegates to browser_agent (keeps browser alive for follow-ups).
	for _, runErr := range parentRunner.Run(
		context.Background(),
		"local",
		"conv-1",
		genai.NewContentFromText("Open example.com and summarize it", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("turn 1 failed: %v", runErr)
		}
	}

	if strings.Join(actions, ",") != "open,snapshot" {
		t.Fatalf("unexpected browser steps: %v", actions)
	}

	// Verify subagent ran multiple steps, fallback launched a visible window by default,
	// and parent NEVER saw the verbose snapshot.
	if launches.Load() != 1 {
		t.Fatalf("launches after turn 1 = %d, want 1", launches.Load())
	}
	if !lastLaunchedHeaded {
		t.Fatalf("expected default fallback launch to be headed (visible window)")
	}
	if len(parentModel.seenPromptTexts) < 2 {
		t.Fatalf("expected parent model to see tool response, got %d requests", len(parentModel.seenPromptTexts))
	}
	for i, reqText := range parentModel.seenPromptTexts {
		if strings.Contains(reqText, "VERBOSE_SNAPSHOT_ONLY_IN_SUBAGENT") {
			t.Fatalf("parent model request %d leaked subagent snapshot!", i)
		}
	}
	if !strings.Contains(parentModel.seenPromptTexts[1], "Example Domain") ||
		!strings.Contains(parentModel.seenPromptTexts[1], "Default (Work)") {
		t.Fatalf("parent tool response missing summary/profile metadata: %s", parentModel.seenPromptTexts[1])
	}

	// Verify persisted parent session history contains NO subagent snapshot details.
	sessResp, err := parentSessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka_test", UserID: "local", SessionID: "conv-1",
	})
	if err != nil {
		t.Fatalf("get parent session: %v", err)
	}
	matchedProgress := false
	for ev := range sessResp.Session.Events().All() {
		if ev.InvocationID == progressInvocation && ev.Content != nil {
			for _, part := range ev.Content.Parts {
				if part.FunctionCall != nil && part.FunctionCall.ID == "parent-br-call" {
					matchedProgress = true
				}
			}
		}
		raw, _ := json.Marshal(ev)
		if strings.Contains(string(raw), "VERBOSE_SNAPSHOT_ONLY_IN_SUBAGENT") {
			t.Fatalf("parent session event leaked subagent snapshot!")
		}
	}

	if !matchedProgress {
		t.Fatal("live progress did not match a parent tool call")
	}
	actions = nil

	// Turn 2: follow-up in same conversation reuses the SAME Edge instance and closes after.
	parentModel.closeAfter = true
	subModel.calls = 0
	for _, runErr := range parentRunner.Run(
		context.Background(),
		"local",
		"conv-1",
		genai.NewContentFromText("Check again and close browser", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("turn 2 failed: %v", runErr)
		}
	}
	if launches.Load() != 1 {
		t.Fatalf("launches after turn 2 = %d, want 1 (reused session)", launches.Load())
	}
	if closes.Load() != 1 {
		t.Fatalf("closes after CloseAfter=true = %d, want 1", closes.Load())
	}
	if len(capturedStagedDirs) == 1 {
		if _, err := os.Stat(capturedStagedDirs[0]); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("expected staged dir %q to be removed on close", capturedStagedDirs[0])
		}
	}

	// Reopen the actual database: both complete child conversations survive,
	// with links indexed from child state and no extra parent events.
	if err := persistent.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()
	children, err := reopened.Sessions.List(context.Background(), &session.ListRequest{AppName: SubagentName, UserID: "local"})
	if err != nil {
		t.Fatal(err)
	}
	if len(children.Sessions) != 2 {
		t.Fatalf("child sessions after restart: %d", len(children.Sessions))
	}
	parent, err := reopened.Sessions.Get(context.Background(), &session.GetRequest{AppName: "tuka_test", UserID: "local", SessionID: "conv-1"})
	if err != nil {
		t.Fatal(err)
	}
	for ev := range parent.Session.Events().All() {
		if ev.CustomMetadata["subagent_run"] != nil {
			t.Fatal("run link polluted parent history")
		}
	}
	runs, err := reopened.Catalog.SubagentSessions(t.Context(), "tuka_test", "local", "conv-1")
	if err != nil || len(runs) != 2 {
		t.Fatalf("parent links after restart: %+v, %v", runs, err)
	}
	links := map[string]bool{}
	for _, run := range runs {
		links[run.SessionID] = true
	}
	for _, child := range children.Sessions {
		if !links[child.ID()] {
			t.Fatalf("missing parent link for %s", child.ID())
		}
		loaded, err := reopened.Sessions.Get(context.Background(), &session.GetRequest{AppName: SubagentName, UserID: "local", SessionID: child.ID()})
		if err != nil {
			t.Fatal(err)
		}
		state, err := loaded.Session.State().Get("subagent_run")
		if err != nil {
			t.Fatal(err)
		}
		meta := state.(map[string]any)
		if meta["status"] != "completed" || meta["run_id"] != child.ID() || meta["parent_session_id"] != "conv-1" || meta["parent_call_id"] != "parent-br-call" {
			t.Fatalf("bad run metadata: %+v", meta)
		}
		var rawHistory strings.Builder
		for ev := range loaded.Session.Events().All() {
			if ev.Content != nil {
				raw, _ := json.Marshal(ev.Content)
				rawHistory.Write(raw)
			}
		}
		if !strings.Contains(rawHistory.String(), "VERBOSE_SNAPSHOT_ONLY_IN_SUBAGENT") || !strings.Contains(rawHistory.String(), "Example Domain") {
			t.Fatal("full child history lost after restart")
		}
		if _, err := os.Stat(meta["trace_path"].(string)); err != nil {
			t.Fatal(err)
		}
	}
	mainSessions, err := reopened.Sessions.List(context.Background(), &session.ListRequest{AppName: "tuka_test", UserID: "local"})
	if err != nil || len(mainSessions.Sessions) != 1 {
		t.Fatalf("subagents leaked into main session listing: %v", err)
	}
}

func TestHasInstalledBridgeExtension(t *testing.T) {
	root := t.TempDir()
	extDir := filepath.Join(root, "Browser Bridge")
	for _, tc := range []struct {
		name, secure, preferences string
		path, extDir              string
		want                      bool
	}{
		{name: "secure preferences", path: extDir + string(filepath.Separator) + ".", extDir: extDir, secure: `,"state":1`, want: true},
		{name: "regular preferences", path: extDir, extDir: extDir, secure: "invalid", preferences: `,"state":"active","disable_reasons":[]`, want: true},
		{name: "enabled string", path: extDir, extDir: extDir, secure: `,"state":"ENABLED","disable_reasons":0`, want: true},
		{name: "implicit state", path: extDir, extDir: extDir, secure: `,"disable_reasons":[]`, want: true},
		{name: "disabled", path: extDir, extDir: extDir, secure: `,"state":0`},
		{name: "uninstalled", path: extDir, extDir: extDir, secure: `,"state":"uninstalled"`},
		{name: "disable reasons", path: extDir, extDir: extDir, secure: `,"state":1,"disable_reasons":[1]`},
		{name: "legacy disable reasons", path: extDir, extDir: extDir, secure: `,"state":1,"disable_reasons":1`},
		{name: "other extension", path: extDir + " Other", extDir: extDir, secure: `,"state":1`},
		{name: "empty extension directory", path: extDir, secure: `,"state":1`},
		{name: "path case", path: filepath.Join(root, "BROWSER BRIDGE"), extDir: extDir, secure: `,"state":1`, want: runtime.GOOS == "windows" || runtime.GOOS == "darwin"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			userData := t.TempDir()
			profile := filepath.Join(userData, "Profile 1")
			if err := os.Mkdir(profile, 0o700); err != nil {
				t.Fatal(err)
			}
			for name, fields := range map[string]string{"Secure Preferences": tc.secure, "Preferences": tc.preferences} {
				if fields == "" {
					continue
				}
				contents := fields
				if strings.HasPrefix(fields, ",") {
					contents = fmt.Sprintf(`{"extensions":{"settings":{"bridge":{"path":%q%s}}}}`, tc.path, fields)
				}
				if err := os.WriteFile(filepath.Join(profile, name), []byte(contents), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			if got := hasInstalledBridgeExtension(userData, "Profile 1", tc.extDir); got != tc.want {
				t.Fatalf("hasInstalledBridgeExtension = %v, want %v", got, tc.want)
			}
		})
	}

	t.Run("resolved symlinks", func(t *testing.T) {
		userData := t.TempDir()
		profile := filepath.Join(userData, "Default")
		for _, dir := range []string{profile, extDir} {
			if err := os.Mkdir(dir, 0o700); err != nil {
				t.Fatal(err)
			}
		}
		link := filepath.Join(root, "Bridge Link")
		if err := os.Symlink(extDir, link); err != nil {
			if runtime.GOOS == "windows" {
				t.Skipf("creating symlinks requires Windows privileges: %v", err)
			}
			t.Fatal(err)
		}
		prefs := fmt.Sprintf(`{"extensions":{"settings":{"bridge":{"path":%q}}}}`, link)
		if err := os.WriteFile(filepath.Join(profile, "Preferences"), []byte(prefs), 0o600); err != nil {
			t.Fatal(err)
		}
		if !hasInstalledBridgeExtension(userData, "Default", extDir) {
			t.Fatal("expected the symlink to match the bridge directory")
		}
	})
}

func TestStagedBrowserArgsDisableExtensions(t *testing.T) {
	for _, headed := range []bool{true, false} {
		args := buildStagedBrowserArgs(BrowserSpec{ProfileDir: "Profile 1"}, "staged", headed)
		for _, want := range []string{"--disable-extensions", "--profile-directory=Profile 1", "--user-data-dir=staged", "--remote-debugging-port=0"} {
			if !slices.Contains(args, want) {
				t.Errorf("headed=%v: missing %s in %v", headed, want, args)
			}
		}
		if slices.Contains(args, "--headless=new") == headed {
			t.Errorf("headed=%v: unexpected headless flag in %v", headed, args)
		}
	}
}

func bridgeSessionTestConfig(t *testing.T) ManagerConfig {
	t.Helper()
	home := t.TempDir()
	userData := filepath.Join(home, "Edge")
	if err := os.MkdirAll(filepath.Join(userData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	return ManagerConfig{
		ExecutablePath:  "/fake/msedge",
		AgentBrowserBin: "/fake/agent-browser",
		UserDataDir:     userData,
		DataDir:         filepath.Join(home, "tuka"),
		EnableRelay:     true,
		RelayAddr:       "127.0.0.1:0",
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == "/fake/msedge" || path == "/fake/agent-browser" {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		launchLiveBrowser: func(context.Context, BrowserSpec, []string) error {
			return errors.New("unexpected live launch")
		},
		launchBrowser: func(context.Context, BrowserSpec, string, bool, []string) (*launchedBrowser, error) {
			return &launchedBrowser{wsURL: "ws://staged"}, nil
		},
		connectSession: func(context.Context, string, string, string, bool, []string) error { return nil },
		closeABSession: func(context.Context, string, string, []string) error { return nil },
	}
}

func connectTestBridge(t *testing.T, ctx context.Context, relay *CDPRelay, browser string) (*websocket.Conn, <-chan struct{}) {
	t.Helper()
	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	ws, _, err := dialer.DialContext(ctx, "ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://test-browser-bridge"},
	})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = ws.Close() })
	probed := make(chan struct{}, 1)
	pong := ws.PingHandler()
	ws.SetPingHandler(func(message string) error {
		if message == "tuka-probe" {
			select {
			case probed <- struct{}{}:
			default:
			}
		}
		return pong(message)
	})
	if browser != "" {
		if err := ws.WriteJSON(map[string]string{"type": "hello", "browser": browser}); err != nil {
			t.Fatal(err)
		}
	}
	go func() {
		for {
			if _, _, err := ws.ReadMessage(); err != nil {
				return
			}
		}
	}()
	for !relay.Connected() || relay.BrowserKind() != browser {
		select {
		case <-ctx.Done():
			t.Fatal("bridge did not report its browser kind")
		case <-time.After(5 * time.Millisecond):
		}
	}
	return ws, probed
}

func TestEnsureSessionLaunchesLiveBridgeOnDemand(t *testing.T) {
	for _, previousConnection := range []bool{false, true} {
		t.Run(fmt.Sprintf("previous connection %v", previousConnection), func(t *testing.T) {
			cfg := bridgeSessionTestConfig(t)
			launches := make(chan BrowserSpec, 1)
			cfg.launchLiveBrowser = func(_ context.Context, spec BrowserSpec, _ []string) error {
				launches <- spec
				return nil
			}
			cfg.connectSession = func(_ context.Context, _, _ string, wsURL string, pinTab bool, _ []string) error {
				if !pinTab || wsURL == "ws://staged" {
					return fmt.Errorf("unexpected connect args: %s, pinTab=%v", wsURL, pinTab)
				}
				return nil
			}
			if !previousConnection {
				extDir := filepath.Join(cfg.DataDir, relayExtDirName)
				prefs := fmt.Sprintf(`{"extensions":{"settings":{"bridge":{"path":%q,"state":1}}}}`, extDir)
				if err := os.WriteFile(filepath.Join(cfg.UserDataDir, "Default", "Secure Preferences"), []byte(prefs), 0o600); err != nil {
					t.Fatal(err)
				}
			}
			m := NewManager(cfg)
			t.Cleanup(func() { m.Close(context.Background()) })
			ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
			defer cancel()
			if previousConnection {
				ws, _ := connectTestBridge(t, ctx, m.Relay(), BrowserEdge)
				_ = ws.Close()
				for m.Relay().Connected() {
					select {
					case <-ctx.Done():
						t.Fatal("bridge did not disconnect")
					case <-time.After(5 * time.Millisecond):
					}
				}
			}

			select {
			case <-launches:
				t.Fatal("browser launched before EnsureSession")
			default:
			}
			result := make(chan error, 1)
			go func() {
				sess, _, err := m.EnsureSession(ctx, "local", "on-demand", SessionRequest{RequireLive: true})
				if err == nil && (sess.Mode != ModeExtension || sess.owned != nil || sess.cdpURL != m.Relay().CDPWebSocketURL()) {
					err = fmt.Errorf("unexpected session: %+v", sess)
				}
				result <- err
			}()
			select {
			case spec := <-launches:
				if spec.Kind != BrowserEdge || spec.ExecutablePath != cfg.ExecutablePath || spec.UserDataDir != cfg.UserDataDir || spec.ProfileDir != "Default" {
					t.Fatalf("unexpected launch target: %+v", spec)
				}
			case err := <-result:
				t.Fatalf("EnsureSession finished before live launch: %v", err)
			case <-ctx.Done():
				t.Fatal(ctx.Err())
			}
			_, probed := connectTestBridge(t, ctx, m.Relay(), BrowserEdge)
			select {
			case err := <-result:
				if err != nil {
					t.Fatal(err)
				}
			case <-ctx.Done():
				t.Fatal(ctx.Err())
			}
			select {
			case <-probed:
			case <-ctx.Done():
				t.Fatal("EnsureSession did not probe the live extension")
			}
			m.CloseSession("local", "on-demand")
			if !m.Relay().Connected() {
				t.Fatal("closing the session disconnected the live bridge")
			}
		})
	}
}

func TestEnsureSessionFallsBackWhenLiveBridgeUnavailable(t *testing.T) {
	for _, tc := range []struct {
		name                      string
		req                       SessionRequest
		installed, fails, liveCDP bool
		cancelOnLaunch            bool
		wantLaunch                bool
		wantMode                  string
		wantError                 tools.ErrorCode
	}{
		{name: "launch failure", installed: true, fails: true, liveCDP: true, wantLaunch: true, wantMode: ModeAttached},
		{name: "connection timeout", installed: true, wantLaunch: true, wantMode: ModeStagedProfile},
		{name: "live-only timeout", req: SessionRequest{RequireLive: true}, installed: true, wantLaunch: true, wantError: tools.ErrorUnavailable},
		{name: "missing bridge", wantMode: ModeStagedProfile},
		{name: "headless", req: SessionRequest{Headless: true}, installed: true, wantMode: ModeStagedProfile},
		{name: "profile override", req: SessionRequest{Profile: "Default"}, installed: true, wantMode: ModeStagedProfile},
		{name: "cancelled", installed: true, cancelOnLaunch: true, wantLaunch: true, wantError: tools.ErrorCancelled},
	} {
		t.Run(tc.name, func(t *testing.T) {
			cfg := bridgeSessionTestConfig(t)
			ctx, cancel := context.WithCancel(context.Background())
			defer cancel()
			launched := false
			cfg.hasBridgeExtension = func(_, _, _ string) bool { return tc.installed }
			cfg.launchLiveBrowser = func(context.Context, BrowserSpec, []string) error {
				launched = true
				if tc.cancelOnLaunch {
					cancel()
				}
				if tc.fails {
					return errors.New("mock launch failure")
				}
				return nil
			}
			cfg.liveLaunchWaitTimeout = 20 * time.Millisecond
			if tc.wantMode != ModeStagedProfile {
				cfg.launchBrowser = func(context.Context, BrowserSpec, string, bool, []string) (*launchedBrowser, error) {
					t.Fatal("unexpected staged launch")
					return nil, nil
				}
			}
			if tc.liveCDP {
				if err := os.WriteFile(filepath.Join(cfg.UserDataDir, "DevToolsActivePort"), []byte("9222\n/devtools/browser/edge\n"), 0o600); err != nil {
					t.Fatal(err)
				}
				cfg.probeCDP = func(_ context.Context, port string) bool { return port == "9222" }
			}
			m := NewManager(cfg)
			t.Cleanup(func() { m.Close(context.Background()) })
			sess, _, err := m.EnsureSession(ctx, "local", "fallback", tc.req)
			if launched != tc.wantLaunch {
				t.Errorf("live browser launched = %v, want %v", launched, tc.wantLaunch)
			}
			if tc.wantError != "" {
				if code, _ := tools.ErrorCodeOf(err); sess != nil || code != tc.wantError {
					t.Fatalf("EnsureSession = (%v, %v), want error %v", sess, err, tc.wantError)
				}
			} else if err != nil || sess.Mode != tc.wantMode {
				t.Fatalf("EnsureSession = (%+v, %v), want mode %s", sess, err, tc.wantMode)
			}
		})
	}
}

func TestEnsureSessionThrottlesConcurrentLiveLaunchesByProfile(t *testing.T) {
	cfg := bridgeSessionTestConfig(t)
	var launches atomic.Int32
	cfg.hasBridgeExtension = func(_, _, _ string) bool { return true }
	cfg.launchLiveBrowser = func(context.Context, BrowserSpec, []string) error {
		launches.Add(1)
		return nil
	}
	cfg.liveLaunchWaitTimeout = 20 * time.Millisecond
	var elapsed atomic.Int64
	startTime := time.Now()
	cfg.now = func() time.Time { return startTime.Add(time.Duration(elapsed.Load())) }
	m := NewManager(cfg)
	t.Cleanup(func() { m.Close(context.Background()) })

	const count = 8
	start := make(chan struct{})
	results := make(chan error, count)
	for i := range count {
		go func() {
			<-start
			_, _, err := m.EnsureSession(context.Background(), "local", fmt.Sprintf("concurrent-%d", i), SessionRequest{})
			results <- err
		}()
	}
	close(start)
	for range count {
		if err := <-results; err != nil {
			t.Error(err)
		}
	}
	if got := launches.Load(); got != 1 {
		t.Fatalf("concurrent requests launched %d browsers, want 1", got)
	}
	if _, _, err := m.EnsureSession(context.Background(), "local", "rapid", SessionRequest{}); err != nil {
		t.Fatal(err)
	}
	if got := launches.Load(); got != 1 {
		t.Fatalf("rapid requests launched %d browsers, want 1", got)
	}
	if err := os.Mkdir(filepath.Join(cfg.UserDataDir, "Profile 1"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(cfg.UserDataDir, "Local State"), []byte(`{"profile":{"last_used":"Profile 1"}}`), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, _, err := m.EnsureSession(context.Background(), "local", "other-profile", SessionRequest{}); err != nil {
		t.Fatal(err)
	}
	if got := launches.Load(); got != 2 {
		t.Fatalf("new profile did not launch independently: got %d launches", got)
	}
	elapsed.Store(int64(liveLaunchCooldown))
	if _, _, err := m.EnsureSession(context.Background(), "local", "after-cooldown", SessionRequest{}); err != nil {
		t.Fatal(err)
	}
	if got := launches.Load(); got != 3 {
		t.Fatalf("cooldown did not expire: got %d launches", got)
	}
}

func TestEnsureSessionUpgradesMatchingStagedSession(t *testing.T) {
	for _, tc := range []struct {
		name, extBrowser string
		req              SessionRequest
		wantUpgrade      bool
	}{
		{name: "default request", extBrowser: BrowserEdge, wantUpgrade: true},
		{name: "auto request with Chrome bridge", extBrowser: BrowserChrome, req: SessionRequest{Browser: BrowserAuto}, wantUpgrade: true},
		{name: "explicit match", extBrowser: BrowserEdge, req: SessionRequest{Browser: " EDGE "}, wantUpgrade: true},
		{name: "explicit match before hello", req: SessionRequest{Browser: BrowserEdge}, wantUpgrade: true},
		{name: "other browser", extBrowser: BrowserChrome, req: SessionRequest{Browser: BrowserEdge}},
		{name: "explicit profile", extBrowser: BrowserEdge, req: SessionRequest{Profile: "Default"}},
		{name: "headless", extBrowser: BrowserEdge, req: SessionRequest{Headless: true}},
	} {
		t.Run(tc.name, func(t *testing.T) {
			cfg := bridgeSessionTestConfig(t)
			stops, closes, connections := 0, 0, 0
			cfg.launchBrowser = func(context.Context, BrowserSpec, string, bool, []string) (*launchedBrowser, error) {
				return &launchedBrowser{wsURL: "ws://staged", stop: func() { stops++ }}, nil
			}
			cfg.closeABSession = func(context.Context, string, string, []string) error { closes++; return nil }
			cfg.connectSession = func(_ context.Context, _, _ string, _ string, pinTab bool, _ []string) error {
				connections++
				if pinTab && (stops != 1 || closes != 1) {
					return errors.New("staged session still open during extension connection")
				}
				return nil
			}
			m := NewManager(cfg)
			t.Cleanup(func() { m.Close(context.Background()) })
			ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			staged, _, err := m.EnsureSession(ctx, "local", "upgrade", tc.req)
			if err != nil || staged.Mode != ModeStagedProfile || staged.Headed == tc.req.Headless {
				t.Fatalf("initial EnsureSession = (%+v, %v), want staged session", staged, err)
			}
			connectTestBridge(t, ctx, m.Relay(), tc.extBrowser)
			got, _, err := m.EnsureSession(ctx, "local", "upgrade", tc.req)
			if err != nil {
				t.Fatal(err)
			}
			if !tc.wantUpgrade {
				if got != staged || stops != 0 || closes != 0 || connections != 1 {
					t.Fatalf("staged session was replaced: session=%+v, stops=%d, closes=%d, connections=%d", got, stops, closes, connections)
				}
				return
			}
			wantBrowser := tc.extBrowser
			if wantBrowser == "" {
				wantBrowser = staged.Spec.Kind
			}
			if got.Mode != ModeExtension || got.Spec.Kind != wantBrowser || got.owned != nil || connections != 2 {
				t.Fatalf("staged session was not upgraded: session=%+v, connections=%d", got, connections)
			}
			for _, dir := range []string{staged.stagedDir, staged.ScreenshotDir} {
				if _, err := os.Stat(dir); !errors.Is(err, os.ErrNotExist) {
					t.Errorf("old session directory %s was not removed: %v", dir, err)
				}
			}
		})
	}
}

func TestRequireLiveDoesNotLaunchStagedProfile(t *testing.T) {
	home := t.TempDir()
	userData := filepath.Join(home, "Edge")
	if err := os.MkdirAll(filepath.Join(userData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"
	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: "/fake/agent-browser",
		UserDataDir:     userData,
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == "/fake/agent-browser" {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		launchBrowser: func(context.Context, BrowserSpec, string, bool, []string) (*launchedBrowser, error) {
			t.Fatal("live-only task attempted to launch a staged profile")
			return nil, nil
		},
	})
	t.Cleanup(func() { m.Close(context.Background()) })
	sess, _, err := m.EnsureSession(context.Background(), "local", "external", SessionRequest{Browser: BrowserEdge, RequireLive: true})
	if sess != nil || err == nil || !strings.Contains(err.Error(), "could not attach to running edge") {
		t.Fatalf("EnsureSession = (%v, %v), want live attachment failure", sess, err)
	}
}

func TestAttachedLiveCDPSessionReusesRunningBrowser(t *testing.T) {
	home := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	portFile := filepath.Join(edgeUserData, "DevToolsActivePort")
	if err := os.WriteFile(portFile, []byte("9222\n/devtools/browser/live-edge\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	var launched atomic.Int32
	var closedAB atomic.Int32
	var gotWSURL string
	var gotPinTab bool
	var gotCLIArgs []string

	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: "/fake/agent-browser",
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == "/fake/agent-browser" {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		probeCDP: func(_ context.Context, port string) bool { return port == "9222" },
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			launched.Add(1)
			return nil, errors.New("should not launch when CDP is live")
		},
		connectSession: func(_ context.Context, _, _, wsURL string, pinTab bool, _ []string) error {
			gotWSURL = wsURL
			gotPinTab = pinTab
			return nil
		},
		closeABSession: func(_ context.Context, _, _ string, _ []string) error {
			closedAB.Add(1)
			return nil
		},
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			gotCLIArgs = append([]string(nil), args...)
			return cliExecResult{Stdout: "https://example.com/"}, nil
		},
	})

	sess1, abBin, err := m.EnsureSession(context.Background(), "local", "conv-live-1", SessionRequest{RequireLive: true})
	if err != nil {
		t.Fatalf("EnsureSession conv-live-1: %v", err)
	}
	if sess1.Mode != ModeAttached {
		t.Fatalf("Mode = %q, want %q", sess1.Mode, ModeAttached)
	}
	if launched.Load() != 0 {
		t.Fatalf("launchBrowser called %d times, want 0", launched.Load())
	}
	if gotWSURL != "ws://127.0.0.1:9222/devtools/browser/live-edge" || !gotPinTab {
		t.Fatalf("connect got (%q, pinTab=%v)", gotWSURL, gotPinTab)
	}
	if !strings.HasPrefix(sess1.ABSession, "tuka-live-") {
		t.Fatalf("expected deterministic tuka-live-* session name, got %q", sess1.ABSession)
	}

	// Subsequent executeCLI calls must carry --cdp <wsURL> and --pin-tab so
	// agent-browser keeps the same launchHash and does not spawn headless Chrome.
	if _, err := m.executeCLI(context.Background(), sess1, abBin, SubagentCLIInput{
		Args: []string{"get", "url"},
	}, 1); err != nil {
		t.Fatalf("executeCLI: %v", err)
	}
	wantCLIArgs := []string{
		"--session", sess1.ABSession,
		"--cdp", "ws://127.0.0.1:9222/devtools/browser/live-edge",
		"--pin-tab",
		"get", "url",
	}
	if !slices.Equal(gotCLIArgs, wantCLIArgs) {
		t.Fatalf("CLI args = %v, want %v", gotCLIArgs, wantCLIArgs)
	}

	// A second conversation targeting the same live Edge must share the same
	// deterministic ABSession so only one approved WebSocket is kept open.
	sess2, _, err := m.EnsureSession(context.Background(), "local", "conv-live-2", SessionRequest{})
	if err != nil {
		t.Fatalf("EnsureSession conv-live-2: %v", err)
	}
	if sess2.ABSession != sess1.ABSession {
		t.Fatalf("second conversation ABSession = %q, want shared %q", sess2.ABSession, sess1.ABSession)
	}

	// If Edge restarts and rotates its DevToolsActivePort UUID path, health check
	// must detect the change and reconnect to the new WebSocket endpoint.
	if err := os.WriteFile(portFile, []byte("9222\n/devtools/browser/live-edge-restarted\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	sess1Rotated, _, err := m.EnsureSession(context.Background(), "local", "conv-live-1", SessionRequest{})
	if err != nil {
		t.Fatalf("EnsureSession after Edge restart: %v", err)
	}
	if gotWSURL != "ws://127.0.0.1:9222/devtools/browser/live-edge-restarted" {
		t.Fatalf("expected reconnect to rotated wsURL, got %q", gotWSURL)
	}
	if sess1Rotated.cdpURL != "ws://127.0.0.1:9222/devtools/browser/live-edge-restarted" {
		t.Fatalf("sess.cdpURL = %q, want rotated URL", sess1Rotated.cdpURL)
	}

	// Closing conversation sessions or shutting down the manager must NOT tear
	// down the shared live agent-browser daemon (preserving the approved WS).
	m.CloseSession("local", "conv-live-1")
	m.Close(context.Background())
	if closedAB.Load() != 0 {
		t.Fatalf("closeABSession called %d times for attached live browser, want 0", closedAB.Load())
	}
}

// TestRealAgentBrowserAttachedWebSocketOnlyReuse exercises the real
// agent-browser CLI against a local WebSocket-only mock CDP server (emulating
// Edge/Chrome M144+ where /json/version returns 404 and every new WebSocket
// connection prompts the user). It verifies that subsequent CLI commands, a
// second conversation, and a restarted Manager all reuse a single WebSocket
// connection without falling back to headless Chrome.
func TestRealAgentBrowserAttachedWebSocketOnlyReuse(t *testing.T) {
	probeMgr := NewManager(ManagerConfig{})
	abBin, err := probeMgr.ResolveAgentBrowserBin()
	probeMgr.Close(context.Background())
	if err != nil {
		t.Skipf("agent-browser not installed: %v", err)
	}

	ln, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatalf("listen: %v", err)
	}
	defer func() { _ = ln.Close() }()
	port := strconv.Itoa(ln.Addr().(*net.TCPAddr).Port)
	wsPath := "/devtools/browser/mock-edge-m144"

	var wsOpens atomic.Int32
	go serveMockWebSocketOnlyCDP(ln, &wsOpens)

	home := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(edgeUserData, "DevToolsActivePort"),
		[]byte(port+"\n"+wsPath+"\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	newMgr := func() *Manager {
		return NewManager(ManagerConfig{
			goos:            "darwin",
			AgentBrowserBin: abBin,
			homeDir:         func() (string, error) { return home, nil },
			statFile: func(path string) (os.FileInfo, error) {
				if path == edgeBin || path == abBin {
					return fakeFileInfo{name: filepath.Base(path)}, nil
				}
				return os.Stat(path)
			},
			launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
				return nil, errors.New("must not fall back to launching a browser")
			},
		})
	}

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()

	m1 := newMgr()
	sess1, bin1, err := m1.EnsureSession(ctx, "local", "conv-1", SessionRequest{})
	if err != nil {
		m1.Close(context.Background())
		t.Fatalf("m1 EnsureSession conv-1: %v", err)
	}
	defer func() {
		closeCtx, closeCancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer closeCancel()
		_ = defaultCloseABSession(closeCtx, bin1, sess1.ABSession, cleanBrowserEnv(os.Getenv))
	}()

	if sess1.Mode != ModeAttached {
		t.Fatalf("mode = %q, want %q", sess1.Mode, ModeAttached)
	}
	initialOpens := wsOpens.Load()
	if initialOpens < 1 {
		t.Fatalf("expected at least 1 WebSocket connection on initial connect, got %d", initialOpens)
	}

	out1, err := m1.executeCLI(ctx, sess1, bin1, SubagentCLIInput{Args: []string{"tab", "list"}}, 1)
	if err != nil || out1.ExitCode != 0 {
		t.Fatalf("conv-1 tab list failed: err=%v exit=%d stdout=%q stderr=%q", err, out1.ExitCode, out1.Stdout, out1.Stderr)
	}
	if !strings.Contains(out1.Stdout, "Real Edge Tab") {
		t.Fatalf("conv-1 tab list did not hit mock Edge (fell back to headless Chrome?): %q", out1.Stdout)
	}

	// Second conversation in the same Manager must reuse the exact same WebSocket.
	sess2, bin2, err := m1.EnsureSession(ctx, "local", "conv-2", SessionRequest{})
	if err != nil {
		t.Fatalf("m1 EnsureSession conv-2: %v", err)
	}
	out2, err := m1.executeCLI(ctx, sess2, bin2, SubagentCLIInput{Args: []string{"tab", "list"}}, 1)
	if err != nil || out2.ExitCode != 0 || !strings.Contains(out2.Stdout, "Real Edge Tab") {
		t.Fatalf("conv-2 tab list failed: err=%v exit=%d stdout=%q stderr=%q", err, out2.ExitCode, out2.Stdout, out2.Stderr)
	}

	// Simulate Tuka daemon restart: close m1 and create a brand-new Manager m2.
	m1.Close(context.Background())
	m2 := newMgr()
	defer m2.Close(context.Background())

	sess3, bin3, err := m2.EnsureSession(ctx, "local", "conv-3", SessionRequest{})
	if err != nil {
		t.Fatalf("m2 EnsureSession conv-3: %v", err)
	}
	out3, err := m2.executeCLI(ctx, sess3, bin3, SubagentCLIInput{Args: []string{"tab", "list"}}, 1)
	if err != nil || out3.ExitCode != 0 || !strings.Contains(out3.Stdout, "Real Edge Tab") {
		t.Fatalf("conv-3 after restart failed: err=%v exit=%d stdout=%q stderr=%q", err, out3.ExitCode, out3.Stdout, out3.Stderr)
	}

	if got := wsOpens.Load(); got != initialOpens {
		t.Fatalf("WebSocket connections opened = %d (initial=%d), want no extra connections across commands, conversations, and restart", got, initialOpens)
	}
}

func serveMockWebSocketOnlyCDP(ln net.Listener, wsOpens *atomic.Int32) {
	for {
		conn, err := ln.Accept()
		if err != nil {
			return
		}
		go handleMockCDPConn(conn, wsOpens)
	}
}

func handleMockCDPConn(conn net.Conn, wsOpens *atomic.Int32) {
	defer func() { _ = conn.Close() }()
	br := bufio.NewReader(conn)
	var lines []string
	for {
		line, err := br.ReadString('\n')
		if err != nil {
			return
		}
		trimmed := strings.TrimRight(line, "\r\n")
		if trimmed == "" {
			break
		}
		lines = append(lines, trimmed)
	}
	if len(lines) == 0 {
		return
	}
	var wsKey string
	var isUpgrade bool
	for _, l := range lines[1:] {
		lower := strings.ToLower(l)
		if strings.HasPrefix(lower, "upgrade:") && strings.Contains(lower, "websocket") {
			isUpgrade = true
		}
		if strings.HasPrefix(lower, "sec-websocket-key:") {
			wsKey = strings.TrimSpace(l[len("sec-websocket-key:"):])
		}
	}
	if !isUpgrade || wsKey == "" {
		_, _ = io.WriteString(conn, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
		return
	}
	h := sha1.Sum([]byte(wsKey + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"))
	accept := base64.StdEncoding.EncodeToString(h[:])
	_, _ = io.WriteString(conn,
		"HTTP/1.1 101 Switching Protocols\r\n"+
			"Upgrade: websocket\r\n"+
			"Connection: Upgrade\r\n"+
			"Sec-WebSocket-Accept: "+accept+"\r\n\r\n")
	wsOpens.Add(1)

	for {
		op, payload, err := readMockWSFrame(br)
		if err != nil || op == 8 {
			return
		}
		if op != 1 {
			continue
		}
		var req struct {
			ID     int            `json:"id"`
			Method string         `json:"method"`
			Params map[string]any `json:"params"`
		}
		if err := json.Unmarshal(payload, &req); err != nil {
			continue
		}
		var result any = map[string]any{}
		switch req.Method {
		case "Target.getTargets":
			result = map[string]any{
				"targetInfos": []map[string]any{{
					"targetId": "T1",
					"type":     "page",
					"title":    "Real Edge Tab",
					"url":      "https://example.com/",
				}},
			}
		case "Target.createTarget":
			result = map[string]any{"targetId": "T2"}
		case "Target.attachToTarget":
			tid, _ := req.Params["targetId"].(string)
			if tid == "" {
				tid = "T1"
			}
			result = map[string]any{"sessionId": "S-" + tid}
		case "Runtime.evaluate":
			result = map[string]any{"result": map[string]any{"type": "number", "value": 1}}
		}
		resp, _ := json.Marshal(map[string]any{"id": req.ID, "result": result})
		if err := writeMockWSText(conn, resp); err != nil {
			return
		}
	}
}

func readMockWSFrame(r *bufio.Reader) (byte, []byte, error) {
	var hdr [2]byte
	if _, err := io.ReadFull(r, hdr[:]); err != nil {
		return 0, nil, err
	}
	op := hdr[0] & 0x0f
	masked := (hdr[1] & 0x80) != 0
	length := uint64(hdr[1] & 0x7f)
	switch length {
	case 126:
		var ext [2]byte
		if _, err := io.ReadFull(r, ext[:]); err != nil {
			return 0, nil, err
		}
		length = uint64(binary.BigEndian.Uint16(ext[:]))
	case 127:
		var ext [8]byte
		if _, err := io.ReadFull(r, ext[:]); err != nil {
			return 0, nil, err
		}
		length = binary.BigEndian.Uint64(ext[:])
	}
	var mask [4]byte
	if masked {
		if _, err := io.ReadFull(r, mask[:]); err != nil {
			return 0, nil, err
		}
	}
	payload := make([]byte, length)
	if _, err := io.ReadFull(r, payload); err != nil {
		return 0, nil, err
	}
	if masked {
		for i := range payload {
			payload[i] ^= mask[i%4]
		}
	}
	return op, payload, nil
}

func writeMockWSText(w io.Writer, data []byte) error {
	header := []byte{0x81}
	switch {
	case len(data) < 126:
		header = append(header, byte(len(data)))
	case len(data) < 65536:
		header = append(header, 126, byte(len(data)>>8), byte(len(data)))
	default:
		return fmt.Errorf("frame too large: %d", len(data))
	}
	if _, err := w.Write(header); err != nil {
		return err
	}
	_, err := w.Write(data)
	return err
}

// TestLiveBrowserManagerSmoke verifies real Edge/Chrome user-profile staging,
// CDP launch, agent-browser execution, and cleanup on the local host.
// Run manually with: TUKA_BROWSER_LIVE_TEST=1 go test -v ./internal/browseragent -run TestLiveBrowserManagerSmoke
func TestLiveBrowserManagerSmoke(t *testing.T) {
	if os.Getenv("TUKA_BROWSER_LIVE_TEST") != "1" {
		t.Skip("set TUKA_BROWSER_LIVE_TEST=1 to run live browser smoke test")
	}
	m := NewManager(ManagerConfig{})
	defer m.Close(context.Background())

	ctx := context.Background()
	sess, abBin, err := m.EnsureSession(ctx, "smoke-user", "smoke-conv", SessionRequest{Headless: true})
	if err != nil {
		t.Fatalf("EnsureSession: %v", err)
	}
	t.Logf("live session: browser=%s profile=%s mode=%s abSession=%s",
		sess.Spec.Kind, sess.Spec.ProfileDir, sess.Mode, sess.ABSession)

	out, err := m.executeCLI(ctx, sess, abBin, SubagentCLIInput{
		Args: []string{"open", "https://example.com"},
	}, 1)
	if err != nil {
		t.Fatalf("open failed: %v", err)
	}
	if out.ExitCode != 0 {
		t.Fatalf("open exit=%d stdout=%q stderr=%q", out.ExitCode, out.Stdout, out.Stderr)
	}
	snap, err := m.executeCLI(ctx, sess, abBin, SubagentCLIInput{
		Args: []string{"snapshot", "-i"},
	}, 2)
	if err != nil || snap.ExitCode != 0 {
		t.Fatalf("snapshot failed: err=%v exit=%d stderr=%q", err, snap.ExitCode, snap.Stderr)
	}
	if !strings.Contains(snap.Stdout, "Learn more") && !strings.Contains(snap.Stdout, "More information") && !strings.Contains(snap.Stdout, "Example Domain") {
		t.Fatalf("unexpected snapshot output: %q", snap.Stdout)
	}
	titleOut, err := m.executeCLI(ctx, sess, abBin, SubagentCLIInput{
		Args: []string{"get", "title"},
	}, 3)
	if err != nil || titleOut.ExitCode != 0 {
		t.Fatalf("get title failed: err=%v exit=%d stderr=%q", err, titleOut.ExitCode, titleOut.Stderr)
	}
	if got := sanitizeSingleLine(titleOut.Stdout); got != "Example Domain" {
		t.Fatalf("title = %q, want Example Domain", got)
	}
	staged := sess.stagedDir
	m.CloseSession("smoke-user", "smoke-conv")
	if staged != "" {
		if _, err := os.Stat(staged); !errors.Is(err, os.ErrNotExist) {
			t.Fatalf("staged dir %q was not cleaned up: %v", staged, err)
		}
	}
}

type fakeFileInfo struct{ name string }

func (f fakeFileInfo) Name() string       { return f.name }
func (f fakeFileInfo) Size() int64        { return 1 }
func (f fakeFileInfo) Mode() os.FileMode  { return 0o755 }
func (f fakeFileInfo) ModTime() time.Time { return time.Time{} }
func (f fakeFileInfo) IsDir() bool        { return false }
func (f fakeFileInfo) Sys() any           { return nil }

type scriptedSubagentModel struct {
	calls int
}

func (*scriptedSubagentModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*scriptedSubagentModel) Name() string { return "scripted-browser-subagent" }

func (m *scriptedSubagentModel) GenerateContent(_ context.Context, _ *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.calls++
	call := m.calls
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		switch call {
		case 1:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "sub-1",
						Name: "agent_browser",
						Args: map[string]any{"args": []any{"open", "https://example.com"}},
					},
				}}},
			}, nil)
		case 2:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "sub-2",
						Name: "agent_browser",
						Args: map[string]any{"args": []any{"snapshot", "-i"}},
					},
				}}},
			}, nil)
		default:
			yield(&adkmodel.LLMResponse{
				Content:      genai.NewContentFromText("Page heading is Example Domain.", genai.RoleModel),
				TurnComplete: true,
			}, nil)
		}
	}
}

type scriptedParentModel struct {
	calls           int
	closeAfter      bool
	background      bool
	seenPromptTexts []string
}

func (*scriptedParentModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*scriptedParentModel) Name() string { return "scripted-parent" }

func (m *scriptedParentModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.calls++
	raw, _ := json.Marshal(req.Contents)
	m.seenPromptTexts = append(m.seenPromptTexts, string(raw))
	call := m.calls
	closeAfter := m.closeAfter
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		if call%2 == 1 {
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
					FunctionCall: &genai.FunctionCall{
						ID:   "parent-br-call",
						Name: ToolName,
						Args: map[string]any{
							"task":        "Open example.com and read the heading",
							"url":         "https://example.com",
							"close_after": closeAfter,
							"background":  m.background,
						},
					},
				}}},
			}, nil)
			return
		}
		yield(&adkmodel.LLMResponse{
			Content:      genai.NewContentFromText("Done summarizing example.com.", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

type loopingSubagentModel struct {
	calls           int
	finalizePrompts []string
}

func (*loopingSubagentModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (*loopingSubagentModel) Name() string { return "looping-subagent" }

func (m *loopingSubagentModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.calls++
	call := m.calls
	hasTools := req != nil && req.Config != nil && len(req.Config.Tools) > 0
	if !hasTools && req != nil {
		raw, _ := json.Marshal(req.Contents)
		m.finalizePrompts = append(m.finalizePrompts, string(raw))
	}
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		if !hasTools {
			yield(&adkmodel.LLMResponse{
				Content:      genai.NewContentFromText("已完成打开页面与快照，当前停留在 Example Domain，下一步请提交表单。", genai.RoleModel),
				TurnComplete: true,
			}, nil)
			return
		}
		yield(&adkmodel.LLMResponse{
			Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
				FunctionCall: &genai.FunctionCall{
					ID:   fmt.Sprintf("loop-%d", call),
					Name: "agent_browser",
					Args: map[string]any{"args": []any{"snapshot", "-i"}},
				},
			}}},
		}, nil)
	}
}

func TestSubagentLimitsAndProgressHandoff(t *testing.T) {
	for _, tc := range []struct {
		name, reason                           string
		maxCalls, steps, modelCalls, toolCalls int
	}{
		{"call limit", "max_llm_calls_exceeded", 2, 2, 3, 2},
		{"long run reaches call limit", "max_llm_calls_exceeded", 24, 24, 25, 24},
	} {
		t.Run(tc.name, func(t *testing.T) {
			home := t.TempDir()
			edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
			if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
				t.Fatal(err)
			}
			edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

			commands := 0
			m := NewManager(ManagerConfig{
				goos:            "darwin",
				AgentBrowserBin: "/fake/agent-browser",
				homeDir:         func() (string, error) { return home, nil },
				statFile: func(path string) (os.FileInfo, error) {
					if path == edgeBin || path == "/fake/agent-browser" {
						return fakeFileInfo{name: filepath.Base(path)}, nil
					}
					return os.Stat(path)
				},
				launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
					done := make(chan struct{})
					return &launchedBrowser{
						done:  done,
						wsURL: "ws://127.0.0.1:41235/devtools/browser/fake",
						stop:  func() { close(done) },
					}, nil
				},
				connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
				closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
				runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
					subArgs := args[4:]
					if subArgs[0] == "get" && len(subArgs) >= 2 {
						if subArgs[1] == "url" {
							return cliExecResult{Stdout: "https://example.com/form"}, nil
						}
						if subArgs[1] == "title" {
							return cliExecResult{Stdout: "Example Form"}, nil
						}
					}
					commands++
					return cliExecResult{Stdout: "ok"}, nil
				},
			})
			defer m.Close(context.Background())

			subModel := &loopingSubagentModel{}
			logDir := t.TempDir()
			databasePath := filepath.Join(t.TempDir(), "sessions.db")
			persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = persistent.Close() })
			parentSessions := persistent.Sessions
			browserTool, err := NewTool(ToolConfig{SessionService: parentSessions,
				Manager:     m,
				Model:       subModel,
				MaxLLMCalls: tc.maxCalls,
				RunLogDir:   logDir,
			})
			if err != nil {
				t.Fatalf("NewTool: %v", err)
			}

			parentModel := &scriptedParentModel{}
			parentAgent, err := llmagent.New(llmagent.Config{
				Name:  "parent",
				Model: parentModel,
				Tools: []adktool.Tool{browserTool},
			})
			if err != nil {
				t.Fatalf("parent llmagent: %v", err)
			}
			parentRunner, err := runner.New(runner.Config{
				AppName:           "tuka-test",
				Agent:             parentAgent,
				SessionService:    parentSessions,
				AutoCreateSession: true,
			})
			if err != nil {
				t.Fatalf("parent runner: %v", err)
			}

			for _, runErr := range parentRunner.Run(
				context.Background(),
				"alice",
				"conv-limit",
				genai.NewContentFromText("fill form", genai.RoleUser),
				agent.RunConfig{},
			) {
				if runErr != nil {
					t.Fatalf("parent run failed unexpectedly: %v", runErr)
				}
			}

			if len(subModel.finalizePrompts) != 1 {
				t.Fatalf("expected 1 finalize handoff call, got %d", len(subModel.finalizePrompts))
			}
			if len(parentModel.seenPromptTexts) < 2 {
				t.Fatalf("expected parent to receive handoff result, calls=%d", len(parentModel.seenPromptTexts))
			}
			secondPrompt := parentModel.seenPromptTexts[1]
			for _, want := range []string{`"partial":true`, `"stop_reason":"` + tc.reason + `"`, `https://example.com/form`, `Example Form`, `已完成打开页面与快照`} {
				if !strings.Contains(secondPrompt, want) {
					t.Fatalf("parent prompt missing %q:\n%s", want, secondPrompt)
				}
			}
			logs, _ := filepath.Glob(filepath.Join(logDir, "*", "*", "events.jsonl"))
			if len(logs) != 1 {
				t.Fatalf("expected persisted partial run: %v", logs)
			}
			events := readRunLog(t, logs[0])
			end := events[len(events)-1]
			if end.Type != "run_end" || end.Data["status"] != "partial" || end.Data["tool_calls"] != float64(tc.toolCalls) {
				t.Fatalf("missing partial termination record: %+v", end)
			}
			if end.Data["model_calls"] != float64(tc.modelCalls) { // Includes the tool-free handoff summary.
				t.Fatalf("counted a rejected call or lost summary invocation: %+v", end)
			}
			if commands != tc.steps {
				t.Fatalf("blocked tool executed: commands=%d want=%d", commands, tc.steps)
			}
		})
	}
}

func TestFormatStepRecordRedactsSensitiveValues(t *testing.T) {
	got := formatStepRecord(3, []string{"fill", "@e5", "super-secret-password"}, SubagentCLIOutput{}, nil)
	if strings.Contains(got, "super-secret-password") || !strings.Contains(got, "#3 fill @e5 <redacted> -> ok") {
		t.Fatalf("unexpected redacted record: %q", got)
	}
	gotEval := formatStepRecord(4, []string{"eval", "document.cookie"}, SubagentCLIOutput{}, nil)
	if strings.Contains(gotEval, "document.cookie") || !strings.Contains(gotEval, "#4 eval <script> -> ok") {
		t.Fatalf("unexpected eval record: %q", gotEval)
	}
}

type steeringSubagentModel struct {
	hasDeadline  bool
	maxOutput    int32
	calls        int
	seenContents []string
}

func (*steeringSubagentModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (m *steeringSubagentModel) Name() string { return "steering-subagent-model" }

func (m *steeringSubagentModel) GenerateContent(ctx context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		_, m.hasDeadline = ctx.Deadline()
		m.maxOutput = req.Config.MaxOutputTokens
		m.calls++
		var sb strings.Builder
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p != nil && p.Text != "" {
					sb.WriteString(p.Text)
					sb.WriteByte('\n')
				}
			}
		}
		m.seenContents = append(m.seenContents, sb.String())
		if m.calls == 1 {
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{{
						FunctionCall: &genai.FunctionCall{
							ID:   "cli-steer-1",
							Name: "agent_browser",
							Args: map[string]any{"args": []any{"snapshot", "-i"}},
						},
					}},
				},
				TurnComplete: true,
			}, nil)
			return
		}
		yield(&adkmodel.LLMResponse{
			Content:      genai.NewContentFromText("已按用户引导完成拖动。", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func TestBrowserSubagentReceivesMidRunSteering(t *testing.T) {
	home := t.TempDir()
	edgeBin := filepath.Join(home, "edge-bin")
	if err := os.WriteFile(edgeBin, []byte("#!/bin/sh\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	abBin := filepath.Join(home, "agent-browser")
	if err := os.WriteFile(abBin, []byte("#!/bin/sh\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	steer := hitl.NewSteerBroker()
	m := NewManager(ManagerConfig{
		DataDir: filepath.Join(home, "data"),
		goos:    "darwin",
		homeDir: func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge" {
				return os.Stat(edgeBin)
			}
			return os.Stat(path)
		},
		lookPath: func(file string) (string, error) {
			if file == "agent-browser" {
				return abBin, nil
			}
			return "", errors.New("not found")
		},
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			done := make(chan struct{})
			return &launchedBrowser{done: done, wsURL: "ws://127.0.0.1:41236/devtools/browser/fake", stop: func() { close(done) }}, nil
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			if len(args) > 4 && args[4] == "snapshot" {
				// Simulate the user steering while the subagent is mid-step.
				if _, err := steer.Enqueue("alice", "conv-steer", `你要拖动的是下面的并列三列":"，而不是胶囊本身`); err != nil {
					t.Errorf("steer enqueue: %v", err)
				}
			}
			return cliExecResult{Stdout: "ok"}, nil
		},
	})
	defer m.Close(context.Background())

	subModel := &steeringSubagentModel{}
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions
	browserTool, err := NewTool(ToolConfig{SessionService: parentSessions,
		Manager: m,
		Model:   subModel,
		Steer:   steer,
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &scriptedParentModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "parent",
		Model: parentModel,
		Tools: []adktool.Tool{browserTool},
	})
	if err != nil {
		t.Fatalf("parent llmagent: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka-test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("parent runner: %v", err)
	}

	for _, runErr := range parentRunner.Run(
		context.Background(),
		"alice",
		"conv-steer",
		genai.NewContentFromText("调整菜单顺序", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("parent run failed: %v", runErr)
		}
	}

	if subModel.hasDeadline || subModel.maxOutput != 0 {
		t.Fatalf("browser worker has a deadline or output limit: %v/%d", subModel.hasDeadline, subModel.maxOutput)
	}
	if subModel.calls != 2 {
		t.Fatalf("expected 2 subagent LLM calls, got %d", subModel.calls)
	}
	if !strings.Contains(subModel.seenContents[1], `你要拖动的是下面的并列三列":"，而不是胶囊本身`) {
		t.Fatalf("subagent step 2 did not receive steering guidance:\n%s", subModel.seenContents[1])
	}
}

func TestBrowserSubagentStopsImmediatelyOnCancel(t *testing.T) {
	home := t.TempDir()
	edgeBin := filepath.Join(home, "edge-bin")
	if err := os.WriteFile(edgeBin, []byte("#!/bin/sh\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	abBin := filepath.Join(home, "agent-browser")
	if err := os.WriteFile(abBin, []byte("#!/bin/sh\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	runCtx, cancel := context.WithCancel(context.Background())
	defer cancel()

	var cliCalls atomic.Int32
	m := NewManager(ManagerConfig{
		DataDir: filepath.Join(home, "data"),
		goos:    "darwin",
		homeDir: func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge" {
				return os.Stat(edgeBin)
			}
			return os.Stat(path)
		},
		lookPath: func(file string) (string, error) {
			if file == "agent-browser" {
				return abBin, nil
			}
			return "", errors.New("not found")
		},
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			done := make(chan struct{})
			return &launchedBrowser{done: done, wsURL: "ws://127.0.0.1:41237/devtools/browser/fake", stop: func() { close(done) }}, nil
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(ctx context.Context, _ string, _ []string, _ string, _ []string) (cliExecResult, error) {
			cliCalls.Add(1)
			cancel()
			<-ctx.Done()
			return cliExecResult{}, ctx.Err()
		},
	})
	defer m.Close(context.Background())

	subModel := &loopingSubagentModel{}
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions
	browserTool, err := NewTool(ToolConfig{SessionService: parentSessions,
		Manager:     m,
		Model:       subModel,
		MaxLLMCalls: 10,
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &scriptedParentModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "parent",
		Model: parentModel,
		Tools: []adktool.Tool{browserTool},
		BeforeModelCallbacks: []llmagent.BeforeModelCallback{
			func(ctx agent.Context, _ *adkmodel.LLMRequest) (*adkmodel.LLMResponse, error) {
				if ctx != nil && ctx.Err() != nil {
					return nil, ctx.Err()
				}
				return nil, nil
			},
		},
		OnToolErrorCallbacks: []llmagent.OnToolErrorCallback{tools.RecoverToolError},
	})
	if err != nil {
		t.Fatalf("parent llmagent: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka-test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("parent runner: %v", err)
	}

	var gotErr error
	for _, runErr := range parentRunner.Run(
		runCtx,
		"alice",
		"conv-cancel",
		genai.NewContentFromText("drag menu", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			gotErr = runErr
		}
	}
	if gotErr == nil {
		t.Fatal("expected cancelled run to return an error")
	}
	if cliCalls.Load() != 1 {
		t.Fatalf("expected exactly 1 CLI call before immediate stop, got %d", cliCalls.Load())
	}
	if subModel.calls != 1 {
		t.Fatalf("expected subagent to stop after 1 LLM call without retrying, got %d", subModel.calls)
	}
	if len(subModel.finalizePrompts) != 0 {
		t.Fatalf("cancelled subagent must not run finalize summary, got %d", len(subModel.finalizePrompts))
	}
	logs, _ := filepath.Glob(filepath.Join(home, "data", "browser-runs", "*", "*", "events.jsonl"))
	if len(logs) != 1 {
		t.Fatalf("cancelled run lost its journal: %v", logs)
	}
	events := readRunLog(t, logs[0])
	end := events[len(events)-1]
	if end.Type != "run_end" || end.Data["status"] != "cancelled" || end.Data["command_attempts"] != float64(1) {
		t.Fatalf("missing cancellation record: %+v", end)
	}
	if end.Data["output"].(map[string]any)["steps"] != float64(1) {
		t.Fatal("cancelled run lost completed browser step count")
	}
	var sawError bool
	for _, event := range events {
		if event.Type == "tool_error" {
			sawError = true
		}
	}
	if !sawError {
		t.Fatal("tool failure was lost during ADK error recovery")
	}

	if err := persistent.Close(); err != nil {
		t.Fatal(err)
	}
	reopened, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = reopened.Close() }()
	child, err := reopened.Sessions.Get(context.Background(), &session.GetRequest{AppName: SubagentName, UserID: "alice", SessionID: end.RunID})
	if err != nil {
		t.Fatal(err)
	}
	state, err := child.Session.State().Get("subagent_run")
	if err != nil {
		t.Fatal(err)
	}
	if state.(map[string]any)["status"] != "cancelled" {
		t.Fatalf("cancel state lost: %+v", state)
	}
	calls, results := map[string]bool{}, map[string]bool{}
	for ev := range child.Session.Events().All() {
		if ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p.FunctionCall != nil {
				calls[p.FunctionCall.ID] = true
			}
			if p.FunctionResponse != nil {
				results[p.FunctionResponse.ID] = true
			}
		}
	}
	if len(calls) == 0 {
		t.Fatal("cancelled child history missing")
	}
	for id := range calls {
		if !results[id] {
			t.Fatalf("cancelled call %s not closed", id)
		}
	}
	links, err := reopened.Catalog.SubagentSessions(t.Context(), "tuka-test", "alice", "conv-cancel")
	if err != nil || len(links) != 1 || links[0].SessionID != end.RunID {
		t.Fatalf("cancelled run has no durable parent link: %+v, %v", links, err)
	}
}

type visionCaptureSubagentModel struct {
	calls            int
	imagesPerCall    []int
	headersPerCall   []string
	lastShotPath     string
	requestTexts     []string
	repeatScreenshot bool
}

func (*visionCaptureSubagentModel) Capabilities() adkmodel.Capabilities {
	return adkmodel.Capabilities{}
}

func (m *visionCaptureSubagentModel) Name() string { return "vision-capture-sub" }

func (m *visionCaptureSubagentModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		m.calls++
		imgCount := 0
		var headers, texts []string
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p == nil {
					continue
				}
				texts = append(texts, p.Text)
				if p.InlineData != nil {
					imgCount++
				}
				if p.Text != "" && strings.Contains(p.Text, "Ephemeral") {
					headers = append(headers, p.Text)
				}
				if p.FunctionResponse != nil && p.FunctionResponse.Name == "agent_browser" {
					if sp, ok := p.FunctionResponse.Response["screenshot_path"].(string); ok && sp != "" {
						m.lastShotPath = sp
						texts = append(texts, sp)
					}
				}
			}
		}
		m.requestTexts = append(m.requestTexts, strings.Join(texts, "\n"))
		m.imagesPerCall = append(m.imagesPerCall, imgCount)
		m.headersPerCall = append(m.headersPerCall, strings.Join(headers, "\n"))

		switch m.calls {
		case 1:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall("agent_browser", map[string]any{
							"args": []any{"screenshot"},
						}),
					},
				},
				TurnComplete: true,
			}, nil)
		case 2:
			part := genai.NewPartFromFunctionCall("agent_browser", map[string]any{"args": []any{"screenshot"}})
			if !m.repeatScreenshot {
				part = genai.NewPartFromFunctionCall("crop_screenshot", map[string]any{
					"path": m.lastShotPath, "x": 200, "y": 300, "width": 300, "height": 150, "grid": true,
				})
			}
			yield(&adkmodel.LLMResponse{
				Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{part}},
				TurnComplete: true,
			}, nil)
		case 3:
			yield(&adkmodel.LLMResponse{
				Content: &genai.Content{
					Role: genai.RoleModel,
					Parts: []*genai.Part{
						genai.NewPartFromFunctionCall("agent_browser", map[string]any{
							"args": []any{"click", "@e1"},
						}),
					},
				},
				TurnComplete: true,
			}, nil)
		default:
			yield(&adkmodel.LLMResponse{
				Content:      genai.NewContentFromText("视觉确认完成并已点击。", genai.RoleModel),
				TurnComplete: true,
			}, nil)
		}
	}
}

type browserVisionSummarizer struct{}

func (browserVisionSummarizer) SummarizeEvents(_ context.Context, _ []*session.Event) (compaction.SummarizeResult, error) {
	return compaction.SummarizeResult{
		Content: genai.NewContentFromText("browser compacted handoff", genai.RoleModel),
		Usage:   &genai.GenerateContentResponseUsageMetadata{PromptTokenCount: 20, CandidatesTokenCount: 5, TotalTokenCount: 25},
	}, nil
}

func TestSubagentEphemeralVisionAndCropWorkflow(t *testing.T) {
	testSubagentEphemeralVisionWorkflow(t, 10, false)
}

func TestBrowserSubagentCompactionPreservesEphemeralVision(t *testing.T) {
	for _, tc := range []struct {
		name  string
		limit int
	}{{"completed", 10}, {"interrupted", 3}} {
		t.Run(tc.name, func(t *testing.T) {
			testSubagentEphemeralVisionWorkflow(t, tc.limit, true)
		})
	}
}

func testSubagentEphemeralVisionWorkflow(t *testing.T, limit int, compact bool) {
	home := t.TempDir()
	edgeBin := filepath.Join(home, "edge")
	abBin := filepath.Join(home, "agent-browser")
	if err := os.WriteFile(edgeBin, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(abBin, []byte("#!/bin/sh\n"), 0o755); err != nil {
		t.Fatal(err)
	}

	writeDummyPNG := func(p string, w, h int) error {
		img := image.NewRGBA(image.Rect(0, 0, w, h))
		img.SetRGBA(10, 10, color.RGBA{R: 255, G: 0, B: 0, A: 255})
		var buf bytes.Buffer
		if err := png.Encode(&buf, img); err != nil {
			return err
		}
		return os.WriteFile(p, buf.Bytes(), 0o600)
	}

	m := NewManager(ManagerConfig{
		goos:    "darwin",
		homeDir: func() (string, error) { return home, nil },
		lookPath: func(file string) (string, error) {
			if file == "agent-browser" {
				return abBin, nil
			}
			return "", errors.New("not found")
		},
		ExecutablePath: edgeBin,
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			done := make(chan struct{})
			return &launchedBrowser{done: done, wsURL: "ws://127.0.0.1:41239/devtools/browser/fake", stop: func() { close(done) }}, nil
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			for i, a := range args {
				switch a {
				case "screenshot":
					shotPath := args[len(args)-1]
					if err := writeDummyPNG(shotPath, 2000, 1000); err != nil {
						return cliExecResult{}, err
					}
					return cliExecResult{Stdout: shotPath}, nil
				case "eval":
					return cliExecResult{Stdout: "--- AGENT_BROWSER_PAGE_CONTENT nonce=test123 ---\n\"{\\\"w\\\":1000,\\\"h\\\":500,\\\"dpr\\\":2,\\\"scrollX\\\":0,\\\"scrollY\\\":40,\\\"url\\\":\\\"https://example.com/bot\\\",\\\"title\\\":\\\"Bot Config\\\"}\"\n--- END_AGENT_BROWSER_PAGE_CONTENT nonce=test123 ---"}, nil
				case "click":
					return cliExecResult{Stdout: "clicked"}, nil
				case "get":
					if i+1 < len(args) && args[i+1] == "url" {
						return cliExecResult{Stdout: "https://example.com/bot"}, nil
					}
					return cliExecResult{Stdout: "Bot Config"}, nil
				}
			}
			return cliExecResult{Stdout: "ok"}, nil
		},
	})
	defer m.Close(context.Background())

	subModel := &visionCaptureSubagentModel{repeatScreenshot: compact}
	logDir := t.TempDir()
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })
	parentSessions := persistent.Sessions
	steer := hitl.NewSteerBroker()
	var compactions []subagentrun.CompactionSummary
	const steering = "Use the cropped screenshot to confirm the label."
	var compactCfg *compaction.Config
	if compact {
		compactCfg = &compaction.Config{TokenThreshold: 100, Summarizer: browserVisionSummarizer{}}
	}
	browserTool, err := NewTool(ToolConfig{SessionService: parentSessions,
		Manager:     m,
		Model:       subModel,
		MaxLLMCalls: limit,
		Steer:       steer,
		Compaction:  compactCfg,
		EstimateBudget: func(_ context.Context, req *adkmodel.LLMRequest) (int, error) {
			if subModel.calls == 2 {
				oldScreenshot := false
				for _, content := range req.Contents {
					for _, part := range content.Parts {
						if strings.Contains(part.Text, "browser compacted handoff") {
							return 24, nil
						}
						if part.FunctionResponse != nil && part.FunctionResponse.Name == "agent_browser" {
							oldScreenshot = true
						}
					}
				}
				if oldScreenshot {
					return 128, nil
				}
			}
			return 24, nil
		},
		OnScreenshot: func(_, _, _, _ string, step int, _, _ string) {
			if compact && step == 2 {
				if _, err := steer.Enqueue("alice", "conv-vision", steering); err != nil {
					t.Errorf("enqueue steering: %v", err)
				}
			}
		},
		OnCompaction: func(_, sid, invocation, call string, summary subagentrun.CompactionSummary) {
			if sid != "conv-vision" || invocation == "" || call != "parent-br-call" {
				t.Errorf("unexpected callback identity: %s %s %s", sid, invocation, call)
			}
			compactions = append(compactions, summary)
		},
		RunLogDir: logDir,
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &scriptedParentModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "parent",
		Model: parentModel,
		Tools: []adktool.Tool{browserTool},
	})
	if err != nil {
		t.Fatalf("parent llmagent: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka-test",
		Agent:             parentAgent,
		SessionService:    parentSessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("parent runner: %v", err)
	}

	var toolOutput BrowserAgentOutput
	for ev, runErr := range parentRunner.Run(
		context.Background(),
		"alice",
		"conv-vision",
		genai.NewContentFromText("inspect drag handle", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("parentRunner.Run: %v", runErr)
		}
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == ToolName {
				raw, _ := json.Marshal(p.FunctionResponse.Response)
				_ = json.Unmarshal(raw, &toolOutput)
			}
		}
	}

	// Each screenshot or crop appears only in the next model request.
	wantImages := []int{0, 1, 1, 0}
	if !slices.Equal(subModel.imagesPerCall, wantImages) {
		t.Fatalf("imagesPerCall = %v, want %v", subModel.imagesPerCall, wantImages)
	}
	if !strings.Contains(subModel.headersPerCall[1], "viewport (CSS viewport px): 1000x500") {
		t.Fatalf("call 2 missing CSS viewport metadata: %q", subModel.headersPerCall[1])
	}
	if !compact && !strings.Contains(subModel.headersPerCall[2], "crop (CSS viewport px): x=200, y=300, width=300, height=150") {
		t.Fatalf("call 3 missing CSS crop metadata: %q", subModel.headersPerCall[2])
	}
	if len(toolOutput.Screenshots) != 2 {
		t.Fatalf("expected 2 recorded screenshots, got %v", toolOutput.Screenshots)
	}
	if len(toolOutput.ScreenshotDetails) != 2 {
		t.Fatalf("expected 2 screenshot_details records, got %+v", toolOutput.ScreenshotDetails)
	}
	if toolOutput.ScreenshotDetails[0].URL != "https://example.com/bot" ||
		toolOutput.ScreenshotDetails[0].Title != "Bot Config" ||
		toolOutput.ScreenshotDetails[0].Kind != "viewport" ||
		toolOutput.ScreenshotDetails[0].Step != 1 {
		t.Fatalf("unexpected screenshot_details[0]: %+v", toolOutput.ScreenshotDetails[0])
	}
	if !compact && toolOutput.ScreenshotDetails[1].Kind != "crop" {
		t.Fatalf("unexpected screenshot_details[1]: %+v", toolOutput.ScreenshotDetails[1])
	}
	if toolOutput.RunID == "" || toolOutput.TracePath == "" || toolOutput.TraceError != "" {
		t.Fatalf("missing durable run identity: %+v", toolOutput)
	}
	events := readRunLog(t, toolOutput.TracePath)
	if compact {
		if len(compactions) != 2 || compactions[0].Status != contracts.CompactionStatusCompacting ||
			compactions[1].Status != contracts.CompactionStatusCompleted || toolOutput.Compaction == nil ||
			*toolOutput.Compaction != compactions[1] || toolOutput.Compaction.Count != 1 ||
			toolOutput.Compaction.BudgetBefore != 128 || toolOutput.Compaction.BudgetAfter != 24 {
			t.Fatalf("compaction output=%+v callbacks=%+v", toolOutput.Compaction, compactions)
		}
		if toolOutput.Usage == nil || toolOutput.Usage.TotalTokens != 25 {
			t.Fatalf("summary usage missing from tool output: %+v", toolOutput.Usage)
		}
		if !strings.Contains(subModel.requestTexts[2], "browser compacted handoff") || !strings.Contains(subModel.requestTexts[2], steering) {
			t.Fatal("post-compaction model request lost the summary or user steering")
		}
	}
	var starts, ends int
	var toolNames []string
	for _, event := range events {
		switch event.Type {
		case "compaction_start":
			starts++
		case "compaction_end":
			ends++
			if event.Data["event_id"] == "" || event.Data["budget_after_tokens"] != float64(24) {
				t.Fatalf("missing compaction metrics: %+v", event)
			}
		}
		if event.Type == "tool_end" {
			toolNames = append(toolNames, event.Data["tool"].(string))
			if event.Data["duration_ms"] == nil {
				t.Fatalf("missing tool duration: %+v", event)
			}
		}
	}
	secondTool := "crop_screenshot"
	if compact {
		secondTool = "agent_browser"
	}
	if !slices.Equal(toolNames, []string{"agent_browser", secondTool, "agent_browser"}) {
		t.Fatalf("missing auxiliary tool in journal: %v", toolNames)
	}
	if compact && (starts != 1 || ends != 1) {
		t.Fatalf("expected one start/end pair, got %d/%d", starts, ends)
	}
	end := events[len(events)-1]
	if limit == 3 {
		if !toolOutput.Partial || toolOutput.StopReason != "max_llm_calls_exceeded" ||
			!strings.Contains(toolOutput.Summary, "视觉确认完成并已点击") ||
			!strings.Contains(subModel.requestTexts[3], "browser compacted handoff") ||
			strings.Contains(subModel.requestTexts[3], toolOutput.Screenshots[0]) {
			t.Fatalf("interrupted finalization did not use the persisted summary: %+v", toolOutput)
		}
		return
	}
	wantCommands := float64(5)
	if compact {
		wantCommands = 7
	}
	if end.Type != "run_end" || end.Data["status"] != "completed" || end.Data["model_calls"] != float64(4) || end.Data["command_attempts"] != wantCommands {
		t.Fatalf("unexpected run metrics: %+v", end)
	}
	if compact {
		return
	}
	firstOutput := toolOutput
	originals := make(map[string][]byte)
	for _, path := range firstOutput.Screenshots {
		originals[path], err = os.ReadFile(path)
		if err != nil {
			t.Fatal(err)
		}
	}
	// Reuse the same browser; both screenshot and crop counters restart. Closing
	// the browser must not delete either invocation's evidence.
	subModel.calls = 0
	parentModel.closeAfter = true
	for ev, runErr := range parentRunner.Run(context.Background(), "alice", "conv-vision", genai.NewContentFromText("repeat and close", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatal(runErr)
		}
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, part := range ev.Content.Parts {
			if part.FunctionResponse != nil && part.FunctionResponse.Name == ToolName {
				raw, _ := json.Marshal(part.FunctionResponse.Response)
				_ = json.Unmarshal(raw, &toolOutput)
			}
		}
	}
	if firstOutput.RunID == toolOutput.RunID || firstOutput.TracePath == toolOutput.TracePath || !toolOutput.Closed {
		t.Fatalf("follow-up did not isolate artifacts and close: %+v", toolOutput)
	}
	for _, path := range toolOutput.Screenshots {
		if _, exists := originals[path]; exists {
			t.Fatalf("reused screenshot/crop path: %s", path)
		}
		if _, err := os.Stat(path); err != nil {
			t.Fatalf("new screenshot deleted by close: %v", err)
		}
	}
	for path, before := range originals {
		after, err := os.ReadFile(path)
		if err != nil || !bytes.Equal(before, after) {
			t.Fatalf("historical screenshot changed: %s: %v", path, err)
		}
	}
	readRunLog(t, firstOutput.TracePath)
	readRunLog(t, toolOutput.TracePath)
}

func TestParseViewportMetaStripsContentBoundaries(t *testing.T) {
	t.Parallel()
	raw := "--- AGENT_BROWSER_PAGE_CONTENT nonce=abc123 ---\r\n" +
		`"{\"w\":920,\"h\":918,\"dpr\":2,\"scrollX\":0,\"scrollY\":360,\"url\":\"https://open.larkoffice.com/app/cli_123/bot\",\"title\":\"机器人\"}"` +
		"\r\n--- END_AGENT_BROWSER_PAGE_CONTENT nonce=abc123 ---\r\n"
	probed := parseProbedPageSnapshot(raw, true)
	if probed == nil || probed.Viewport == nil {
		t.Fatalf("expected non-nil probed viewport from boundary-wrapped stdout")
	}
	if probed.Viewport.Width != 920 || probed.Viewport.Height != 918 || probed.Viewport.DevicePixelRatio != 2 || !probed.Viewport.CoordinateMapped {
		t.Fatalf("unexpected viewport: %+v", probed.Viewport)
	}
	if probed.URL != "https://open.larkoffice.com/app/cli_123/bot" || probed.Title != "机器人" {
		t.Fatalf("unexpected page meta: url=%q title=%q", probed.URL, probed.Title)
	}
}

func TestLooksLikeScreenshotFilePathDistinguishesSelectorsAndPaths(t *testing.T) {
	t.Parallel()
	selectors := []string{
		`.min-h-\[504px\]`,
		`.w-1/2`,
		`div.min-h-\[504px\]`,
		`a[href="/app/bot"]`,
		`#main-panel`,
		`@e12`,
		`.preview`,
		`section > div`,
	}
	for _, sel := range selectors {
		if looksLikeScreenshotFilePath(sel) {
			t.Errorf("looksLikeScreenshotFilePath(%q) = true, want false (CSS selector)", sel)
		}
		norm, shotPath := normalizeScreenshotArgs([]string{"screenshot", sel}, "/tmp/shots", 42)
		if shotPath != filepath.Join("/tmp/shots", "shot-42.png") {
			t.Errorf("normalizeScreenshotArgs selector %q: shotPath = %q, want shot-42.png (args=%v)", sel, shotPath, norm)
		}
		if len(norm) != 3 || norm[1] != sel {
			t.Errorf("normalizeScreenshotArgs selector %q corrupted args: %v", sel, norm)
		}
	}

	paths := []string{
		"shot.png",
		"out.JPG",
		"/tmp/page.png",
		"/tmp/custom-shot",
		"./shot",
		"../shot",
		"~/Desktop/shot",
		`C:\Users\alice\shot.png`,
		`C:\Users\alice\shot`,
		`.\shot`,
		`..\shot`,
		"shots/page1",
	}
	for _, p := range paths {
		if !looksLikeScreenshotFilePath(p) {
			t.Errorf("looksLikeScreenshotFilePath(%q) = false, want true (file path)", p)
		}
	}
}

func TestBrowserSubagentStepRecordsAttachScreenshotPaths(t *testing.T) {
	home := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: "/fake/agent-browser",
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == "/fake/agent-browser" {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		launchBrowser: func(_ context.Context, _ BrowserSpec, _ string, _ bool, _ []string) (*launchedBrowser, error) {
			done := make(chan struct{})
			return &launchedBrowser{done: done, wsURL: "ws://127.0.0.1:41239/devtools/browser/fake", stop: func() { close(done) }}, nil
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			subArgs := args[4:]
			switch subArgs[0] {
			case "open":
				return cliExecResult{Stdout: "✓ Example"}, nil
			case "snapshot":
				return cliExecResult{Stdout: "@e1 [button] Submit"}, nil
			case "screenshot":
				target := subArgs[len(subArgs)-1]
				if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
					return cliExecResult{ExitCode: 1}, err
				}
				img := image.NewRGBA(image.Rect(0, 0, 16, 12))
				img.Set(0, 0, color.RGBA{R: 20, G: 120, B: 220, A: 255})
				var buf bytes.Buffer
				if err := png.Encode(&buf, img); err != nil {
					return cliExecResult{ExitCode: 1}, err
				}
				if err := os.WriteFile(target, buf.Bytes(), 0o600); err != nil {
					return cliExecResult{ExitCode: 1}, err
				}
				return cliExecResult{Stdout: "ok"}, nil
			case "get":
				if len(subArgs) >= 2 && subArgs[1] == "url" {
					return cliExecResult{Stdout: "https://example.com/"}, nil
				}
				if len(subArgs) >= 2 && subArgs[1] == "title" {
					return cliExecResult{Stdout: "Example"}, nil
				}
			}
			return cliExecResult{Stdout: "ok"}, nil
		},
	})
	defer m.Close(context.Background())

	var subCalls int
	subModel := &dynamicBrowserTestModel{
		onCall: func(_ *adkmodel.LLMRequest) *adkmodel.LLMResponse {
			subCalls++
			switch subCalls {
			case 1:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("agent_browser", map[string]any{"args": []any{"snapshot", "-i"}}),
				}}}
			case 2:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("agent_browser", map[string]any{"args": []any{"screenshot"}}),
				}}}
			default:
				return &adkmodel.LLMResponse{Content: genai.NewContentFromText("已完成截屏检查。", genai.RoleModel)}
			}
		},
	}

	type shotEvt struct {
		step   int
		action string
		path   string
	}
	var shotEvts []shotEvt
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	browserTool, err := NewTool(ToolConfig{
		SessionService: persistent.Sessions,
		ControlRuns:    controlrun.New(),
		Manager:        m,
		Model:          subModel,
		RunLogDir:      t.TempDir(),
		OnScreenshot: func(_, _, _, _ string, step int, action, screenshotPath string) {
			shotEvts = append(shotEvts, shotEvt{step: step, action: action, path: screenshotPath})
		},
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentModel := &scriptedParentModel{}
	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "tuka_main_screenshot_step_test",
		Model: parentModel,
		Tools: []adktool.Tool{browserTool},
	})
	if err != nil {
		t.Fatalf("llmagent.New: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka_test",
		Agent:             parentAgent,
		SessionService:    persistent.Sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	var out BrowserAgentOutput
	for ev, runErr := range parentRunner.Run(
		context.Background(),
		"local",
		"conv-screenshot-step",
		genai.NewContentFromText("检查页面截屏", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("parent run: %v", runErr)
		}
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == ToolName {
				raw, _ := json.Marshal(p.FunctionResponse.Response)
				if err := json.Unmarshal(raw, &out); err != nil {
					t.Fatalf("unmarshal browser_agent output: %v", err)
				}
			}
		}
	}

	if len(shotEvts) != 1 || shotEvts[0].step != 2 || shotEvts[0].action != "screenshot" || !strings.HasSuffix(shotEvts[0].path, "shot-2.png") {
		t.Fatalf("unexpected OnScreenshot events: %+v", shotEvts)
	}
	if len(out.StepRecords) != 2 {
		t.Fatalf("expected 2 step_records, got %+v", out.StepRecords)
	}
	if out.StepRecords[0].Action != "snapshot" || out.StepRecords[0].ScreenshotPath != "" {
		t.Fatalf("snapshot step must not capture or attach screenshot: %+v", out.StepRecords[0])
	}
	if out.StepRecords[1].Action != "screenshot" || out.StepRecords[1].ScreenshotPath != shotEvts[0].path {
		t.Fatalf("unexpected screenshot step record: %+v", out.StepRecords[1])
	}
}

func TestBrowserSubagentSummaryPreservesActionAndPushesRelayNote(t *testing.T) {
	home := t.TempDir()
	edgeUserData := filepath.Join(home, "Library", "Application Support", "Microsoft Edge")
	if err := os.MkdirAll(filepath.Join(edgeUserData, "Default"), 0o700); err != nil {
		t.Fatal(err)
	}
	edgeBin := "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"

	m := NewManager(ManagerConfig{
		goos:            "darwin",
		AgentBrowserBin: "/fake/agent-browser",
		EnableRelay:     true,
		RelayAddr:       "127.0.0.1:0",
		DataDir:         t.TempDir(),
		homeDir:         func() (string, error) { return home, nil },
		statFile: func(path string) (os.FileInfo, error) {
			if path == edgeBin || path == "/fake/agent-browser" {
				return fakeFileInfo{name: filepath.Base(path)}, nil
			}
			return os.Stat(path)
		},
		connectSession: func(_ context.Context, _, _, _ string, _ bool, _ []string) error { return nil },
		closeABSession: func(_ context.Context, _, _ string, _ []string) error { return nil },
		runCLICommandFn: func(_ context.Context, _ string, args []string, _ string, _ []string) (cliExecResult, error) {
			subArgs := args[4:]
			switch subArgs[0] {
			case "snapshot":
				return cliExecResult{Stdout: "@e61 [button] 高写版"}, nil
			case "screenshot":
				target := subArgs[len(subArgs)-1]
				if err := os.MkdirAll(filepath.Dir(target), 0o700); err != nil {
					return cliExecResult{ExitCode: 1}, err
				}
				img := image.NewRGBA(image.Rect(0, 0, 16, 12))
				img.Set(0, 0, color.RGBA{R: 20, G: 120, B: 220, A: 255})
				var buf bytes.Buffer
				if err := png.Encode(&buf, img); err != nil {
					return cliExecResult{ExitCode: 1}, err
				}
				if err := os.WriteFile(target, buf.Bytes(), 0o600); err != nil {
					return cliExecResult{ExitCode: 1}, err
				}
				return cliExecResult{Stdout: "ok"}, nil
			case "get":
				if len(subArgs) >= 2 && subArgs[1] == "url" {
					return cliExecResult{Stdout: "https://console.volcengine.com/kafka"}, nil
				}
				if len(subArgs) >= 2 && subArgs[1] == "title" {
					return cliExecResult{Stdout: "火山消息队列"}, nil
				}
			}
			return cliExecResult{Stdout: "ok"}, nil
		},
	})
	defer m.Close(context.Background())

	relay := m.Relay()
	if relay == nil {
		t.Fatal("expected relay to start")
	}
	dialer := websocket.Dialer{HandshakeTimeout: 3 * time.Second}
	extWS, _, err := dialer.Dial("ws://"+relay.Addr()+"/extension?token="+relay.Token(), http.Header{
		"Origin": {"chrome-extension://ext-subagent-summary-test"},
	})
	if err != nil {
		t.Fatalf("dial /extension: %v", err)
	}
	defer func() { _ = extWS.Close() }()

	notesCh := make(chan string, 8)
	helloDone := make(chan struct{}, 1)
	go func() {
		for {
			_, data, readErr := extWS.ReadMessage()
			if readErr != nil {
				return
			}
			var msg struct {
				Type string `json:"type"`
				ID   string `json:"id"`
				Text string `json:"text"`
			}
			if json.Unmarshal(data, &msg) != nil {
				continue
			}
			switch msg.Type {
			case "ping":
				_ = extWS.WriteJSON(map[string]any{"type": "pong", "id": msg.ID})
			case "control_lease":
				_ = extWS.WriteJSON(map[string]any{"type": "control_result", "id": msg.ID})
			case "takeover_state":
				select {
				case helloDone <- struct{}{}:
				default:
				}
			case "action_note":
				notesCh <- msg.Text
			}
		}
	}()
	if err := extWS.WriteJSON(map[string]any{
		"type":         "hello",
		"browser":      "edge",
		"version":      "0.4.0",
		"capabilities": []string{"server_ping", "takeover_state", "control_leases", "action_note"},
	}); err != nil {
		t.Fatalf("write hello: %v", err)
	}
	select {
	case <-helloDone:
	case <-time.After(2 * time.Second):
		t.Fatal("timed out waiting for extension hello sync")
	}

	var subCalls int
	subModel := &dynamicBrowserTestModel{
		onCall: func(_ *adkmodel.LLMRequest) *adkmodel.LLMResponse {
			subCalls++
			switch subCalls {
			case 1:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("agent_browser", map[string]any{
						"args":    []any{"snapshot", "-i"},
						"summary": "读取页面控件结构",
					}),
				}}}
			case 2:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("agent_browser", map[string]any{
						"args":    []any{"fill", "@e8", "1000"},
						"summary": "输入集群存储容量",
					}),
				}}}
			case 3:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("agent_browser", map[string]any{
						"args":    []any{"fill", "@e9", "TopSecretPwd!"},
						"summary": "输入密码 TopSecretPwd!",
					}),
				}}}
			case 4:
				return &adkmodel.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
					genai.NewPartFromFunctionCall("agent_browser", map[string]any{
						"args":    []any{"screenshot"},
						"summary": "截屏确认高写版配置",
					}),
				}}}
			default:
				return &adkmodel.LLMResponse{Content: genai.NewContentFromText("已完成配置截屏。", genai.RoleModel)}
			}
		},
	}

	var progressActions []string
	var shotActions []string
	databasePath := filepath.Join(t.TempDir(), "sessions.db")
	persistent, err := tukaruntime.NewPersistentServices(context.Background(), databasePath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = persistent.Close() })

	browserTool, err := NewTool(ToolConfig{
		SessionService: persistent.Sessions,
		ControlRuns:    controlrun.New(),
		Manager:        m,
		Model:          subModel,
		RunLogDir:      t.TempDir(),
		OnProgress: func(_, _, _, _ string, _ int, action string) {
			progressActions = append(progressActions, action)
		},
		OnScreenshot: func(_, _, _, _ string, _ int, action, _ string) {
			shotActions = append(shotActions, action)
		},
	})
	if err != nil {
		t.Fatalf("NewTool: %v", err)
	}

	parentAgent, err := llmagent.New(llmagent.Config{
		Name:  "tuka_main_summary_compat_test",
		Model: &scriptedParentModel{},
		Tools: []adktool.Tool{browserTool},
	})
	if err != nil {
		t.Fatalf("llmagent.New: %v", err)
	}
	parentRunner, err := runner.New(runner.Config{
		AppName:           "tuka_test",
		Agent:             parentAgent,
		SessionService:    persistent.Sessions,
		AutoCreateSession: true,
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	var out BrowserAgentOutput
	for ev, runErr := range parentRunner.Run(
		context.Background(),
		"local",
		"conv-summary-compat",
		genai.NewContentFromText("检查高写版配置并截屏", genai.RoleUser),
		agent.RunConfig{},
	) {
		if runErr != nil {
			t.Fatalf("parent run: %v", runErr)
		}
		if ev == nil || ev.Content == nil {
			continue
		}
		for _, p := range ev.Content.Parts {
			if p != nil && p.FunctionResponse != nil && p.FunctionResponse.Name == ToolName {
				raw, _ := json.Marshal(p.FunctionResponse.Response)
				if err := json.Unmarshal(raw, &out); err != nil {
					t.Fatalf("unmarshal browser_agent output: %v", err)
				}
			}
		}
	}

	wantActions := []string{"snapshot", "fill", "fill", "screenshot"}
	if !slices.Equal(progressActions, wantActions) {
		t.Fatalf("OnProgress actions = %v, want %v", progressActions, wantActions)
	}
	if !slices.Equal(shotActions, []string{"screenshot"}) {
		t.Fatalf("OnScreenshot actions = %v, want [screenshot]", shotActions)
	}
	var stepActions []string
	for _, step := range out.StepRecords {
		stepActions = append(stepActions, step.Action)
	}
	if !slices.Equal(stepActions, wantActions) {
		t.Fatalf("StepRecords actions = %v, want %v", stepActions, wantActions)
	}

	wantNotes := []string{"读取页面控件结构", "输入集群存储容量", "输入 @e9", "截屏确认高写版配置"}
	var receivedNotes []string
	for len(receivedNotes) < len(wantNotes) {
		select {
		case note := <-notesCh:
			receivedNotes = append(receivedNotes, note)
		case <-time.After(2 * time.Second):
			t.Fatalf("timed out waiting for action_note pushes; got %v", receivedNotes)
		}
	}
	if !slices.Equal(receivedNotes, wantNotes) {
		t.Fatalf("received action_notes = %v, want %v", receivedNotes, wantNotes)
	}
}

type dynamicBrowserTestModel struct {
	onCall func(req *adkmodel.LLMRequest) *adkmodel.LLMResponse
}

func (*dynamicBrowserTestModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (m *dynamicBrowserTestModel) Name() string { return "dynamic-browser-test" }

func (m *dynamicBrowserTestModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		resp := m.onCall(req)
		resp.TurnComplete = true
		yield(resp, nil)
	}
}

func TestResolveAgentBrowserBinPrefersBundledNextToExecutable(t *testing.T) {
	t.Run("windows sibling binary", func(t *testing.T) {
		bundleDir := t.TempDir()
		bundled := filepath.Join(bundleDir, "agent-browser.exe")
		if err := os.WriteFile(bundled, []byte("stub"), 0o700); err != nil {
			t.Fatal(err)
		}
		m := NewManager(ManagerConfig{
			goos:           "windows",
			executablePath: func() (string, error) { return filepath.Join(bundleDir, "tukad.exe"), nil },
			lookPath:       func(string) (string, error) { return `C:\outside\agent-browser.cmd`, nil },
			homeDir:        func() (string, error) { return t.TempDir(), nil },
			getenv:         func(string) string { return "" },
		})
		defer m.Close(context.Background())

		got, err := m.ResolveAgentBrowserBin()
		if err != nil {
			t.Fatalf("ResolveAgentBrowserBin: %v", err)
		}
		if got != bundled {
			t.Fatalf("got %q, want bundled %q", got, bundled)
		}
	})

	t.Run("darwin Resources fallback", func(t *testing.T) {
		appRoot := t.TempDir()
		macOSDir := filepath.Join(appRoot, "Contents", "MacOS")
		resourcesDir := filepath.Join(appRoot, "Contents", "Resources")
		if err := os.MkdirAll(macOSDir, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.MkdirAll(resourcesDir, 0o700); err != nil {
			t.Fatal(err)
		}
		bundled := filepath.Join(resourcesDir, "agent-browser")
		if err := os.WriteFile(bundled, []byte("stub"), 0o700); err != nil {
			t.Fatal(err)
		}
		m := NewManager(ManagerConfig{
			goos:           "darwin",
			executablePath: func() (string, error) { return filepath.Join(macOSDir, "tukad"), nil },
			lookPath:       func(string) (string, error) { return "", exec.ErrNotFound },
			homeDir:        func() (string, error) { return t.TempDir(), nil },
			getenv:         func(string) string { return "" },
		})
		defer m.Close(context.Background())

		got, err := m.ResolveAgentBrowserBin()
		if err != nil {
			t.Fatalf("ResolveAgentBrowserBin: %v", err)
		}
		if got != bundled {
			t.Fatalf("got %q, want bundled %q", got, bundled)
		}
	})

	t.Run("explicit invalid override does not fall back to bundled", func(t *testing.T) {
		bundleDir := t.TempDir()
		bundled := filepath.Join(bundleDir, "agent-browser")
		if err := os.WriteFile(bundled, []byte("stub"), 0o700); err != nil {
			t.Fatal(err)
		}
		m := NewManager(ManagerConfig{
			goos:            "darwin",
			AgentBrowserBin: filepath.Join(bundleDir, "missing-agent-browser"),
			executablePath:  func() (string, error) { return filepath.Join(bundleDir, "tukad"), nil },
			lookPath:        func(string) (string, error) { return "", exec.ErrNotFound },
		})
		defer m.Close(context.Background())

		if got, err := m.ResolveAgentBrowserBin(); err == nil {
			t.Fatalf("expected error for invalid explicit override, got %q", got)
		}
	})
}

func TestManagerUsesBundledAgentBrowserWithoutPATH(t *testing.T) {
	if os.Getenv("TUKA_TEST_BUNDLED_AGENT_BROWSER") == "1" {
		m := NewManager(ManagerConfig{})
		defer m.Close(context.Background())

		executable, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		resolved, err := m.ResolveAgentBrowserBin()
		if err != nil {
			t.Fatalf("ResolveAgentBrowserBin without PATH: %v", err)
		}
		if filepath.Dir(resolved) != filepath.Dir(executable) {
			t.Fatalf("agent-browser resolved outside bundle: %s (exe dir %s)", resolved, filepath.Dir(executable))
		}
		ctx, cancel := context.WithTimeout(context.Background(), 15*time.Second)
		defer cancel()
		out, err := exec.CommandContext(ctx, resolved, "--version").CombinedOutput()
		if err != nil || !strings.Contains(strings.ToLower(string(out)), "agent-browser") {
			t.Fatalf("bundled agent-browser --version failed: %v\n%s", err, out)
		}

		badMgr := NewManager(ManagerConfig{
			AgentBrowserBin: filepath.Join(filepath.Dir(executable), "missing-agent-browser"),
		})
		defer badMgr.Close(context.Background())
		if _, err := badMgr.ResolveAgentBrowserBin(); err == nil {
			t.Fatal("explicit invalid agent-browser override must not silently use bundled binary")
		}
		return
	}

	probeMgr := NewManager(ManagerConfig{})
	abPath, err := probeMgr.ResolveAgentBrowserBin()
	probeMgr.Close(context.Background())
	if err != nil {
		if os.Getenv("TUKA_REQUIRE_BUNDLED_AGENT_BROWSER") == "1" {
			t.Fatalf("agent-browser required for bundle verification: %v", err)
		}
		t.Skipf("agent-browser not installed: %v", err)
	}
	if runtime.GOOS == "windows" && !strings.HasSuffix(strings.ToLower(abPath), ".exe") {
		if os.Getenv("TUKA_REQUIRE_BUNDLED_AGENT_BROWSER") == "1" {
			t.Fatalf("expected native .exe agent-browser binary, got %s", abPath)
		}
		t.Skipf("non-native agent-browser wrapper on windows: %s", abPath)
	}

	executable, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	suffix := ""
	if runtime.GOOS == "windows" {
		suffix = ".exe"
	}
	bundle := t.TempDir()
	helper := filepath.Join(bundle, "browseragent-test"+suffix)
	for source, destination := range map[string]string{
		executable: helper,
		abPath:     filepath.Join(bundle, "agent-browser"+suffix),
	} {
		data, err := os.ReadFile(source)
		if err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(destination, data, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	emptyDir := t.TempDir()
	t.Setenv("PATH", emptyDir)
	t.Setenv("APPDATA", emptyDir)
	t.Setenv("HOME", emptyDir)
	t.Setenv("USERPROFILE", emptyDir)

	ctx, cancel := context.WithTimeout(context.Background(), 30*time.Second)
	defer cancel()
	cmd := exec.CommandContext(ctx, helper, "-test.run=^TestManagerUsesBundledAgentBrowserWithoutPATH$")
	cmd.Env = append(os.Environ(), "TUKA_TEST_BUNDLED_AGENT_BROWSER=1")
	if output, err := cmd.CombinedOutput(); err != nil {
		t.Fatalf("bundled agent-browser subprocess failed: %v\n%s", err, output)
	}
}

type panicOnceBrowserModel struct {
	scriptedSubagentModel
	failed bool
}

func (m *panicOnceBrowserModel) GenerateContent(ctx context.Context, req *adkmodel.LLMRequest, stream bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	if !m.failed {
		m.failed = true
		panic("sensitive model detail")
	}
	return m.scriptedSubagentModel.GenerateContent(ctx, req, stream)
}

func TestStandaloneBrowserRecoversAndReleasesControl(t *testing.T) {
	cfg := bridgeSessionTestConfig(t)
	cfg.EnableRelay = false
	cfg.runCLICommandFn = func(context.Context, string, []string, string, []string) (cliExecResult, error) {
		return cliExecResult{Stdout: "ok"}, nil
	}
	mgr := NewManager(cfg)
	defer mgr.Close(context.Background())
	controls := controlrun.New()
	sessions := session.InMemoryService()
	var logs bytes.Buffer
	r, err := NewTaskRunner(ToolConfig{
		Manager: mgr, Model: &panicOnceBrowserModel{}, ControlRuns: controls,
		SessionService: sessions, RunLogDir: t.TempDir(), Logger: slog.New(slog.NewJSONHandler(&logs, nil)),
	})
	if err != nil {
		t.Fatal(err)
	}
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	input := BrowserAgentInput{Task: "read heading"}
	failed, err := r.Run(ctx, "test", input)
	if err == nil || !strings.Contains(err.Error(), "panicked") || strings.Contains(err.Error(), "sensitive model detail") {
		t.Fatalf("unexpected error: %v", err)
	}
	if !strings.Contains(logs.String(), "panicOnceBrowserModel).GenerateContent:") || strings.Contains(logs.String(), "sensitive model detail") {
		t.Fatal("missing panic origin or unsafe diagnostic log")
	}
	trace, err := os.ReadFile(failed.TracePath)
	if err != nil {
		t.Fatal(err)
	}
	if bytes.Contains(trace, []byte("sensitive model detail")) {
		t.Fatal("panic value leaked into trace")
	}
	var ends int
	for line := range bytes.Lines(trace) {
		var event subagentrun.Event
		if err := json.Unmarshal(line, &event); err != nil {
			t.Fatal(err)
		}
		if event.Type == "model_end" {
			ends++
			if event.Data["status"] != "error" {
				t.Errorf("panicked model status: %v", event.Data["status"])
			}
		}
	}
	if ends != 1 {
		t.Fatalf("got %d model_end events, want 1", ends)
	}
	runs := controls.Snapshot("test").Runs
	if len(runs) != 1 || runs[0].Status != "failed" {
		t.Fatalf("control runs: %+v", runs)
	}
	stored, err := sessions.Get(ctx, &session.GetRequest{AppName: SubagentName, UserID: "test", SessionID: failed.RunID})
	if err != nil {
		t.Fatal(err)
	}
	state, err := stored.Session.State().Get("subagent_run")
	if err != nil || state.(map[string]any)["status"] != "error" {
		t.Fatalf("failed session state: %v %v", state, err)
	}
	out, err := r.Run(ctx, "test", input)
	if err != nil || out.RunID == failed.RunID || !strings.Contains(out.Summary, "Example Domain") {
		t.Fatalf("next run: %+v %v", out, err)
	}
}
