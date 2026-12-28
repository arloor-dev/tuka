package api

import (
	"bytes"
	"context"
	"database/sql"
	"encoding/json"
	"image"
	"image/color"
	"image/png"
	"net/http"
	"net/http/httptest"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	_ "gorm.io/driver/sqlite"
)

func newTestPhase1Server(t *testing.T, headless bool) (*Server, string, string, *localmedia.Store) {
	t.Helper()
	dir := t.TempDir()
	wsDir := filepath.Join(dir, "workspace")
	deniedDir := filepath.Join(dir, "secret-data")
	browserRunsDir := filepath.Join(deniedDir, "browser-runs")
	computerRunsDir := filepath.Join(deniedDir, "computer-runs")
	mediaDir := filepath.Join(dir, "media")
	for _, d := range []string{wsDir, deniedDir, browserRunsDir, computerRunsDir, mediaDir} {
		if err := os.MkdirAll(d, 0o700); err != nil {
			t.Fatal(err)
		}
	}
	db, err := sql.Open("sqlite3", filepath.Join(dir, "test.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = db.Close() })

	mediaStore, err := localmedia.New(context.Background(), mediaDir, db)
	if err != nil {
		t.Fatal(err)
	}
	settingsStore, err := localsettings.New(context.Background(), dir, filepath.Join(dir, "config.json"), db)
	if err != nil {
		t.Fatal(err)
	}

	localKey := strings.Repeat("a", 64)
	srv, err := NewServer(Config{
		AppName:         "tuka",
		Sessions:        session.InMemoryService(),
		InternalAPIKey:  localKey,
		DefaultUserID:   "local",
		AllowedOrigins:  []string{"https://web.example.com"},
		WorkspaceDir:    wsDir,
		WorkspaceLoader: workspace.Loader{Fallback: wsDir, Denied: []string{deniedDir}},
		SubagentRunDirs: []string{browserRunsDir, computerRunsDir},
		Media:           mediaStore,
		Settings:        settingsStore,
		Headless:        headless,
		Version:         "0.2.0-test",
	})
	if err != nil {
		t.Fatal(err)
	}
	return srv, localKey, wsDir, mediaStore
}

func makeSamplePNG(t *testing.T, w, h int) []byte {
	t.Helper()
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	for y := 0; y < h; y++ {
		for x := 0; x < w; x++ {
			img.SetRGBA(x, y, color.RGBA{R: uint8(x % 256), G: uint8(y % 256), B: 180, A: 255})
		}
	}
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

func TestCapabilitiesAndRemoteScopeIsolation(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	remoteKey := strings.Repeat("b", 64)
	srv.SetRemoteRuntime(remoteKey, []string{"https://remote.example.com"})

	// Capabilities via local handler.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("capabilities status=%d body=%s", rec.Code, rec.Body.String())
	}
	var caps map[string]any
	if err := json.Unmarshal(rec.Body.Bytes(), &caps); err != nil {
		t.Fatal(err)
	}
	if caps["mode"] != "desktop" {
		t.Fatalf("expected desktop mode, got %v", caps["mode"])
	}
	if features, ok := caps["features"].(map[string]any); !ok || features["imageThumbnailsV2"] != true {
		t.Fatal("missing long-edge image variant capability")
	}

	// Reveal remote token succeeds on local handler.
	req = httptest.NewRequest(http.MethodPost, "/api/chat/remote/token/reveal", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("reveal local status=%d body=%s", rec.Code, rec.Body.String())
	}
	var revealed map[string]string
	if err := json.Unmarshal(rec.Body.Bytes(), &revealed); err != nil {
		t.Fatal(err)
	}
	if len(revealed["token"]) < 32 || !strings.HasPrefix(revealed["connectUrl"], "tuka://connect?") {
		t.Fatalf("unexpected reveal payload: %+v", revealed)
	}

	// RemoteHandler must reject reveal/rotate/remote-settings mutations with 403.
	for _, tc := range []struct {
		method string
		path   string
		body   string
	}{
		{http.MethodGet, "/api/chat/remote/status", ""},
		{http.MethodPost, "/api/chat/remote/token/reveal", ""},
		{http.MethodPost, "/api/chat/remote/token/rotate", ""},
		{http.MethodPut, "/api/chat/settings", `{"remoteAccess":{"enabled":false}}`},
	} {
		r := httptest.NewRequest(tc.method, tc.path, strings.NewReader(tc.body))
		r.Header.Set("Authorization", "Bearer "+remoteKey)
		w := httptest.NewRecorder()
		srv.RemoteHandler().ServeHTTP(w, r)
		if w.Code != http.StatusForbidden {
			t.Fatalf("%s %s on RemoteHandler expected 403, got %d (%s)", tc.method, tc.path, w.Code, w.Body.String())
		}
	}

	// RemoteHandler must reject localKey and accept remoteKey for capabilities.
	r := httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
	r.Header.Set("Authorization", "Bearer "+localKey)
	w := httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(w, r)
	if w.Code != http.StatusUnauthorized {
		t.Fatalf("expected 401 when using localKey on RemoteHandler, got %d", w.Code)
	}

	r = httptest.NewRequest(http.MethodGet, "/api/chat/capabilities", nil)
	r.Header.Set("Authorization", "Bearer "+remoteKey)
	w = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(w, r)
	if w.Code != http.StatusOK {
		t.Fatalf("expected 200 when using remoteKey on RemoteHandler, got %d", w.Code)
	}
}

func TestMediaTicketAndThumbnails(t *testing.T) {
	srv, _, _, mediaStore := newTestPhase1Server(t, false)
	remoteKey := strings.Repeat("c", 64)
	srv.SetRemoteRuntime(remoteKey, nil)

	obj, err := mediaStore.Save(context.Background(), makeSamplePNG(t, 1600, 900), "image/png", "wide.png")
	if err != nil {
		t.Fatal(err)
	}

	// Issue short-lived read-only media ticket using remoteKey.
	req := httptest.NewRequest(http.MethodPost, "/api/chat/media-ticket", nil)
	req.Header.Set("Authorization", "Bearer "+remoteKey)
	rec := httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("issue ticket status=%d body=%s", rec.Code, rec.Body.String())
	}
	var ticketResp struct {
		Ticket string `json:"ticket"`
	}
	if err := json.Unmarshal(rec.Body.Bytes(), &ticketResp); err != nil {
		t.Fatal(err)
	}
	if ticketResp.Ticket == "" {
		t.Fatal("empty media ticket")
	}

	// Ticket must NOT grant access to non-media endpoints.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/sessions?ticket="+ticketResp.Ticket, nil)
	rec = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("ticket should not authorize /api/chat/sessions, got %d", rec.Code)
	}

	// Ticket authorizes thumbnail download with ?w=320.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/media/"+obj.ID+"?w=320&ticket="+ticketResp.Ticket, nil)
	rec = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("thumbnail fetch status=%d body=%s", rec.Code, rec.Body.String())
	}
	cfg, _, decErr := image.DecodeConfig(bytes.NewReader(rec.Body.Bytes()))
	if decErr != nil {
		t.Fatalf("decode thumbnail: %v", decErr)
	}
	if cfg.Width != 320 {
		t.Fatalf("expected thumbnail width 320, got %d", cfg.Width)
	}
	etag := rec.Header().Get("ETag")
	if etag == "" || rec.Header().Get("X-Image-Variant") != "thumbnail" ||
		rec.Header().Get("X-Image-Width") != "1600" || rec.Header().Get("X-Image-Height") != "900" {
		t.Fatal("expected thumbnail ETag, variant and source dimensions")
	}

	// If-None-Match returns 304.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/media/"+obj.ID+"?w=320&ticket="+ticketResp.Ticket, nil)
	req.Header.Set("If-None-Match", etag)
	rec = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusNotModified {
		t.Fatalf("expected 304 on matching ETag, got %d", rec.Code)
	}

	// Rotating remote key immediately invalidates previous ticket.
	srv.SetRemoteRuntime(strings.Repeat("d", 64), nil)
	req = httptest.NewRequest(http.MethodGet, "/api/chat/media/"+obj.ID+"?ticket="+ticketResp.Ticket, nil)
	rec = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusUnauthorized {
		t.Fatalf("old ticket should fail after remote token rotation, got %d", rec.Code)
	}
}

func TestWorkspaceFileEndpointSecurity(t *testing.T) {
	srv, localKey, wsDir, _ := newTestPhase1Server(t, false)
	imgPath := filepath.Join(wsDir, "docs", "chart.png")
	if err := os.MkdirAll(filepath.Dir(imgPath), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(imgPath, makeSamplePNG(t, 64, 64), 0o600); err != nil {
		t.Fatal(err)
	}
	htmlPath := filepath.Join(wsDir, "page.html")
	if err := os.WriteFile(htmlPath, []byte("<h1>hi</h1>"), 0o600); err != nil {
		t.Fatal(err)
	}
	outsidePath := filepath.Join(filepath.Dir(wsDir), "outside.txt")
	if err := os.WriteFile(outsidePath, []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}

	// Valid PNG inside workspace renders inline.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path=docs/chart.png", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("workspace png status=%d body=%s", rec.Code, rec.Body.String())
	}
	if rec.Header().Get("Content-Type") != "image/png" {
		t.Fatalf("expected image/png, got %s", rec.Header().Get("Content-Type"))
	}
	if rec.Header().Get("Content-Disposition") != "" {
		t.Fatalf("expected inline png without attachment disposition, got %s", rec.Header().Get("Content-Disposition"))
	}

	// HTML inside workspace forces attachment to avoid XSS.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path=page.html", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("workspace html status=%d", rec.Code)
	}
	if !strings.HasPrefix(rec.Header().Get("Content-Disposition"), "attachment") {
		t.Fatalf("expected attachment disposition for html, got %q", rec.Header().Get("Content-Disposition"))
	}

	// Traversal outside workspace must be blocked with 403.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path=../outside.txt", nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for path traversal, got %d", rec.Code)
	}
}

func TestWorkspaceFileExternalMarkdownPreviewSecurity(t *testing.T) {
	srv, localKey, wsDir, _ := newTestPhase1Server(t, false)
	remoteKey := strings.Repeat("b", 64)
	srv.SetRemoteRuntime(remoteKey, nil)
	parentDir := filepath.Dir(wsDir)
	outsideDocs := filepath.Join(parentDir, "other-repo", "docs")
	if err := os.MkdirAll(outsideDocs, 0o700); err != nil {
		t.Fatal(err)
	}
	outsideMD := filepath.Join(outsideDocs, "README.md")
	if err := os.WriteFile(outsideMD, []byte("# External Doc\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	outsideTXT := filepath.Join(outsideDocs, "secret.txt")
	if err := os.WriteFile(outsideTXT, []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}
	symlinkMD := filepath.Join(outsideDocs, "link-to-secret.md")
	if err := os.Symlink(outsideTXT, symlinkMD); err != nil {
		t.Fatal(err)
	}
	sshDir := filepath.Join(parentDir, ".ssh")
	if err := os.MkdirAll(sshDir, 0o700); err != nil {
		t.Fatal(err)
	}
	sshMD := filepath.Join(sshDir, "notes.md")
	if err := os.WriteFile(sshMD, []byte("# SSH"), 0o600); err != nil {
		t.Fatal(err)
	}
	deniedMD := filepath.Join(srv.cfg.WorkspaceLoader.Denied[0], "internal.md")
	if err := os.MkdirAll(filepath.Dir(deniedMD), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(deniedMD, []byte("# Denied"), 0o600); err != nil {
		t.Fatal(err)
	}

	// Local admin can preview an absolute Markdown file outside the active workspace.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+url.QueryEscape(outsideMD), nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || rec.Body.String() != "# External Doc\n" {
		t.Fatalf("local admin external markdown status=%d body=%q", rec.Code, rec.Body.String())
	}

	// Remote Tuka-Instance management caller can also preview external Markdown.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+url.QueryEscape(outsideMD), nil)
	req.Header.Set("Authorization", "Tuka-Instance "+remoteKey)
	rec = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusOK || rec.Body.String() != "# External Doc\n" {
		t.Fatalf("remote management external markdown status=%d body=%q", rec.Code, rec.Body.String())
	}

	// Non-management remote Bearer caller and query-token requests MUST be blocked with 403.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+url.QueryEscape(outsideMD), nil)
	req.Header.Set("Authorization", "Bearer "+remoteKey)
	rec = httptest.NewRecorder()
	srv.RemoteHandler().ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for non-management remote bearer, got %d", rec.Code)
	}
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+url.QueryEscape(outsideMD)+"&token="+url.QueryEscape(localKey), nil)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusForbidden {
		t.Fatalf("expected 403 for query-token external markdown, got %d", rec.Code)
	}

	// Missing external Markdown outside sensitive/denied dirs returns 404.
	missingMD := filepath.Join(outsideDocs, "missing.md")
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+url.QueryEscape(missingMD), nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusNotFound {
		t.Fatalf("expected 404 for missing external markdown, got %d", rec.Code)
	}

	// Relative traversal, non-Markdown files, symlinks to non-Markdown, sensitive dirs,
	// and denied dirs MUST remain blocked with 403.
	for _, blocked := range []string{
		"../other-repo/docs/README.md",
		outsideTXT,
		symlinkMD,
		sshMD,
		filepath.Join(sshDir, "missing.md"),
		deniedMD,
		filepath.Join(srv.cfg.WorkspaceLoader.Denied[0], "missing.md"),
	} {
		req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+url.QueryEscape(blocked), nil)
		req.Header.Set("Authorization", "Bearer "+localKey)
		rec = httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for %q, got %d", blocked, rec.Code)
		}
	}
}

func TestSubagentScreenshotServingAndThumbnails(t *testing.T) {
	srv, localKey, _, _ := newTestPhase1Server(t, false)
	computerRuns := srv.cfg.SubagentRunDirs[1]
	shotPath := filepath.Join(computerRuns, "sess-1", "run-1", "screenshots", "shot-001.png")
	if err := os.MkdirAll(filepath.Dir(shotPath), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(shotPath, makeSamplePNG(t, 1600, 900), 0o600); err != nil {
		t.Fatal(err)
	}
	eventsPath := filepath.Join(computerRuns, "sess-1", "run-1", "events.jsonl")
	if err := os.WriteFile(eventsPath, []byte(`{"secret":true}`), 0o600); err != nil {
		t.Fatal(err)
	}
	secretCfg := filepath.Join(filepath.Dir(computerRuns), "config.json")
	if err := os.WriteFile(secretCfg, []byte(`{"token":"secret"}`), 0o600); err != nil {
		t.Fatal(err)
	}

	// Subagent screenshot under denied data dir is allowed and supports ?w=320 thumbnailing.
	req := httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?w=320&path="+strings.ReplaceAll(shotPath, `\`, `/`), nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusOK {
		t.Fatalf("subagent screenshot status=%d body=%s", rec.Code, rec.Body.String())
	}
	imgCfg, _, decErr := image.DecodeConfig(bytes.NewReader(rec.Body.Bytes()))
	if decErr != nil {
		t.Fatalf("decode subagent screenshot thumb: %v", decErr)
	}
	if imgCfg.Width != 320 {
		t.Fatalf("expected resized width 320, got %d", imgCfg.Width)
	}
	etag := rec.Header().Get("ETag")
	if etag == "" || rec.Header().Get("X-Image-Variant") != "thumbnail" ||
		rec.Header().Get("X-Image-Width") != "1600" || rec.Header().Get("X-Image-Height") != "900" {
		t.Fatal("expected screenshot ETag, variant and source dimensions")
	}

	// Matching ETag returns 304.
	req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?w=320&path="+strings.ReplaceAll(shotPath, `\`, `/`), nil)
	req.Header.Set("Authorization", "Bearer "+localKey)
	req.Header.Set("If-None-Match", etag)
	rec = httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusNotModified {
		t.Fatalf("expected 304 on matching ETag, got %d", rec.Code)
	}

	// Non-screenshot files inside run dirs or denied app-data dir MUST remain blocked with 403.
	for _, blocked := range []string{eventsPath, secretCfg} {
		req = httptest.NewRequest(http.MethodGet, "/api/chat/workspace/file?path="+strings.ReplaceAll(blocked, `\`, `/`), nil)
		req.Header.Set("Authorization", "Bearer "+localKey)
		rec = httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for %s, got %d", blocked, rec.Code)
		}
	}
}

func TestCORSAndPrivateNetworkAccessHeaders(t *testing.T) {
	srv, _, _, _ := newTestPhase1Server(t, false)

	req := httptest.NewRequest(http.MethodOptions, "/api/chat/capabilities", nil)
	req.Header.Set("Origin", "https://web.example.com")
	req.Header.Set("Access-Control-Request-Private-Network", "true")
	rec := httptest.NewRecorder()
	srv.ServeHTTP(rec, req)
	if rec.Code != http.StatusNoContent {
		t.Fatalf("expected 204 for OPTIONS, got %d", rec.Code)
	}
	if rec.Header().Get("Access-Control-Allow-Origin") != "https://web.example.com" {
		t.Fatalf("missing allow origin header: %v", rec.Header())
	}
	if rec.Header().Get("Access-Control-Allow-Private-Network") != "true" {
		t.Fatalf("missing PNA header: %v", rec.Header())
	}
}

func TestRemoteAndHeadlessDefaultModelUpdateAndBroadcast(t *testing.T) {
	newWithModels := func(t *testing.T, headless bool) (*Server, string, *EventHub, *localsettings.Store) {
		t.Helper()
		dir := t.TempDir()
		wsDir := filepath.Join(dir, "workspace")
		if err := os.MkdirAll(wsDir, 0o700); err != nil {
			t.Fatal(err)
		}
		db, err := sql.Open("sqlite3", filepath.Join(dir, "test.db"))
		if err != nil {
			t.Fatal(err)
		}
		t.Cleanup(func() { _ = db.Close() })
		settingsStore, err := localsettings.New(context.Background(), dir, filepath.Join(dir, "config.json"), db)
		if err != nil {
			t.Fatal(err)
		}
		hub := NewEventHub()
		t.Cleanup(hub.Close)
		localKey := strings.Repeat("a", 64)
		srv, err := NewServer(Config{
			AppName:        "tuka",
			Sessions:       session.InMemoryService(),
			InternalAPIKey: localKey,
			DefaultUserID:  "local",
			WorkspaceDir:   wsDir,
			Settings:       settingsStore,
			Events:         hub,
			Headless:       headless,
			Models:         []string{"deepseek", "grok"},
			DefaultModel:   "deepseek",
			Runtimes: map[string]ModelRuntime{
				"deepseek": {Runner: &runner.Runner{}},
				"grok":     {Runner: &runner.Runner{}},
			},
		})
		if err != nil {
			t.Fatal(err)
		}
		return srv, localKey, hub, settingsStore
	}

	t.Run("headless persists defaultModel to SQLite only, rejects non-defaultModel mutations, and broadcasts event", func(t *testing.T) {
		srv, token, hub, store := newWithModels(t, true)
		subID, subCh := hub.subscribe()
		defer hub.unsubscribe(subID)

		// Non-defaultModel setting mutations are rejected under headless (ScopeRemoteClient).
		req := httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(`{"workspaceDir":"/tmp/other"}`))
		req.Header.Set("Authorization", "Bearer "+token)
		rec := httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusForbidden {
			t.Fatalf("expected 403 for headless workspaceDir update, got %d (%s)", rec.Code, rec.Body.String())
		}

		// Unsupported model returns 400 and does not pollute storage.
		req = httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(`{"defaultModel":"openai"}`))
		req.Header.Set("Authorization", "Bearer "+token)
		rec = httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusBadRequest {
			t.Fatalf("expected 400 for unsupported defaultModel, got %d (%s)", rec.Code, rec.Body.String())
		}
		if dm, err := store.DefaultModel(context.Background(), "local"); err == nil && dm == "openai" {
			t.Fatalf("unsupported defaultModel leaked into store")
		}

		// Valid defaultModel succeeds, updates /models, writes SQLite without creating config.json, and broadcasts SSE.
		req = httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(`{"defaultModel":"grok"}`))
		req.Header.Set("Authorization", "Bearer "+token)
		rec = httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("expected 200 for headless defaultModel update, got %d (%s)", rec.Code, rec.Body.String())
		}
		if _, err := os.Stat(store.ConfigPath()); !os.IsNotExist(err) {
			t.Fatalf("headless defaultModel update should not create config.json, stat err=%v", err)
		}
		if dm, err := store.DefaultModel(context.Background(), "local"); err != nil || dm != "grok" {
			t.Fatalf("store.DefaultModel = %q, %v; want grok", dm, err)
		}

		select {
		case evt := <-subCh:
			if evt.Type != "default_model_updated" || evt.Payload["defaultModel"] != "grok" {
				t.Fatalf("unexpected event: %+v", evt)
			}
		default:
			t.Fatal("expected default_model_updated event on EventHub")
		}

		req = httptest.NewRequest(http.MethodGet, "/api/chat/models", nil)
		req.Header.Set("Authorization", "Bearer "+token)
		rec = httptest.NewRecorder()
		srv.ServeHTTP(rec, req)
		var modelsResp struct {
			DefaultModel string `json:"defaultModel"`
		}
		if err := json.Unmarshal(rec.Body.Bytes(), &modelsResp); err != nil {
			t.Fatal(err)
		}
		if modelsResp.DefaultModel != "grok" {
			t.Fatalf("GET /api/chat/models defaultModel = %q, want grok", modelsResp.DefaultModel)
		}
	})

	t.Run("failed channel update keeps SQLite, live routing and events unchanged", func(t *testing.T) {
		srv, _, hub, store := newWithModels(t, false)
		if err := srv.UpdateDefaultModel(t.Context(), "grok"); err != nil {
			t.Fatal(err)
		}
		subID, subCh := hub.subscribe()
		defer hub.unsubscribe(subID)
		if err := os.WriteFile(store.ConfigPath(), []byte("{"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := srv.UpdateDefaultModel(t.Context(), "deepseek"); err == nil {
			t.Fatal("expected config error")
		}
		if got, err := store.DefaultModel(t.Context(), "local"); err != nil || got != "grok" || srv.defaultModel() != got {
			t.Fatalf("SQLite=%q runtime=%q err=%v", got, srv.defaultModel(), err)
		}
		select {
		case evt := <-subCh:
			t.Fatalf("failed update published an event: %s", evt.Type)
		default:
		}
	})

	t.Run("desktop RemoteHandler updates defaultModel in SQLite + config.json and notifies desktop EventHub", func(t *testing.T) {
		srv, _, hub, store := newWithModels(t, false)
		remoteKey := strings.Repeat("r", 64)
		srv.SetRemoteRuntime(remoteKey, nil)
		subID, subCh := hub.subscribe()
		defer hub.unsubscribe(subID)

		req := httptest.NewRequest(http.MethodPut, "/api/chat/settings", strings.NewReader(`{"defaultModel":"grok"}`))
		req.Header.Set("Authorization", "Bearer "+remoteKey)
		rec := httptest.NewRecorder()
		srv.RemoteHandler().ServeHTTP(rec, req)
		if rec.Code != http.StatusOK {
			t.Fatalf("expected 200 for desktop remote defaultModel update, got %d (%s)", rec.Code, rec.Body.String())
		}
		if dm, err := store.DefaultModel(context.Background(), "local"); err != nil || dm != "grok" {
			t.Fatalf("store.DefaultModel = %q, %v; want grok", dm, err)
		}
		fileCfg, err := localsettings.LoadFile(store.ConfigPath())
		if err != nil {
			t.Fatal(err)
		}
		if fileCfg.DefaultModel != "grok" {
			t.Fatalf("config.json defaultModel = %q, want grok", fileCfg.DefaultModel)
		}
		select {
		case evt := <-subCh:
			if evt.Type != "default_model_updated" || evt.Payload["defaultModel"] != "grok" {
				t.Fatalf("unexpected event: %+v", evt)
			}
		default:
			t.Fatal("expected default_model_updated event for desktop client")
		}
	})
}
