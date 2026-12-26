package adkbridge

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"net/http/httptest"
	"reflect"
	"strings"
	"sync/atomic"
	"testing"

	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/tuka/compactionbridge"
	"google.golang.org/genai"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/contextusage"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
)

func TestDoubaoSearchContinuation(t *testing.T) {
	// 超过历史来源的 16 KiB 限制，且同一网址有不同摘要，不能截断、去重丢失或写入历史。
	var refs []map[string]string
	for i := range 8 {
		refs = append(refs, map[string]string{
			"type": "url_citation", "url": fmt.Sprintf("https://example.org/%d", i%7),
			"title": "来源", "summary": strings.Repeat("长摘要", 900) + fmt.Sprintf("末尾%d\n<&>", i),
		})
	}
	annotations, _ := json.Marshal(refs)
	for _, tc := range []struct {
		name     string
		stream   bool
		failures int
		tool     bool
	}{
		{"stream", true, 1, false},
		{"tool", false, 1, true},
		{"twice", true, 2, false},
		{"exhausted", false, 3, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			type wire struct {
				Input  []json.RawMessage `json:"input"`
				Tools  json.RawMessage   `json:"tools"`
				Key    string            `json:"prompt_cache_key"`
				Choice string            `json:"tool_choice"`
			}
			var calls atomic.Int32
			requests := make(chan wire, 5)
			srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
				n := int(calls.Add(1))
				var in wire
				if err := json.NewDecoder(r.Body).Decode(&in); err != nil || n > 4 {
					t.Errorf("unexpected request %d: %v", n, err)
					http.Error(w, "invalid request", 400)
					return
				}
				requests <- in
				w.Header().Set("Content-Type", "text/event-stream")
				output := `[{"id":"answer","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"正文","annotations":[{"type":"url_citation","url":"https://example.org/0","start_index":0,"end_index":2}]}]}]`
				if n <= tc.failures {
					fmt.Fprintf(w, "data: {\"type\":\"response.web_search_call.completed\",\"output_index\":1,\"item_id\":\"ws%d\"}\n\n", n)
					output = fmt.Sprintf(`[
						{"type":"message","role":"assistant","id":"m%d","status":"completed","content":[{"type":"output_text","text":"进度"}]},
						{"type":"web_search_call","id":"ws%d","status":"completed","action":{"type":"search","query":"模型"}},
						{"type":"message","role":"assistant","id":"end%d","status":"completed","content":[{"type":"output_text","text":"","annotations":%s}]}
					]`, n, n, n, annotations)
				} else if tc.tool && n == tc.failures+1 {
					output = `[{"type":"function_call","id":"fn","call_id":"call1","status":"completed","name":"web_fetch","arguments":"{}"}]`
				}
				fmt.Fprintf(w, "data: "+`{"type":"response.completed","response":{"id":"resp%d","status":"completed","error":null,"incomplete_details":null,"output":%s,"usage":{"input_tokens":100,"output_tokens":7,"total_tokens":107,"input_tokens_details":{"cached_tokens":80}}}}`+"\n\n", n, strings.ReplaceAll(output, "\n", ""))
			}))
			defer srv.Close()
			profile := openairesponses.ThirdPartyResponsesProfile("responses-0123456789abcdef0123456789abcdef")
			backend, err := openairesponses.New(openairesponses.Config{
				Profile: &profile, BaseURL: srv.URL, CatalogURL: srv.URL + "/catalog", Model: "test",
				APIKey: func(context.Context) (string, error) { return "fixture", nil }, HTTPClient: srv.Client(),
			})
			if err != nil {
				t.Fatal(err)
			}
			var tools tukamodel.CatalogTools
			if err := json.Unmarshal([]byte(`[{"type":"web_search","sources":["doubao"]}]`), &tools); err != nil {
				t.Fatal(err)
			}
			b := &Bridge{Role: "main", Backend: backend, DefaultModel: "test", HostedTools: tools, Thinking: tukamodel.ThinkingRequest{PreserveItems: true}}
			ctx := WithPromptCacheKey(t.Context(), "stable")
			req := &model.LLMRequest{Config: &genai.GenerateContentConfig{
				SystemInstruction: genai.NewContentFromText("stable system", genai.RoleUser),
				Tools:             []*genai.Tool{{FunctionDeclarations: []*genai.FunctionDeclaration{{Name: "web_fetch", ParametersJsonSchema: map[string]any{"type": "object"}}}}},
			}, Contents: []*genai.Content{genai.NewContentFromText("搜索", genai.RoleUser)}}
			var final *model.LLMResponse
			var runErr error
			for resp, err := range b.GenerateContent(ctx, req, tc.stream) {
				if err != nil {
					runErr = err
					break
				}
				if !resp.Partial {
					if final != nil {
						t.Fatal("multiple final events")
					}
					final = resp
				}
			}
			count := int(calls.Load())
			if len(req.Contents) != 1 || count != min(tc.failures+1, 3) {
				t.Fatalf("calls=%d history=%d err=%v", count, len(req.Contents), runErr)
			}
			first := <-requests
			if first.Key != "stable" || len(first.Input) != 2 || !bytes.Contains(first.Tools, []byte("web_fetch")) {
				t.Fatal("invalid baseline")
			}
			prev := first
			for i := 1; i < count; i++ {
				next := <-requests
				if next.Key != first.Key || next.Choice != "" || !bytes.Equal(next.Tools, first.Tools) || len(next.Input) != len(prev.Input)+4 || !reflect.DeepEqual(next.Input[:len(prev.Input)], prev.Input) {
					t.Fatal("changed cache prefix or tool settings")
				}
				tail := next.Input[len(prev.Input):]
				if !bytes.Contains(tail[1], []byte("web_search_call")) || !bytes.Contains(tail[3], []byte(compactionbridge.ContinuationPrompt)) {
					t.Fatal("missing replay or continuation")
				}
				var msg struct{ Content []struct{ Text string } }
				if json.Unmarshal(tail[2], &msg) != nil || len(msg.Content) != 1 {
					t.Fatal("missing source note")
				}
				var got []struct{ Summary string }
				if json.Unmarshal([]byte(strings.TrimPrefix(msg.Content[0].Text, searchSourcesPrefix)), &got) != nil || len(got) != len(refs) {
					t.Fatal("missing summaries")
				}
				for j, ref := range refs {
					if got[j].Summary != ref["summary"] {
						t.Fatalf("truncated summary %d", j)
					}
				}
				prev = next
			}
			if tc.failures == 3 {
				if final != nil || contracts.CodeOf(runErr) != contracts.ErrProviderProtocol {
					t.Fatalf("expected bounded error: %v", runErr)
				}
				return
			}
			if runErr != nil || final == nil || !final.TurnComplete || len(final.Content.Parts) != count {
				t.Fatalf("invalid final response: %v", runErr)
			}
			if final.UsageMetadata.TotalTokenCount != int32(107*count) || final.UsageMetadata.CachedContentTokenCount != int32(80*count) || len(StoredSearchSources(final.Content)) != 7 {
				t.Fatal("missing usage or sources")
			}
			last := final.Content.Parts[count-1]
			req.Contents = append(req.Contents, final.Content)
			if tc.tool {
				if last.FunctionCall == nil || last.FunctionCall.ID != "call1" {
					t.Fatal("lost function call")
				}
				req.Contents = append(req.Contents, &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "call1", Name: "web_fetch", Response: map[string]any{"ok": true}}}}})
			} else {
				if last.Text != "正文" || final.CitationMetadata == nil || final.CitationMetadata.Citations[0].StartIndex != int32(2*tc.failures) {
					t.Fatal("lost answer or incorrect citation offset")
				}
				req.Contents = append(req.Contents, genai.NewContentFromText("下一问", genai.RoleUser))
			}
			for _, err := range b.GenerateContent(ctx, req, tc.stream) {
				if err != nil {
					t.Fatal(err)
				}
			}
			next := <-requests
			data, _ := json.Marshal(next.Input)
			if !reflect.DeepEqual(next.Input[:2], first.Input) || next.Key != first.Key || !bytes.Equal(first.Tools, next.Tools) || bytes.Contains(data, []byte("长摘要")) || bytes.Contains(data, []byte(compactionbridge.ContinuationPrompt)) || bytes.Count(data, []byte("进度")) != tc.failures || bytes.Count(data, []byte("web_search_call")) != tc.failures {
				t.Fatal("temporary context persisted or replay duplicated")
			}
		})
	}
}

func TestSearchContinuationBudgetAndCancellation(t *testing.T) {
	b := &Bridge{Backend: &recordingBackend{}, ContextEstimator: &contextusage.Estimator{}}
	var s searchContinuation
	event := tukamodel.StreamEvent{SearchContinuation: json.RawMessage(`[{"summary":"full"}]`)}
	if err := s.advance(t.Context(), b, &tukamodel.Request{}, 1, nil, event, contracts.TokenUsage{}); contracts.CodeOf(err) != contracts.ErrBudgetExceeded {
		t.Fatalf("budget: %v", err)
	}
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	if err := s.advance(ctx, b, &tukamodel.Request{}, 0, nil, event, contracts.TokenUsage{}); err == nil {
		t.Fatal("continued after cancellation")
	}
}
