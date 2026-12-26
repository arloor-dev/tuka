package subagentvision

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

type compactionThenRejectVisionModel struct {
	calls          int
	sawImages      []bool
	variant        genai.Backend
	emitCompaction bool
}

func (*compactionThenRejectVisionModel) Capabilities() adkmodel.Capabilities {
	return adkmodel.Capabilities{}
}

func (m *compactionThenRejectVisionModel) Name() string { return "stub-compaction-vision" }

func (m *compactionThenRejectVisionModel) GetGoogleLLMVariant() genai.Backend {
	return m.variant
}

func (m *compactionThenRejectVisionModel) GenerateContent(_ context.Context, req *adkmodel.LLMRequest, _ bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		m.calls++
		hasImg := requestHasEphemeralVision(req)
		m.sawImages = append(m.sawImages, hasImg)
		if m.emitCompaction && hasImg {
			// Synthetic lifecycle status event with empty parts must not block fallback retry.
			if !yield(&adkmodel.LLMResponse{
				Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
				Partial:        true,
				CustomMetadata: map[string]any{contracts.CompactionStatusMetadataKey: map[string]any{"status": "compacting"}},
			}, nil) {
				return
			}
		}
		if hasImg {
			yield(nil, contracts.E(contracts.ErrUnsupportedCapability, "text-only model rejects image", nil))
			return
		}
		yield(&adkmodel.LLMResponse{
			Content:      genai.NewContentFromText("fallback-ok", genai.RoleModel),
			TurnComplete: true,
		}, nil)
	}
}

type imageContext struct {
	agent.Context
	session, call string
	base          context.Context
}

func (c imageContext) UserID() string { return "user" }

func (c imageContext) AgentName() string { return "agent" }

func (c imageContext) SessionID() string { return c.session }

func (c imageContext) InvocationID() string { return "inv" }

func (c imageContext) FunctionCallID() string { return c.call }

func (c imageContext) Err() error {
	if c.base != nil {
		return c.base.Err()
	}
	return nil
}
func (c imageContext) Done() <-chan struct{} {
	if c.base != nil {
		return c.base.Done()
	}
	return nil
}
func (c imageContext) Value(key any) any { return c.base.Value(key) }

func source(t *testing.T, name string, w int) tools.ImageSourceData {
	t.Helper()
	data, err := os.ReadFile(writeTestPNG(t, t.TempDir(), name, w, 2))
	if err != nil {
		t.Fatal(err)
	}
	return tools.ImageSourceData{Data: data, Source: name, Label: name, MIMEType: "image/png"}
}

func imageRequest(ids ...string) *adkmodel.LLMRequest {
	c := &genai.Content{Role: genai.RoleUser}
	for _, id := range ids {
		c.Parts = append(c.Parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{ID: id, Name: "inspect_image", Response: map[string]any{"status": "queued"}}})
	}
	return &adkmodel.LLMRequest{Contents: []*genai.Content{genai.NewContentFromText("history", genai.RoleUser), c}}
}

func TestConcurrentInspectionOrderIsolationAndLifetime(t *testing.T) {
	b := NewImageBroker()
	ctx := imageContext{session: "a", call: "one"}
	other := imageContext{session: "b", call: "one"}
	a, c, d := source(t, "a.png", 2), source(t, "c.png", 3), source(t, "d.png", 4)
	var wg sync.WaitGroup
	for id, img := range map[string]tools.ImageSourceData{"one": a, "two": c, "duplicate": a} {
		wg.Go(func() {
			cc := ctx
			cc.call = id
			if _, err := b.Enqueue(cc, []tools.ImageSourceData{img}, id); err != nil {
				t.Error(err)
			}
		})
	}
	wg.Wait()
	third := ctx
	third.call = "three"
	if _, err := b.Enqueue(third, []tools.ImageSourceData{d}, ""); err == nil {
		t.Fatal("excess image silently accepted")
	}
	if got := b.Inject(other, imageRequest("one"), nil); len(got) != 0 {
		t.Fatal("cross-session leak")
	}
	req := imageRequest("two", "one", "duplicate")
	orig := req.Contents
	imgs := b.Inject(ctx, req, []PreparedImage{{Data: []byte("automatic")}})
	if len(imgs) != 2 || imgs[0].SourcePath != "c.png" || !strings.Contains(imgs[1].focus, "duplicate") || len(orig[1].Parts) != 3 {
		t.Fatal("order, deduplication or history mutation")
	}
	if got := b.Inject(ctx, req, nil); len(got) != 0 {
		t.Fatal("repeated injection")
	}
	rebuilt := imageRequest("two", "one", "duplicate")
	if len(b.Inject(ctx, rebuilt, nil)) != 2 {
		t.Fatal("lost images on rebuild")
	}
	wrapped := FallbackModel{Inner: &stubVisionModel{}, Images: b}
	for _, err := range wrapped.GenerateContent(t.Context(), rebuilt, false) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(b.pending) != 0 || len(b.Inject(ctx, imageRequest("one"), nil)) != 0 {
		t.Fatal("replayed image")
	}
	if _, err := b.Enqueue(third, []tools.ImageSourceData{d, c}, "next pair"); err != nil {
		t.Fatal(err)
	}
	if len(b.Inject(ctx, imageRequest("three"), nil)) != 2 {
		t.Fatal("second batch missing")
	}
	if _, err := b.AfterAgent(ctx); err != nil {
		t.Fatal(err)
	}
	if len(b.pending) != 0 {
		t.Fatal("run cleanup")
	}
}

type inspectAgainModel struct{ stubVisionModel }

func (*inspectAgainModel) GenerateContent(_ context.Context, _ *adkmodel.LLMRequest, stream bool) iter.Seq2[*adkmodel.LLMResponse, error] {
	return func(yield func(*adkmodel.LLMResponse, error) bool) {
		if stream && !yield(&adkmodel.LLMResponse{Partial: true}, nil) {
			return
		}
		call := &genai.FunctionCall{ID: "next", Name: "inspect_image"}
		yield(&adkmodel.LLMResponse{Content: &genai.Content{
			Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: call}},
		}}, nil)
	}
}

func TestConsecutiveInspections(t *testing.T) {
	first := []tools.ImageSourceData{source(t, "a.png", 2), source(t, "b.png", 3)}
	next := []tools.ImageSourceData{source(t, "c.png", 4), source(t, "d.png", 5)}
	for _, tc := range []struct {
		from, to int
		stream   bool
	}{
		{1, 1, true}, {1, 2, true}, {2, 1, false}, {2, 2, true},
	} {
		t.Run(fmt.Sprintf("%d_to_%d", tc.from, tc.to), func(t *testing.T) {
			b := NewImageBroker()
			ctx := imageContext{session: "chat", call: "first"}
			defer b.AfterAgent(ctx)
			if _, err := b.Enqueue(ctx, first[:tc.from], ""); err != nil {
				t.Fatal(err)
			}
			req := imageRequest(ctx.call)
			if got := b.Inject(ctx, req, nil); len(got) != tc.from {
				t.Fatalf("first request got %d images, want %d", len(got), tc.from)
			}
			wrapped := FallbackModel{Inner: &inspectAgainModel{}, Images: b}
			for resp, err := range wrapped.GenerateContent(t.Context(), req, tc.stream) {
				if err != nil {
					t.Fatal(err)
				}
				if resp.Partial {
					if len(b.pending) == 0 {
						t.Fatal("partial response released the active images")
					}
					continue
				}
				// ADK runs tools inside yield, before GenerateContent returns.
				ctx.call = resp.Content.Parts[0].FunctionCall.ID
				if _, err := b.Enqueue(ctx, next[:tc.to], ""); err != nil {
					t.Fatal(err)
				}
			}
			nextReq := imageRequest("next")
			if _, err := b.BeforeModel(ctx, nextReq); err != nil {
				t.Fatal(err)
			}
			var got [][]byte
			for _, part := range nextReq.Contents[len(nextReq.Contents)-1].Parts {
				if part.InlineData != nil {
					got = append(got, part.InlineData.Data)
				}
			}
			if len(got) != tc.to {
				t.Fatalf("next request got %d images, want %d", len(got), tc.to)
			}
			for i, img := range got {
				if !bytes.Equal(img, next[i].Data) {
					t.Fatalf("image %d does not match %s", i, next[i].Source)
				}
			}
		})
	}
}

func TestInspectionReleasedOnEarlyStreamExit(t *testing.T) {
	b := NewImageBroker()
	ctx := imageContext{session: "chat", call: "first"}
	if _, err := b.Enqueue(ctx, []tools.ImageSourceData{source(t, "a.png", 2)}, ""); err != nil {
		t.Fatal(err)
	}
	req := imageRequest(ctx.call)
	b.Inject(ctx, req, nil)
	wrapped := FallbackModel{Inner: &inspectAgainModel{}, Images: b}
	for resp, err := range wrapped.GenerateContent(t.Context(), req, true) {
		if err != nil || !resp.Partial {
			t.Fatalf("expected a partial response, got %v, %v", resp, err)
		}
		break
	}
	if len(b.pending) != 0 {
		t.Fatal("stopping on a partial response retained images")
	}
}

func TestBackgroundScreenshotsShareInspectionBudget(t *testing.T) {
	ctx := imageContext{session: "chat", call: "inspect"}
	root := t.TempDir()
	key := sha256.Sum256([]byte(ctx.UserID() + "\x00" + ctx.SessionID()))
	dir := filepath.Join(root, fmt.Sprintf("%x", key[:16]), "run", "screenshots")
	if err := os.MkdirAll(dir, 0700); err != nil {
		t.Fatal(err)
	}
	duplicate := writeTestPNG(t, dir, "shot-duplicate.png", 2, 2)
	selected := writeTestPNG(t, dir, "shot-selected.png", 3, 2)
	extra := writeTestPNG(t, dir, "shot-extra.png", 4, 2)
	b := NewImageBroker()
	b.RunDirs = []string{root}
	if _, err := b.Enqueue(ctx, []tools.ImageSourceData{source(t, "explicit.png", 2)}, "inspect first"); err != nil {
		t.Fatal(err)
	}
	req := imageRequest("inspect")
	b.Inject(ctx, req, nil)
	first := header(req)
	if first == nil || !strings.Contains(first.Text, "inspect first") {
		t.Fatal("missing explicit image")
	}
	notice := genai.NewContentFromText("background result", genai.RoleUser)
	req.Contents = append(req.Contents, notice)
	b.Fits = func(agent.Context, *adkmodel.LLMRequest) bool { return false }
	b.AttachScreenshots(ctx, req, []string{selected})
	if header(req) != first || req.Contents[2] != notice {
		t.Fatal("rejected candidate displaced the original inspection or text")
	}
	b.Fits = nil
	b.AttachScreenshots(ctx, req, []string{duplicate, selected, extra})
	b.AttachScreenshots(ctx, req, []string{extra})
	parts := req.Contents[2].Parts
	if len(notice.Parts) != 1 || len(parts) != 3 || !strings.Contains(parts[1].Text, "shot-selected.png") ||
		parts[2].InlineData == nil || header(req) != first {
		t.Fatal("expected the first distinct background image only, without mutating the notice")
	}
	b.finish(req, true)
	if len(b.pending) != 0 || len(b.disabled) != 1 {
		t.Fatal("combined request lost its original image lease")
	}
}

func TestInspectionFallbackAndBudget(t *testing.T) {
	b := NewImageBroker()
	ctx := imageContext{session: "a", call: "one"}
	active := "text"
	b.ModelName = func(agent.Context, string) string { return active }
	src := []tools.ImageSourceData{source(t, "shot.png", 2)}
	if _, err := b.Enqueue(ctx, src, ""); err != nil {
		t.Fatal(err)
	}
	req := imageRequest("one")
	b.Inject(ctx, req, nil)
	inner := &compactionThenRejectVisionModel{variant: genai.BackendVertexAI, emitCompaction: true}
	wrapped := FallbackModel{Inner: inner, Images: b}
	if wrapped.GetGoogleLLMVariant() != genai.BackendVertexAI {
		t.Fatal("backend identity lost")
	}
	for _, err := range wrapped.GenerateContent(t.Context(), req, true) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if inner.calls != 2 || !inner.sawImages[0] || inner.sawImages[1] {
		t.Fatal("bad retry")
	}
	if _, err := b.Enqueue(ctx, src, ""); err == nil {
		t.Fatal("disabled model")
	}
	active = "vision"
	if _, err := b.Enqueue(ctx, src, ""); err != nil {
		t.Fatal(err)
	}
	b.Fits = func(agent.Context, *adkmodel.LLMRequest) bool { return false }
	req = imageRequest("one")
	b.Inject(ctx, req, nil)
	if requestHasEphemeralVision(req) || len(b.pending) != 0 || !strings.Contains(req.Contents[1].Parts[1].Text, "budget") {
		t.Fatal("budget overflow")
	}
	if unsupportedImage(contracts.E(contracts.ErrUnsupportedCapability, "unsupported hosted search", nil)) {
		t.Fatal("unrelated failure misclassified")
	}
}

func TestPendingImagesReleasedOnCancel(t *testing.T) {
	base, cancel := context.WithCancel(t.Context())
	defer cancel()
	b := NewImageBroker()
	ctx := imageContext{session: "s", call: "a", base: base}
	if _, err := b.Enqueue(ctx, []tools.ImageSourceData{source(t, "shot.png", 2)}, ""); err != nil {
		t.Fatal(err)
	}
	cancel()
	for deadline := time.Now().Add(time.Second); time.Now().Before(deadline); {
		b.mu.Lock()
		remaining := len(b.pending)
		b.mu.Unlock()
		if remaining == 0 {
			return
		}
		time.Sleep(time.Millisecond)
	}
	t.Fatal("cancelled invocation retained image")
}

func TestStripTemporaryOnly(t *testing.T) {
	req := imageRequest("one")
	user := &genai.Part{InlineData: &genai.Blob{Data: []byte("attachment"), MIMEType: "image/png"}}
	req.Contents[0].Parts = append(req.Contents[0].Parts, user)
	InjectIntoRequest(req, []PreparedImage{{Data: []byte("temporary"), MIMEType: "image/png"}})
	stripped := stripEphemeralVision(req)
	if stripped.Contents[0].Parts[1] != user || requestHasEphemeralVision(stripped) || !requestHasEphemeralVision(req) {
		t.Fatal("fallback altered user attachment or original request")
	}
}
