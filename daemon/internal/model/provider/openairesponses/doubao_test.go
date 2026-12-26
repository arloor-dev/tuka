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
		{"whitespace", strings.Replace(normal, `"text":""`, `"text":"  \n"`, 1), "", true},
		{"missing-message-id", strings.Replace(normal, `"id":"msg",`, ``, 1), "", false},
		{"search-after-answer", normal, `{"type":"response.output_text.delta","item_id":"msg","output_index":5,"delta":"答案"}` + "\n\ndata: " + `{"type":"response.web_search_call.completed","item_id":"ws","output_index":4}`, false},
		{"sparse-search", normal, `{"type":"response.output_text.delta","item_id":"msg","output_index":5,"delta":""}` + "\n\ndata: " + `{"type":"response.web_search_call.completed","item_id":"ws","output_index":4}`, true},
		{"whitespace-delta-before-done", normal, `{"type":"response.output_text.delta","item_id":"msg","output_index":1,"delta":" "}` + "\n\ndata: " + `{"type":"response.output_text.done","item_id":"msg","output_index":1,"text":"答案"}`, false},
		{"item-done", normal, `{"type":"response.output_item.done","output_index":1,"item":` + strings.Replace(answer, `"answer"`, `"msg"`, 1) + `}`, false},
		{"refusal-item", normal, `{"type":"response.output_item.done","output_index":1,"item":{"id":"msg","type":"message","content":[{"type":"refusal","refusal":""}]}}`, false},
		{"ambiguous-index", normal, `{"type":"response.output_text.delta","item_id":"msg","output_index":0,"delta":"答案"}`, false},
		{"multi-search", strings.Replace(search, `"ws"`, `"ws0"`, 1) + "," + answer + "," + normal, "", true},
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
		{"multipart", search + "," + strings.Replace(answer, `"text":"答案"`, `"text":"答"},{"type":"output_text","text":"案"`, 1), `{"type":"response.output_text.done","item_id":"answer","output_index":1,"content_index":0,"text":"答"}`, false},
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
			if (tc.name == "multipart" || tc.name == "delta" || tc.name == "text-done" || tc.name == "part-done") && text != "答案" {
				t.Fatalf("lost text: %q", text)
			}
		})
	}
}
