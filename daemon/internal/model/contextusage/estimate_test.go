package contextusage

import (
	"encoding/json"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
)

func TestEstimateCalibrationAndIsolation(t *testing.T) {
	var e, other Estimator
	req := model.Request{Model: "alias", Messages: []model.Message{{Role: "user", Content: "hello world"}}}
	base := e.Measure(t.Context(), req)
	for _, delta := range []int{7, 200_000, 15, 9} {
		e.Observe(base, "v1", int64(base.Local+delta))
	}
	if got := e.Measure(t.Context(), req); got.Input != base.Local+9 || got.Local != base.Local {
		t.Fatalf("calibrated estimate = %+v, base = %+v", got, base)
	}
	alternate := req
	alternate.Model = "different"
	if got := e.Measure(t.Context(), alternate); got.Input != got.Local {
		t.Fatal("calibration leaked across models")
	}
	alternate = req
	alternate.HostedTools = []model.HostedToolDefinition{{Type: model.HostedToolWebSearch}}
	if got := e.Measure(t.Context(), alternate); got.Input != got.Local || got.Input <= base.Local {
		t.Fatal("tools were not counted or isolated")
	}
	if got := other.Measure(t.Context(), req); got.Input != base.Local {
		t.Fatal("calibration leaked across backends")
	}
	e.Observe(e.Measure(t.Context(), req), "v2", 0) // even an unusable sample can identify a model change
	if got := e.Measure(t.Context(), req); got.Input != base.Local {
		t.Fatal("calibration survived a model version change")
	}
	for range 3 {
		e.Observe(e.Measure(t.Context(), req), "v2", int64(base.Local+5))
	}
	e.Observe(base, "v1", int64(base.Local+9))
	if got := e.Measure(t.Context(), req); got.Input != base.Local+5 {
		t.Fatal("a stale response evicted current-version calibration")
	}
}

func TestEstimateCountsToolReplayButNotAttachmentPayloads(t *testing.T) {
	var e Estimator
	req := model.Request{Model: "test", Messages: []model.Message{
		{Role: "system", Content: "instructions"},
		{Role: "assistant", ToolCalls: []model.ToolCall{{ID: "result", Name: "lookup", Arguments: json.RawMessage(`{"query":"one"}`)}}},
		{Role: "tool", ToolCallID: "result", Content: `{"data":"short"}`},
	}}
	small := e.Measure(t.Context(), req)
	req.Messages[2].Content = strings.Repeat("actual tool result 中文", 500)
	large := e.Measure(t.Context(), req)
	if large.Local <= small.Local {
		t.Fatal("large tool result did not change estimate")
	}
	req.Messages[2].Content = `{"data":"short"}`
	req.Messages[2].ToolMedia = []model.ToolMedia{{MIMEType: "image/png", Data: make([]byte, 40000)}, {MIMEType: "application/pdf", URL: strings.Repeat("x", 40000)}}
	toolMedia := e.Measure(t.Context(), req)
	if toolMedia.Local != small.Local || toolMedia.Reserve-small.Reserve != 2048+8192 || toolMedia.calibratable {
		t.Fatalf("tool result media: %+v", toolMedia)
	}
	req.Messages[2].ToolMedia = nil
	req.Messages = append(req.Messages, model.Message{
		Role: "user", Images: []model.ImageInput{{URL: strings.Repeat("a", 40000)}},
		Files:    []model.FileInput{{URL: strings.Repeat("b", 40000)}},
		RawItems: json.RawMessage(`[{"encrypted_content":"` + strings.Repeat("c", 40000) + `"}]`),
	})
	media := e.Measure(t.Context(), req)
	if media.Local-small.Local > 10 || media.Reserve < 10000 || media.calibratable {
		t.Fatalf("media estimate = %+v, base = %+v", media, small)
	}
	for range 3 {
		e.Observe(media, "v1", int64(media.Local+10))
	}
	if got := e.Measure(t.Context(), req); got.Input != got.Local {
		t.Fatal("opaque input affected calibration")
	}
}
