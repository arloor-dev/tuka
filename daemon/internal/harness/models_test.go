package harness

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/subagentvision"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

func TestGeminiSubagentReplaysToolSignatures(t *testing.T) {
	for _, mode := range []struct {
		name     string
		aiStudio bool
	}{{"Vertex AI", false}, {"AI Studio", true}} {
		t.Run(mode.name, func(t *testing.T) {
			ctx := context.Background()
			server := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				var req struct {
					Contents []*genai.Content `json:"contents"`
				}
				if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
					t.Errorf("decode Gemini request: %v", err)
					http.Error(w, "invalid request", http.StatusBadRequest)
					return
				}
				signedCalls := []struct {
					name      string
					signature string
				}{{"agent_browser", "first"}, {"crop_screenshot", "second"}}
				for step := 0; step < len(req.Contents)/2 && step < len(signedCalls); step++ {
					parts := req.Contents[step*2+1].Parts
					want := signedCalls[step]
					if len(parts) == 0 || parts[0].FunctionCall == nil || parts[0].FunctionCall.Name != want.name ||
						string(parts[0].ThoughtSignature) != want.signature {
						t.Errorf("step %d: missing %q signature on %s", step+1, want.signature, want.name)
						http.Error(w, "missing thought_signature", http.StatusBadRequest)
						return
					}
				}
				var parts string
				switch len(req.Contents) {
				case 1:
					parts = `{"functionCall":{"id":"shot","name":"agent_browser","args":{"args":["screenshot"]}},"thoughtSignature":"Zmlyc3Q="},{"functionCall":{"id":"snap","name":"agent_browser","args":{"args":["snapshot"]}}}`
				case 3:
					modelParts := req.Contents[1].Parts
					userParts := req.Contents[2].Parts
					if len(modelParts) != 2 || modelParts[1].FunctionCall == nil || modelParts[1].FunctionCall.ID != "snap" ||
						len(modelParts[1].ThoughtSignature) != 0 ||
						len(userParts) != 4 || userParts[0].FunctionResponse == nil || userParts[0].FunctionResponse.ID != "shot" ||
						userParts[1].FunctionResponse == nil || userParts[1].FunctionResponse.ID != "snap" || userParts[3].InlineData == nil {
						t.Error("parallel calls or screenshot missing from tool continuation")
					}
					parts = `{"functionCall":{"id":"crop","name":"crop_screenshot","args":{}},"thoughtSignature":"c2Vjb25k"}`
				case 5:
					parts = `{"text":"Done"}`
				default:
					t.Errorf("unexpected history length: %d", len(req.Contents))
					http.Error(w, "invalid history", http.StatusBadRequest)
					return
				}
				w.Header().Set("Content-Type", "text/event-stream")
				fmt.Fprintf(w, "data: {\"responseId\":\"step-%d\",\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[%s]},\"finishReason\":\"STOP\"}]}\n\n", len(req.Contents), parts)
			}))
			defer server.Close()

			stack, err := buildModelStack(ctx, ModelConfig{
				Provider: ProviderGemini, Model: gemini.DefaultModel, GeminiAIStudio: mode.aiStudio,
				BaseURL: server.URL, APIKey: "test-key",
			}, server.Client(), nil, slog.Default())
			if err != nil {
				t.Fatal(err)
			}
			req := &adkmodel.LLMRequest{
				Contents: []*genai.Content{genai.NewContentFromText("Take a screenshot.", genai.RoleUser)},
			}
			for step := range 3 {
				// Screenshots are injected into the outgoing request while the session
				// retains just the model's tool calls and the tool results.
				outgoing := *req
				if step == 1 {
					outgoing.Contents = append([]*genai.Content(nil), req.Contents...)
					subagentvision.InjectIntoRequest(&outgoing, []subagentvision.PreparedImage{{Data: []byte("image"), MIMEType: "image/png"}})
				}
				var result *genai.Content
				for response, err := range stack.SubagentLLM.GenerateContent(ctx, &outgoing, false) {
					if err != nil {
						t.Fatalf("step %d: %v", step+1, err)
					}
					result = response.Content
				}
				if step == 2 {
					if result == nil || len(result.Parts) != 1 || result.Parts[0].Text != "Done" {
						t.Fatalf("final response = %v, want Done", result)
					}
					break
				}
				if result == nil {
					t.Fatalf("step %d: missing model response", step+1)
				}
				replies := &genai.Content{Role: genai.RoleUser}
				for _, part := range result.Parts {
					if call := part.FunctionCall; call != nil {
						replies.Parts = append(replies.Parts, &genai.Part{FunctionResponse: &genai.FunctionResponse{
							ID: call.ID, Name: call.Name, Response: map[string]any{"output": "ok"},
						}})
					}
				}
				req.Contents = append(req.Contents, result, replies)
			}
		})
	}
}

func TestNativeCompactionConfigUsesTailRetentionOnly(t *testing.T) {
	retention := 10
	cfg, err := nativeCompactionConfig(ModelConfig{
		EnableLocalCompaction: true,
		MaxInputTokens:        500_000,
		TriggerRatio:          0.80,
		EventRetentionSize:    &retention,
	})
	if err != nil {
		t.Fatal(err)
	}
	if cfg == nil {
		t.Fatal("compaction config is nil")
	}
	if cfg.TokenThreshold != 400_000 {
		t.Fatalf("TokenThreshold = %d, want 400000", cfg.TokenThreshold)
	}
	if cfg.EventRetentionSize != 10 {
		t.Fatalf("EventRetentionSize = %d, want 10", cfg.EventRetentionSize)
	}
	if cfg.CompactionInterval != 0 || cfg.OverlapSize != 0 {
		t.Fatalf("sliding window unexpectedly enabled: interval=%d overlap=%d", cfg.CompactionInterval, cfg.OverlapSize)
	}
	if cfg.Summarizer != nil {
		t.Fatal("Summarizer should be nil so the runner installs the official LLMSummarizer")
	}
}

func TestNativeCompactionConfigDisabled(t *testing.T) {
	cfg, err := nativeCompactionConfig(ModelConfig{MaxInputTokens: 500_000, EnableLocalCompaction: false})
	if err != nil {
		t.Fatal(err)
	}
	if cfg != nil {
		t.Fatalf("disabled compaction = %#v, want nil", cfg)
	}
}

func TestNativeCompactionConfigRejectsZeroRetention(t *testing.T) {
	retention := 0
	if _, err := nativeCompactionConfig(ModelConfig{
		EnableLocalCompaction: true,
		MaxInputTokens:        270_000,
		EventRetentionSize:    &retention,
	}); err == nil {
		t.Fatal("zero EventRetentionSize unexpectedly accepted")
	}
}
