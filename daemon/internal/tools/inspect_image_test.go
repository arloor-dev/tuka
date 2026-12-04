package tools

import (
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"image"
	"image/color"
	"image/png"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

type inspectFixtureModel struct {
	mu       sync.Mutex
	requests []*adkmodel.LLMRequest
	text     string
	err      error
}

func (m *inspectFixtureModel) Name() string { return "inspect-fixture" }

func (m *inspectFixtureModel) GenerateContent(_ context.Context, request *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	m.mu.Lock()
	m.requests = append(m.requests, request)
	text, err := m.text, m.err
	m.mu.Unlock()
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		if err != nil {
			yield(nil, err)
			return
		}
		yield(&adkmodel.LLMResponse{
			Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: text}}},
			ModelVersion: "inspect-fixture-vision",
		}, nil)
	}
}

func (m *inspectFixtureModel) lastRequest() *adkmodel.LLMRequest {
	m.mu.Lock()
	defer m.mu.Unlock()
	if len(m.requests) == 0 {
		return nil
	}
	return m.requests[len(m.requests)-1]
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

func newInspectService(t *testing.T, model *inspectFixtureModel) (*inspectImageService, string) {
	t.Helper()
	workspace := t.TempDir()
	service, err := newInspectImageService(InspectImageConfig{
		Model:     model,
		ModelName: model.Name(),
		Files:     FileServiceConfig{WorkingDirectory: workspace},
		Timeout:   5 * time.Second,
	})
	if err != nil {
		t.Fatalf("newInspectImageService: %v", err)
	}
	return service, workspace
}

func TestInspectImageDescribesWorkspacePNG(t *testing.T) {
	fake := &inspectFixtureModel{text: "  红色的 1x1 像素图  "}
	service, workspace := newInspectService(t, fake)
	pngBytes := testPNGBytes(t)
	if err := os.WriteFile(filepath.Join(workspace, "shot.png"), pngBytes, 0o600); err != nil {
		t.Fatal(err)
	}

	output, err := service.Inspect(context.Background(), InspectImageInput{
		Path:     "shot.png",
		Question: "图里有什么颜色？",
	})
	if err != nil {
		t.Fatalf("Inspect: %v", err)
	}
	if output.Description != "红色的 1x1 像素图" || output.MIMEType != "image/png" || output.Source != "shot.png" ||
		output.Model != "inspect-fixture-vision" || output.Truncated {
		t.Fatalf("output = %#v", output)
	}

	request := fake.lastRequest()
	if request == nil || request.Model != fake.Name() || request.Config == nil || request.Config.Tools != nil {
		t.Fatalf("request = %#v", request)
	}
	if request.Config.SystemInstruction == nil || request.Config.SystemInstruction.Parts[0].Text != inspectImageInstruction {
		t.Fatalf("system instruction = %#v", request.Config.SystemInstruction)
	}
	if len(request.Contents) != 1 || len(request.Contents[0].Parts) != 2 {
		t.Fatalf("contents = %#v", request.Contents)
	}
	imagePart := request.Contents[0].Parts[0]
	if imagePart.InlineData == nil || imagePart.InlineData.MIMEType != "image/png" || !bytes.Equal(imagePart.InlineData.Data, pngBytes) {
		t.Fatalf("image part = %#v", imagePart)
	}
	if !strings.Contains(request.Contents[0].Parts[1].Text, "图里有什么颜色？") {
		t.Fatalf("question part = %q", request.Contents[0].Parts[1].Text)
	}
}

func TestInspectImageRejectsInvalidSources(t *testing.T) {
	fake := &inspectFixtureModel{text: "ok"}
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
		{name: "empty", input: InspectImageInput{}, code: ErrorInvalidArgument},
		{name: "both", input: InspectImageInput{Path: "shot.png", URL: "https://example.com/a.png"}, code: ErrorInvalidArgument},
		{name: "text", input: InspectImageInput{Path: "notes.txt"}, code: ErrorUnsupportedMedia},
		{name: "missing", input: InspectImageInput{Path: "missing.png"}, code: ErrorNotFound},
		{name: "sensitive", input: InspectImageInput{Path: ".env"}, code: ErrorPermissionDenied},
		{name: "localhost", input: InspectImageInput{URL: "http://127.0.0.1/a.png"}, code: ErrorPermissionDenied},
	} {
		_, err := service.Inspect(context.Background(), test.input)
		if code, ok := ErrorCodeOf(err); !ok || code != test.code {
			t.Fatalf("%s: error = %v, code = %q", test.name, err, code)
		}
	}
	if fake.lastRequest() != nil {
		t.Fatal("model was called for invalid inputs")
	}
}

func TestInspectImageRejectsOversizedFile(t *testing.T) {
	fake := &inspectFixtureModel{text: "ok"}
	service, workspace := newInspectService(t, fake)
	service.maxBytes = 16
	if err := os.WriteFile(filepath.Join(workspace, "big.png"), append(testPNGBytes(t), make([]byte, 32)...), 0o600); err != nil {
		t.Fatal(err)
	}
	_, err := service.Inspect(context.Background(), InspectImageInput{Path: "big.png"})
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
				Model:   &inspectFixtureModel{text: "red pixel"},
				Files:   FileServiceConfig{WorkingDirectory: t.TempDir(), DeniedDirectories: []string{dataDir}},
				RunDirs: []string{filepath.Join(dataDir, "unused-runs"), runDir},
			})
			if err != nil {
				t.Fatal(err)
			}
			if _, err := service.Inspect(context.Background(), InspectImageInput{Path: shot}); err != nil {
				t.Fatalf("durable screenshot cannot be inspected: %v", err)
			}
			for _, path := range []string{privateImage, filepath.Join(runDir, "session", "run", "events.jsonl"), filepath.Join(shots, "..", "private.png")} {
				if _, err := service.Inspect(context.Background(), InspectImageInput{Path: path}); err == nil {
					t.Fatalf("app data read was allowed: %s", path)
				}
			}
			link := filepath.Join(shots, "shot-secret.png")
			if err := os.Symlink(privateImage, link); err != nil {
				t.Skipf("symlinks unavailable: %v", err)
			}
			if _, err := service.Inspect(context.Background(), InspectImageInput{Path: link}); err == nil {
				t.Fatal("screenshot symlink escaped into private app data")
			}
			// The original file tools must still deny even legitimate screenshots.
			if _, err := service.files.Read(context.Background(), ReadInput{Path: shot}); err == nil {
				t.Fatal("browser screenshot exception leaked into general file access")
			}
		})
	}
}

func TestInspectImagePassesURLToModel(t *testing.T) {
	fake := &inspectFixtureModel{text: "a red pixel"}
	service, _ := newInspectService(t, fake)

	output, err := service.Inspect(context.Background(), InspectImageInput{URL: "https://CDN.example/photos/shot.png#ignored"})
	if err != nil {
		t.Fatalf("Inspect URL: %v", err)
	}
	if output.Source != "https://cdn.example/photos/shot.png" || output.MIMEType != "image/png" || output.Description != "a red pixel" {
		t.Fatalf("output = %#v", output)
	}

	request := fake.lastRequest()
	if request == nil || len(request.Contents) != 1 || len(request.Contents[0].Parts) != 2 {
		t.Fatalf("contents = %#v", request)
	}
	imagePart := request.Contents[0].Parts[0]
	if imagePart.InlineData != nil || imagePart.FileData == nil ||
		imagePart.FileData.FileURI != "https://cdn.example/photos/shot.png" ||
		imagePart.FileData.MIMEType != "image/png" {
		t.Fatalf("image part = %#v", imagePart)
	}

	output, err = service.Inspect(context.Background(), InspectImageInput{URL: "https://cdn.example/media/token"})
	if err != nil {
		t.Fatalf("Inspect token URL: %v", err)
	}
	if output.MIMEType != "image/jpeg" {
		t.Fatalf("default mime = %q", output.MIMEType)
	}
}

func TestInspectImageReadsLocalMediaURI(t *testing.T) {
	const hash = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
	const uri = "tuka-media://" + hash
	pngBytes := testPNGBytes(t)
	fake := &inspectFixtureModel{text: "chart"}
	service, err := newInspectImageService(InspectImageConfig{
		Model: fake, ModelName: fake.Name(),
		Files:   FileServiceConfig{WorkingDirectory: t.TempDir()},
		Timeout: 5 * time.Second,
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
	output, err := service.Inspect(context.Background(), InspectImageInput{URL: uri})
	if err != nil {
		t.Fatal(err)
	}
	if output.Source != "/api/chat/media/"+hash {
		t.Fatalf("source = %q", output.Source)
	}
	imagePart := fake.lastRequest().Contents[0].Parts[0]
	if imagePart.InlineData == nil || imagePart.InlineData.MIMEType != "image/png" {
		t.Fatalf("model InlineData = %#v", imagePart.InlineData)
	}
}

func TestInspectImageUsesDefaultQuestionAndHonorsCancellation(t *testing.T) {
	fake := &inspectFixtureModel{text: "ok"}
	service, workspace := newInspectService(t, fake)
	if err := os.WriteFile(filepath.Join(workspace, "shot.png"), testPNGBytes(t), 0o600); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Inspect(context.Background(), InspectImageInput{Path: "shot.png"}); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(fake.lastRequest().Contents[0].Parts[1].Text, defaultInspectQuestion) {
		t.Fatalf("default question missing: %q", fake.lastRequest().Contents[0].Parts[1].Text)
	}

	ctx, cancel := context.WithCancel(context.Background())
	cancel()
	_, err := service.Inspect(ctx, InspectImageInput{Path: "shot.png"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorCancelled {
		t.Fatalf("cancel error = %v, code = %q", err, code)
	}
}

func TestInspectImageMapsEmptyAndModelErrors(t *testing.T) {
	workspace := t.TempDir()
	pngPath := filepath.Join(workspace, "shot.png")
	if err := os.WriteFile(pngPath, testPNGBytes(t), 0o600); err != nil {
		t.Fatal(err)
	}

	empty := &inspectFixtureModel{text: "   "}
	service, err := newInspectImageService(InspectImageConfig{
		Model: empty, ModelName: empty.Name(),
		Files: FileServiceConfig{WorkingDirectory: workspace},
	})
	if err != nil {
		t.Fatal(err)
	}
	_, err = service.Inspect(context.Background(), InspectImageInput{Path: "shot.png"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorUnavailable {
		t.Fatalf("empty error = %v, code = %q", err, code)
	}

	failing := &inspectFixtureModel{err: contracts.E(contracts.ErrRateLimited, "slow down", errors.New("429"))}
	service.model = failing
	_, err = service.Inspect(context.Background(), InspectImageInput{Path: "shot.png"})
	if code, ok := ErrorCodeOf(err); !ok || code != ErrorRateLimited {
		t.Fatalf("model error = %v, code = %q", err, code)
	}
}

func TestInspectImageToolHasStableSchema(t *testing.T) {
	workspace := t.TempDir()
	inspectTool, err := NewInspectImageTool(InspectImageConfig{
		Model:     &inspectFixtureModel{text: "ok"},
		ModelName: "inspect-fixture",
		Files:     FileServiceConfig{WorkingDirectory: workspace},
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
	if declaration.Description == "" || !strings.Contains(raw, `"path"`) || !strings.Contains(raw, `"url"`) ||
		!strings.Contains(raw, `"question"`) || strings.Contains(raw, "Authorization") || strings.Contains(raw, "api_key") {
		t.Fatalf("unstable or incomplete declaration: description=%q schema=%s", declaration.Description, raw)
	}
}
