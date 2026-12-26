package openairesponses

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
)

func TestDoubaoEmptyTerminalMessage(t *testing.T) {
	const search = `{"id":"ws","type":"web_search_call","status":"completed","action":{"type":"search","query":"test"}}`
	const empty = `{"id":"msg","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"","annotations":[{"type":"url_citation","url":"https://example.org/1","summary":"完整摘要"}]}]}`
	const answer = `{"id":"answer","type":"message","status":"completed","role":"assistant","content":[{"type":"output_text","text":"答案"}]}`
	const call = `{"id":"fc","type":"function_call","name":"web_fetch","call_id":"c1","arguments":"{}","status":"completed"}`
	const normal = search + "," + empty
	for _, tc := range []struct {
		name, output, extra string
		want                bool
	}{
		{"empty", normal, "", true},
		{"progress", answer + "," + normal, "", true},
		{"other-source", normal, "", false},
		{"no-search", empty, "", false},
		{"no-terminal-message", search, "", false},
		{"answered", search + "," + answer, "", false},
		{"answer-before-empty", search + "," + answer + "," + empty, "", false},
		{"function", search + "," + call + "," + empty, "", false},
		{"incomplete-search", strings.Replace(normal, "completed", "incomplete", 1), "", false},
		{"incomplete-response", normal, "", false},
		{"refusal", strings.Replace(normal, "output_text", "refusal", 1), "", false},
		{"missing-text", strings.Replace(normal, `"text":"",`, "", 1), "", false},
		{"invalid-url", strings.Replace(normal, "https://", "file://", 1), "", false},
		{"delta", normal, `{"type":"response.output_text.delta","item_id":"msg","output_index":1,"delta":"答案"}`, false},
		{"text-done", normal, `{"type":"response.output_text.done","item_id":"msg","output_index":1,"text":"答案"}`, false},
		{"part-done", normal, `{"type":"response.content_part.done","item_id":"msg","output_index":1,"part":{"type":"output_text","text":"答案"}}`, false},
		{"refusal-done", normal, `{"type":"response.refusal.done","item_id":"msg","output_index":1}`, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			source := "doubao"
			if tc.name == "other-source" {
				source = "search_engine"
			}
			var tools model.CatalogTools
			if err := json.Unmarshal(fmt.Appendf(nil, `[{"type":"web_search","sources":["%s"]}]`, source), &tools); err != nil {
				t.Fatal(err)
			}
			var body strings.Builder
			if tc.extra != "" {
				fmt.Fprintf(&body, "data: %s\n\n", tc.extra)
			}
			status := "completed"
			if tc.name == "incomplete-response" {
				status = "incomplete"
			}
			fmt.Fprintf(&body, `data: {"type":"response.%s","response":{"id":"resp","status":"%s","output":[%s]}}`+"\n\n", status, status, tc.output)
			profile := ThirdPartyResponsesProfile(testConnection)
			b := mustBackend(t, Config{Profile: &profile, Model: "fixture", BaseURL: "https://example.org", CatalogURL: "https://example.org/models",
				APIKey: func(context.Context) (string, error) { return "fixture", nil }})
			r := &http.Response{Body: io.NopCloser(strings.NewReader(body.String()))}
			var text string
			var done *model.StreamEvent
			for event, err := range b.decodeWithNotices(t.Context(), func() {}, r, "", "", "", false, false, nil, tools) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Type == model.EventTextDelta {
					text += event.Delta
				}
				if event.Type == model.EventResponseDone {
					done = &event
				}
			}
			if done == nil || (len(done.SearchContinuation) > 0) != tc.want {
				t.Fatalf("unexpected continuation: want %v", tc.want)
			}
			if tc.want {
				out, _ := json.Marshal(done)
				if strings.Contains(string(out), "完整摘要") || !strings.Contains(string(done.SearchContinuation), "完整摘要") {
					t.Fatal("summary must be transient")
				}
			}
			if (tc.name == "delta" || tc.name == "text-done" || tc.name == "part-done") && text != "答案" {
				t.Fatalf("lost text: %q", text)
			}
		})
	}
}
