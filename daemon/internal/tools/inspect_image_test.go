package tools

import (
	"bytes"
	"context"
	"encoding/json"
	"image"
	"image/color"
	"image/png"
	"net/http"
	"net/http/httptest"
	"net/netip"
	"net/url"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/genai"
)

type inspectContext struct {
	agent.Context
	err error
}

func (c inspectContext) Err() error { return c.err }

func (c inspectContext) Deadline() (time.Time, bool) { return time.Time{}, false }

func (c inspectContext) Done() <-chan struct{} { return nil }

func (c inspectContext) Value(any) any { return nil }

func (c inspectContext) FunctionCallID() string { return "fixture" }

func (inspectContext) ToolConfirmation() *toolconfirmation.ToolConfirmation { return nil }
func (inspectContext) ReadonlyState() session.ReadonlyState                 { return nil }

type imageCapture struct {
	batch    []ImageSourceData
	question string
}

func (c *imageCapture) enqueue(_ agent.Context, batch []ImageSourceData, question string) ([]ImageReceipt, error) {
	c.batch = batch
	c.question = question
	var out []ImageReceipt
	for _, img := range batch {
		out = append(out, ImageReceipt{Source: img.Source, MIMEType: img.MIMEType})
	}
	return out, nil
}

func testPNGBytes(t *testing.T) []byte {
	t.Helper()
	img := image.NewNRGBA(image.Rect(0, 0, 1, 1))
	img.Set(0, 0, color.NRGBA{R: 255, A: 255})
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		t.Fatal(err)
	}
	return buf.Bytes()
}

func newInspectService(t *testing.T, capture *imageCapture) (*inspectImageService, string) {
	t.Helper()
	workspace := t.TempDir()
	remote, err := NewImageFetchService(FetchServiceConfig{ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	service, err := newInspectImageService(InspectImageConfig{
		Enqueue: capture.enqueue, Remote: remote,
		Files: FileServiceConfig{WorkingDirectory: workspace},
	})
	if err != nil {
		t.Fatalf("newInspectImageService: %v", err)
	}
	return service, workspace
}

func TestInspectImageQueuesOrderedComparison(t *testing.T) {
	fake := &imageCapture{}
	service, dir := newInspectService(t, fake)
	data := testPNGBytes(t)
	for _, name := range []string{"one.png", "two.png"} {
		if err := os.WriteFile(filepath.Join(dir, name), data, 0600); err != nil {
			t.Fatal(err)
		}
	}
	in := InspectImageInput{Images: []InspectImageSource{{Source: "two.png", Label: "before"}, {Source: "missing.png"}}, Question: "compare"}
	if _, err := service.Inspect(inspectContext{}, in); err == nil || fake.batch != nil {
		t.Fatal("partial enqueue")
	}
	in.Images[1].Source = "one.png"
	out, err := service.Inspect(inspectContext{}, in)
	if err != nil || out.Status != "queued" || len(fake.batch) != 2 || fake.batch[0].Label != "before" || fake.batch[1].Source != "one.png" || !bytes.Equal(fake.batch[0].Data, data) || fake.question != "compare" {
		t.Fatalf("out=%+v err=%v", out, err)
	}
	raw, _ := json.Marshal(out)
	if strings.Contains(string(raw), "description") || strings.Contains(string(raw), "iVBOR") {
		t.Fatal(string(raw))
	}
	if _, err := service.Inspect(inspectContext{err: context.Canceled}, in); err == nil {
		t.Fatal("missing cancellation")
	}
}

func TestInspectImageRejectsInvalidSources(t *testing.T) {
	fake := &imageCapture{}
	service, workspace := newInspectService(t, fake)
	if err := os.WriteFile(filepath.Join(workspace, "notes.txt"), []byte("hello"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(workspace, ".env"), []byte("SECRET=1\n"), 0o600); err != nil {
		t.Fatal(err)
	}

	for _, test := range []struct {
		name  string
		input InspectImageInput
		code  ErrorCode
	}{
		{name: "mixed", input: InspectImageInput{Source: "a", Images: []InspectImageSource{{Source: "a"}}}, code: ErrorInvalidArgument},
		{name: "too many", input: InspectImageInput{Images: make([]InspectImageSource, 3)}, code: ErrorInvalidArgument},
		{name: "invalid item", input: InspectImageInput{Images: []InspectImageSource{{Source: "  "}}}, code: ErrorInvalidArgument},
		{name: "too long", input: InspectImageInput{Source: "a", Question: strings.Repeat("x", 4097)}, code: ErrorInvalidArgument},
		{name: "empty", input: InspectImageInput{}, code: ErrorInvalidArgument},
		{name: "unsupported scheme", input: InspectImageInput{Source: "ftp://example.com/a.png"}, code: ErrorInvalidArgument},
		{name: "text", input: InspectImageInput{Source: "notes.txt"}, code: ErrorUnsupportedMedia},
		{name: "missing", input: InspectImageInput{Source: "missing.png"}, code: ErrorNotFound},
		{name: "sensitive", input: InspectImageInput{Source: ".env"}, code: ErrorPermissionDenied},
		{name: "localhost", input: InspectImageInput{Source: "http://127.0.0.1/a.png"}, code: ErrorPermissionDenied},
	} {
		_, err := service.Inspect(inspectContext{}, test.input)
		if code, ok := ErrorCodeOf(err); !ok || code != test.code {
			t.Fatalf("%s: error = %v, code = %q", test.name, err, code)
		}
	}
	if fake.batch != nil {
		t.Fatal("images queued for invalid inputs")
	}
}

func TestInspectImageRejectsOversizedFile(t *testing.T) {
	fake := &imageCapture{}
	service, workspace := newInspectService(t, fake)
	service.cfg.MaxBytes = 16
	if err := os.WriteFile(filepath.Join(workspace, "big.png"), append(testPNGBytes(t), make([]byte, 32)...), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err := service.Inspect(inspectContext{}, InspectImageInput{Source: "big.png"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorOutputLimit {
		t.Fatalf("error = %v, code = %q", err, code)
	}
}

func TestInspectImageReadsDurableSubagentScreenshotsWithoutOpeningAppData(t *testing.T) {
	for _, kind := range []string{"browser-runs", "computer-runs"} {
		t.Run(kind, func(t *testing.T) {
			dataDir := t.TempDir()
			runDir := filepath.Join(dataDir, kind)
			shots := filepath.Join(runDir, "session", "run", "screenshots")
			if err := os.MkdirAll(shots, 0o700); err != nil {
				t.Fatal(err)
			}
			pngBytes := testPNGBytes(t)
			shot := filepath.Join(shots, "shot-1.png")
			privateImage := filepath.Join(dataDir, "private.png")
			for _, path := range []string{shot, privateImage} {
				if err := os.WriteFile(path, pngBytes, 0o600); err != nil {
					t.Fatal(err)
				}
			}
			service, err := newInspectImageService(InspectImageConfig{
				Enqueue: (&imageCapture{}).enqueue,
				Files:   FileServiceConfig{WorkingDirectory: t.TempDir(), DeniedDirectories: []string{dataDir}},
				RunDirs: []string{filepath.Join(dataDir, "unused-runs"), runDir},
			})
			if err != nil {
				t.Fatal(err)
			}
			if _, err := service.Inspect(inspectContext{}, InspectImageInput{Source: shot}); err != nil {
				t.Fatalf("durable screenshot cannot be inspected: %v", err)
			}
			for _, path := range []string{privateImage, filepath.Join(runDir, "session", "run", "events.jsonl"), filepath.Join(shots, "..", "private.png")} {
				if _, err := service.Inspect(inspectContext{}, InspectImageInput{Source: path}); err == nil {
					t.Fatalf("app data read was allowed: %s", path)
				}
			}
			link := filepath.Join(shots, "shot-secret.png")
			if err := os.Symlink(privateImage, link); err != nil {
				t.Skipf("symlinks unavailable: %v", err)
			}
			if _, err := service.Inspect(inspectContext{}, InspectImageInput{Source: link}); err == nil {
				t.Fatal("screenshot symlink escaped into private app data")
			}
			// The original file tools must still deny even legitimate screenshots.
			if _, err := service.files.Read(context.Background(), ReadInput{Path: shot}); err == nil {
				t.Fatal("browser screenshot exception leaked into general file access")
			}
		})
	}
}

func TestInspectImageFetchesPixels(t *testing.T) {
	data := testPNGBytes(t)
	server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { _, _ = w.Write(data) }))
	defer server.Close()
	fake := &imageCapture{}
	s, _ := newInspectService(t, fake)
	resolver := &fakeDNSResolver{answers: map[string][]netip.Addr{"img.example": {testPublicIP}}}
	dial := &dialRecorder{target: server.Listener.Addr().String()}
	remote, err := NewImageFetchService(FetchServiceConfig{Resolver: resolver, DialContext: dial.DialContext, ProxyFunc: noProxyFunc})
	if err != nil {
		t.Fatal(err)
	}
	s.cfg.Remote = remote
	out, err := s.Inspect(inspectContext{}, InspectImageInput{Source: "http://img.example/a.png"})
	if err != nil || out.MIMEType != "image/png" || !bytes.Equal(fake.batch[0].Data, data) || fake.question != "" {
		t.Fatalf("%v %v", out, err)
	}
}

func TestInspectImageReadsLocalMediaURI(t *testing.T) {
	const hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	const uri = "tuka-media://" + hash
	pngBytes := testPNGBytes(t)
	fake := &imageCapture{}
	service, err := newInspectImageService(InspectImageConfig{
		Enqueue: fake.enqueue,
		Files:   FileServiceConfig{WorkingDirectory: t.TempDir()},

		MediaReader: func(_ context.Context, got string) ([]byte, string, error) {
			if got != uri {
				t.Fatalf("MediaReader uri = %q", got)
			}
			return pngBytes, "image/png", nil
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	output, err := service.Inspect(inspectContext{}, InspectImageInput{Source: uri})
	if err != nil {
		t.Fatal(err)
	}
	if output.Source != "/api/chat/media/"+hash {
		t.Fatalf("source = %q", output.Source)
	}
	if !bytes.Equal(fake.batch[0].Data, pngBytes) {
		t.Fatal("missing media bytes")
	}
}

func TestInspectImageSourceCompatibility(t *testing.T) {
	dir := t.TempDir()
	shot := filepath.Join(dir, "shot 100%.png")
	data := testPNGBytes(t)
	if err := os.WriteFile(shot, data, 0600); err != nil {
		t.Fatal(err)
	}
	uri := "tuka-media://" + strings.Repeat("a", 64)
	file := url.URL{Scheme: "file", Path: "/" + strings.TrimPrefix(filepath.ToSlash(shot), "/")}
	capture := &imageCapture{}
	tool, err := NewInspectImageTool(InspectImageConfig{
		Files:   FileServiceConfig{WorkingDirectory: t.TempDir()},
		Enqueue: capture.enqueue,
		MediaReader: func(_ context.Context, ref string) ([]byte, string, error) {
			if ref != uri {
				t.Fatalf("unexpected media reference %q", ref)
			}
			return data, "image/png", nil
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	ctx := inspectContext{}
	loader := workspace.Loader{Fallback: dir}
	for _, args := range []map[string]any{
		{"source": "shot 100%.png"}, {"source": file.String()}, {"path": shot}, {"url": shot},
		{"images": []any{map[string]any{"source": "shot 100%.png"}, map[string]any{"url": uri}}},
		{"images": []map[string]any{{"path": shot}, {"source": uri}}},
	} {
		if _, err := loader.BeforeTool(ctx, tool, args); err != nil {
			t.Fatal(err)
		}
		before, _ := json.Marshal(args)
		out, err := tool.(imageFunction).Run(ctx, args)
		after, _ := json.Marshal(args)
		if err != nil || out["status"] != "queued" || !bytes.Equal(before, after) || capture.batch[0].Source != shot {
			t.Fatalf("input=%s after=%s output=%v err=%v", before, after, out, err)
		}
		if args["images"] != nil && (len(capture.batch) != 2 || capture.batch[1].Source != "/api/chat/media/"+strings.Repeat("a", 64)) {
			t.Fatalf("mixed comparison mismatched: %v", args)
		}
	}
	for _, args := range []map[string]any{
		{"source": shot, "url": uri}, {"path": shot, "url": uri},
		{"images": []any{map[string]any{"source": shot, "path": shot}}},
	} {
		if _, err := tool.(imageFunction).Run(ctx, args); err == nil {
			t.Fatalf("ambiguous sources accepted: %v", args)
		}
	}
	for _, source := range []string{"https://img.example/a.png", "ftp://host/file", "/__tuka_async__/session/task/old.png", uri} {
		args := map[string]any{"source": source}
		if _, err := loader.BeforeTool(ctx, tool, args); err != nil || args["source"] != source {
			t.Fatalf("workspace changed %q to %v: %v", source, args, err)
		}
	}
}

func TestInspectImageToolHasStableSchema(t *testing.T) {
	workspace := t.TempDir()
	inspectTool, err := NewInspectImageTool(InspectImageConfig{
		Enqueue: (&imageCapture{}).enqueue,

		Files: FileServiceConfig{WorkingDirectory: workspace},
	})
	if err != nil {
		t.Fatal(err)
	}
	if inspectTool.Name() != inspectImageName {
		t.Fatalf("tool name = %q", inspectTool.Name())
	}
	declarer, ok := inspectTool.(interface {
		Declaration() *genai.FunctionDeclaration
	})
	if !ok {
		t.Fatal("tool does not expose a function declaration")
	}
	declaration := declarer.Declaration()
	schema, err := json.Marshal(declaration.ParametersJsonSchema)
	if err != nil {
		t.Fatal(err)
	}
	raw := string(schema)
	if declaration.Description == "" || strings.Contains(raw, `"path"`) || strings.Contains(raw, `"url"`) || strings.Count(raw, `"source":`) != 2 ||
		!strings.Contains(raw, `"images"`) || !strings.Contains(raw, `"question"`) || strings.Contains(raw, "Authorization") || strings.Contains(raw, "api_key") {
		t.Fatalf("unstable or incomplete declaration: description=%q schema=%s", declaration.Description, raw)
	}
}
