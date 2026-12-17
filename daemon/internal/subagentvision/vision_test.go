package subagentvision

import (
	"bytes"
	"context"
	"image"
	"image/color"
	"image/png"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/tool/toolconfirmation"
	"google.golang.org/genai"
)

func writeTestPNG(t *testing.T, dir, name string, w, h int) string {
	t.Helper()
	img := image.NewRGBA(image.Rect(0, 0, w, h))
	for y := 0; y < h; y++ {
		for x := 0; x < w; x++ {
			img.SetRGBA(x, y, color.RGBA{
				R: uint8((x * 255) / max(1, w)),
				G: uint8((y * 255) / max(1, h)),
				B: 180,
				A: 255,
			})
		}
	}
	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		t.Fatalf("encode png: %v", err)
	}
	path := filepath.Join(dir, name)
	if err := os.WriteFile(path, buf.Bytes(), 0o600); err != nil {
		t.Fatalf("write png: %v", err)
	}
	return path
}

func TestPrepareImageDownscalesAndCropsWithGrid(t *testing.T) {
	dir := t.TempDir()
	path := writeTestPNG(t, dir, "retina.png", 3200, 1600)

	full, err := PrepareImage(path, PrepareOptions{
		MaxDim: 1600,
		Viewport: &ViewportMeta{
			Width:            1600,
			Height:           800,
			DevicePixelRatio: 2,
			CoordinateUnit:   "CSS viewport px",
			CoordinateMapped: true,
		},
	})
	if err != nil {
		t.Fatalf("PrepareImage full: %v", err)
	}
	if full.OrigWidth != 3200 || full.OrigHeight != 1600 {
		t.Fatalf("orig = %dx%d, want 3200x1600", full.OrigWidth, full.OrigHeight)
	}
	if full.SentWidth != 1600 || full.SentHeight != 800 {
		t.Fatalf("sent = %dx%d, want 1600x800", full.SentWidth, full.SentHeight)
	}
	if len(full.Data) == 0 || (full.MIMEType != "image/png" && full.MIMEType != "image/jpeg") {
		t.Fatalf("unexpected encoded output: len=%d mime=%q", len(full.Data), full.MIMEType)
	}

	cropRect := image.Rect(400, 200, 1000, 600)
	cropped, err := PrepareImage(path, PrepareOptions{
		CropRect: &cropRect,
		CropLogical: &CropMeta{
			HasLogical:    true,
			LogicalX:      200,
			LogicalY:      100,
			LogicalWidth:  300,
			LogicalHeight: 200,
			LogicalUnit:   "CSS viewport px",
		},
		DrawGrid: true,
	})
	if err != nil {
		t.Fatalf("PrepareImage crop: %v", err)
	}
	if cropped.SentWidth != 600 || cropped.SentHeight != 400 {
		t.Fatalf("crop sent = %dx%d, want 600x400", cropped.SentWidth, cropped.SentHeight)
	}
	if cropped.Crop == nil || !cropped.Crop.GridOverlay || cropped.Crop.LogicalX != 200 {
		t.Fatalf("unexpected crop meta: %+v", cropped.Crop)
	}
}

func TestPendingQueueDrainsOnceAndInjectDoesNotMutateOriginal(t *testing.T) {
	q := NewPendingQueue()
	q.Enqueue(PreparedImage{
		Data:       []byte{1, 2, 3},
		MIMEType:   "image/png",
		SourcePath: "/tmp/shot-1.png",
		OrigWidth:  1920,
		OrigHeight: 1080,
		SentWidth:  1600,
		SentHeight: 900,
		Viewport: &ViewportMeta{
			Width:            960,
			Height:           540,
			DevicePixelRatio: 2,
			CoordinateUnit:   "CSS viewport px",
			CoordinateMapped: true,
		},
	})

	drained := q.Drain()
	if len(drained) != 1 {
		t.Fatalf("first drain = %d, want 1", len(drained))
	}
	if second := q.Drain(); len(second) != 0 {
		t.Fatalf("second drain = %d, want 0 (ephemeral must be consumed once)", len(second))
	}

	origToolResp := &genai.Content{
		Role: genai.RoleUser,
		Parts: []*genai.Part{{
			FunctionResponse: &genai.FunctionResponse{
				ID:       "call-1",
				Name:     "agent_browser",
				Response: map[string]any{"exit_code": 0},
			},
		}},
	}
	req := &adkmodel.LLMRequest{Contents: []*genai.Content{origToolResp}}
	InjectIntoRequest(req, drained)

	if len(origToolResp.Parts) != 1 {
		t.Fatalf("original session content was mutated: parts=%d", len(origToolResp.Parts))
	}
	if len(req.Contents) != 1 {
		t.Fatalf("expected merge into trailing RoleUser content, got %d contents", len(req.Contents))
	}
	if len(req.Contents[0].Parts) != 3 {
		t.Fatalf("merged parts = %d, want 3 (function response + header + inline image)", len(req.Contents[0].Parts))
	}
	if !strings.Contains(req.Contents[0].Parts[1].Text, "viewport (CSS viewport px): 960x540") {
		t.Fatalf("unexpected header text: %q", req.Contents[0].Parts[1].Text)
	}
	if req.Contents[0].Parts[2].InlineData == nil || req.Contents[0].Parts[2].InlineData.MIMEType != "image/png" {
		t.Fatalf("missing inline image part: %+v", req.Contents[0].Parts[2])
	}
}

type stubVisionModel struct {
	calls        int
	sawImages    []bool
	rejectImages bool
}

func (*stubVisionModel) Capabilities() adkmodel.Capabilities { return adkmodel.Capabilities{} }

func (m *stubVisionModel) Name() string { return "stub" }

func (m *stubVisionModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		m.calls++
		hasImg := false
		for _, c := range req.Contents {
			if c == nil {
				continue
			}
			for _, p := range c.Parts {
				if p != nil && p.InlineData != nil {
					hasImg = true
				}
			}
		}
		m.sawImages = append(m.sawImages, hasImg)
		if m.rejectImages && hasImg {
			yield(nil, contracts.E(contracts.ErrUnsupportedCapability, "images unsupported", nil))
			return
		}
		yield(&adkmodel.LLMResponse{
			Content:      genai.NewContentFromText("ok", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

func TestFallbackModelStripsVisionAndDisablesQueueOnUnsupportedCapability(t *testing.T) {
	inner := &stubVisionModel{rejectImages: true}
	queue := NewPendingQueue()
	wrapped := &FallbackModel{Inner: inner, Queue: queue}

	req := &adkmodel.LLMRequest{
		Contents: []*genai.Content{genai.NewContentFromText("check page", genai.RoleUser)},
	}
	InjectIntoRequest(req, []PreparedImage{{
		Data:       []byte{1, 2, 3},
		MIMEType:   "image/png",
		SourcePath: "/tmp/shot-1.png",
		OrigWidth:  100,
		OrigHeight: 100,
		SentWidth:  100,
		SentHeight: 100,
	}})

	var gotText string
	for resp, err := range wrapped.GenerateContent(context.Background(), req, false) {
		if err != nil {
			t.Fatalf("unexpected fallback error: %v", err)
		}
		if resp != nil && resp.Content != nil && len(resp.Content.Parts) > 0 {
			gotText = resp.Content.Parts[0].Text
		}
	}
	if gotText != "ok" {
		t.Fatalf("gotText = %q, want ok", gotText)
	}
	if inner.calls != 2 {
		t.Fatalf("inner.calls = %d, want 2 (initial with image + retry without image)", inner.calls)
	}
	if !inner.sawImages[0] || inner.sawImages[1] {
		t.Fatalf("sawImages = %v, want [true false]", inner.sawImages)
	}
	if !queue.Disabled() {
		t.Fatal("expected queue to be disabled after ErrUnsupportedCapability")
	}
}

func (imageContext) ToolConfirmation() *toolconfirmation.ToolConfirmation { return nil }

func TestCropToolMapsViewportCoordinatesAndBlocksOutsideDir(t *testing.T) {
	dir := t.TempDir()
	shotPath := writeTestPNG(t, dir, "shot-1.png", 2000, 1000)

	outsideDir := t.TempDir()
	outsidePath := writeTestPNG(t, outsideDir, "secret.png", 100, 100)

	queue := NewPendingQueue()
	queue.RecordViewport(shotPath, ViewportMeta{
		Width:            1000,
		Height:           500,
		DevicePixelRatio: 2,
		CoordinateUnit:   "CSS viewport px",
		CoordinateMapped: true,
	})

	var saved []string
	cropTool, err := NewCropTool(dir, queue, func(p string) {
		saved = append(saved, p)
	})
	if err != nil {
		t.Fatalf("NewCropTool: %v", err)
	}

	runner, ok := cropTool.(interface {
		Run(agent.Context, any) (map[string]any, error)
	})
	if !ok {
		t.Fatal("crop tool is not runnable")
	}
	ctx := imageContext{base: t.Context()}
	args := map[string]any{"path": outsidePath, "x": 10, "y": 20, "width": 100, "height": 50}
	if _, err := runner.Run(ctx, args); err == nil || len(saved) != 0 {
		t.Fatal("expected outside screenshot path to be rejected")
	}
	args["path"] = shotPath
	result, err := runner.Run(ctx, args)
	if err != nil {
		t.Fatal(err)
	}
	if len(saved) != 1 || result["crop_path"] != saved[0] || result["coordinate_space"] != "CSS viewport px" {
		t.Fatalf("unexpected crop: %v, saved: %v", result, saved)
	}
	if w, h, err := ImageDimensions(saved[0]); err != nil || w != 200 || h != 100 {
		t.Fatalf("crop dimensions = %dx%d, want 200x100: %v", w, h, err)
	}
}

func TestPendingQueueViewportLookupResolvesSymlinks(t *testing.T) {
	realDir := t.TempDir()
	shotPath := writeTestPNG(t, realDir, "shot-1.png", 1840, 1836)

	linkParent := t.TempDir()
	linkDir := filepath.Join(linkParent, "alias-shots")
	if err := os.Symlink(realDir, linkDir); err != nil {
		t.Skipf("symlink unsupported on this platform: %v", err)
	}
	symlinkedShot := filepath.Join(linkDir, "shot-1.png")

	q := NewPendingQueue()
	want := ViewportMeta{
		Width:            920,
		Height:           918,
		DevicePixelRatio: 2,
		CoordinateUnit:   "CSS viewport px",
		CoordinateMapped: true,
	}
	// Record via symlink path, look up via resolved canonical path (mirrors macOS /var -> /private/var).
	q.RecordViewport(symlinkedShot, want)
	resolved, err := resolveScreenshotInDir(symlinkedShot, linkDir)
	if err != nil {
		t.Fatalf("resolveScreenshotInDir: %v", err)
	}
	got, ok := q.ViewportFor(resolved)
	if !ok {
		t.Fatalf("ViewportFor(%q) missed after recording symlinked %q (real=%q)", resolved, symlinkedShot, shotPath)
	}
	if got.Width != want.Width || got.Height != want.Height || got.DevicePixelRatio != want.DevicePixelRatio {
		t.Fatalf("got %+v, want %+v", got, want)
	}
}
