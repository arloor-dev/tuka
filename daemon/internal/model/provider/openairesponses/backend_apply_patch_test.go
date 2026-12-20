package openairesponses

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"net/http/httptest"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/adkbridge"
	webtools "github.com/arloor/tuka/daemon/internal/tools"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestOAuthApplyPatchRunsAndReplaysInBoundWorkspace(t *testing.T) {
	fallback, project, secondary := t.TempDir(), t.TempDir(), t.TempDir()
	if err := os.WriteFile(filepath.Join(project, "existing.txt"), []byte("old\nsection\nold\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	const first = "*** Begin Patch\n*** Add File: hello.txt\n"
	// A context-only first hunk narrows the search to the second "old" line.
	// The grammar also allows this first hunk to omit its @@ marker.
	const second = "+你好\n+\n*** Update File: existing.txt\n section\n@@\n-old\n+new\n*** End Patch"
	const patch = first + second
	var requests atomic.Int32
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		var req struct {
			Tools []map[string]any `json:"tools"`
			Input []map[string]any `json:"input"`
		}
		if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
			t.Error(err)
			w.WriteHeader(http.StatusBadRequest)
			return
		}
		if !slices.ContainsFunc(req.Tools, func(tool map[string]any) bool {
			format, _ := tool["format"].(map[string]any)
			definition, _ := format["definition"].(string)
			description, _ := tool["description"].(string)
			const upstreamGrammarSHA256 = "d6367f4826ed608c424b0a308f3d6163527df63c22513d089b91863552f8bfeb"
			const upstreamDescription = "The `apply_patch` tool can be used to edit files. This is a FREEFORM tool, so do not wrap the patch in JSON."
			return tool["name"] == "apply_patch" && tool["type"] == "custom" && tool["parameters"] == nil &&
				description == upstreamDescription &&
				format["type"] == "grammar" && format["syntax"] == "lark" &&
				fmt.Sprintf("%x", sha256.Sum256([]byte(definition))) == upstreamGrammarSHA256
		}) {
			t.Errorf("missing Codex-style custom tool: %v", req.Tools)
		}
		w.Header().Set("Content-Type", "text/event-stream")
		emit := func(typ string, fields map[string]any) {
			fields["type"] = typ
			data, err := json.Marshal(fields)
			if err != nil {
				t.Error(err)
				return
			}
			_, _ = fmt.Fprintf(w, "data: %s\n\n", data)
		}
		switch requests.Add(1) {
		case 1:
			item := map[string]any{"type": "custom_tool_call", "name": codexApplyPatchName, "id": "ctc_patch", "call_id": "call_patch", "input": ""}
			emit("response.output_item.added", map[string]any{"output_index": 0, "item": item})
			for _, delta := range []string{first, second} {
				emit("response.custom_tool_call_input.delta", map[string]any{"output_index": 0, "item_id": "ctc_patch", "delta": delta})
			}
			emit("response.custom_tool_call_input.done", map[string]any{"output_index": 0, "item_id": "ctc_patch", "input": patch})
			emit("response.output_item.done", map[string]any{"output_index": 0, "item": item})
			item["input"] = patch
			emit("response.completed", map[string]any{"response": map[string]any{"id": "resp_patch", "status": "completed", "output": []any{item}}})
		case 2:
			if len(req.Input) < 2 {
				t.Errorf("missing patch replay: %v", req.Input)
				return
			}
			call, result := req.Input[len(req.Input)-2], req.Input[len(req.Input)-1]
			if call["type"] != "custom_tool_call" || call["call_id"] != "call_patch" || call["input"] != patch ||
				result["type"] != "custom_tool_call_output" || result["call_id"] != "call_patch" {
				t.Errorf("wrong replay: call=%v output=%v", call, result)
			}
			text, _ := result["output"].(string)
			if !strings.HasPrefix(text, "Exit code: 0\nWall time: ") || !strings.HasSuffix(text, "\nOutput:\nSuccess. Updated the following files:\nA hello.txt\nM existing.txt\n") {
				t.Errorf("wrong patch result: %q", text)
			}
			emit("response.completed", map[string]any{"response": map[string]any{"id": "resp_done", "status": "completed", "output": []any{}}})
		default:
			t.Error("unexpected extra request")
		}
	}))
	defer srv.Close()
	profile := OpenAIOAuthProfile()
	backend, err := New(Config{BaseURL: srv.URL, Profile: &profile, APIKey: func(context.Context) (string, error) { return "test", nil }})
	if err != nil {
		t.Fatal(err)
	}
	tools, err := webtools.NewFileTools(webtools.FileServiceConfig{WorkingDirectory: fallback, EnableApplyPatch: true})
	if err != nil {
		t.Fatal(err)
	}
	root, err := agentapp.New(agentapp.Config{Model: &adkbridge.Bridge{Backend: backend, DefaultModel: DefaultModel}, Tools: tools})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "patch", Agent: root, SessionService: session.InMemoryService(), AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	for _, err := range r.Run(t.Context(), "user", "work", genai.NewContentFromText("Create hello.txt", genai.RoleUser), agent.RunConfig{}, runner.WithStateDelta(map[string]any{workspace.RootsKey: []string{project, secondary}})) {
		if err != nil {
			t.Fatal(err)
		}
	}
	if got := requests.Load(); got != 2 {
		t.Fatalf("got %d requests, want patch call and continuation", got)
	}
	if raw, err := os.ReadFile(filepath.Join(project, "hello.txt")); err != nil || string(raw) != "你好\n\n" {
		t.Fatalf("bound workspace file = %q, %v", raw, err)
	}
	if raw, err := os.ReadFile(filepath.Join(project, "existing.txt")); err != nil || string(raw) != "old\nsection\nnew\n" {
		t.Fatalf("context-only hunk did not narrow the update: %q, %v", raw, err)
	}
	for _, otherRoot := range []string{fallback, secondary} {
		if _, err := os.Stat(filepath.Join(otherRoot, "hello.txt")); !os.IsNotExist(err) {
			t.Fatalf("patch wrote into non-primary root %q: %v", otherRoot, err)
		}
	}
}

func TestCodexApplyPatchResultText(t *testing.T) {
	for input, want := range map[string]string{
		`{"error":"apply_patch: invalid_argument: apply_patch verification failed: invalid patch"}`: "apply_patch verification failed: invalid patch",
		`{"error":"Exit code: 1\nOutput:\nNo files were modified.","changes":[]}`:                   "Exit code: 1\nOutput:\nNo files were modified.",
		`{"error":"aborted by user"}`: "aborted by user",
		`already plain text`:          "already plain text",
	} {
		if got := codexApplyPatchResultText(input); got != want {
			t.Errorf("codexApplyPatchResultText(%s) = %q; want %q", input, got, want)
		}
	}
}

func TestAPIKeyDoesNotAdvertiseApplyPatchButReplaysOldFunctionHistory(t *testing.T) {
	backend, err := New(Config{APIKey: func(context.Context) (string, error) { return "test", nil }})
	if err != nil {
		t.Fatal(err)
	}
	args := json.RawMessage(`{"patch":"example"}`)
	wire, err := backend.toWireRequest(tukamodel.Request{
		Model: DefaultModel,
		Tools: []tukamodel.ToolDefinition{
			{Name: codexApplyPatchName, Parameters: json.RawMessage(`{"type":"object"}`)},
			{Name: "Edit", Parameters: json.RawMessage(`{"type":"object"}`)},
		},
		Messages: []tukamodel.Message{
			{Role: "assistant", ToolCalls: []tukamodel.ToolCall{{ID: "call_patch", Name: codexApplyPatchName, Arguments: args}}},
			{Role: "tool", ToolCallID: "call_patch", Name: codexApplyPatchName, Content: `{"message":"done"}`},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	input := wire.Input.OfInputItemList
	if len(wire.Tools) != 1 || wire.Tools[0].OfFunction == nil || wire.Tools[0].OfFunction.Name != "Edit" {
		t.Fatalf("API key must advertise Edit but not apply_patch: %+v", wire.Tools)
	}
	if len(input) != 2 || input[0].OfFunctionCall == nil || input[1].OfFunctionCallOutput == nil {
		t.Fatalf("API key must still replay existing JSON tool history: %+v", input)
	}
}

func TestOAuthApplyPatchRequiresDeclaredToolAndCompleteCall(t *testing.T) {
	profile := OpenAIOAuthProfile()
	backend, err := New(Config{Profile: &profile, APIKey: func(context.Context) (string, error) { return "test", nil }})
	if err != nil {
		t.Fatal(err)
	}
	for _, tc := range []struct {
		name, status      string
		allowed, wantCall bool
	}{
		{"complete output only", "completed", true, true},
		{"incomplete output", "incomplete", true, false},
		{"not advertised", "completed", false, false},
	} {
		t.Run(tc.name, func(t *testing.T) {
			const item = `{"type":"custom_tool_call","name":"apply_patch","call_id":"call_patch","input":"*** Begin Patch\n*** Add File: x\n+new\n*** End Patch"}`
			body := fmt.Sprintf("data: {\"type\":\"response.%s\",\"response\":{\"id\":\"resp_patch\",\"status\":%q,\"output\":[%s]}}\n\n", tc.status, tc.status, item)
			response := &http.Response{Body: io.NopCloser(strings.NewReader(body))}
			var sawCall bool
			var decodeErr error
			for event, err := range backend.decode(t.Context(), func() {}, response, "", "", "", false, tc.allowed) {
				if err != nil {
					decodeErr = err
					break
				}
				sawCall = sawCall || event.Type == tukamodel.EventToolCallEnd
			}
			if tc.allowed && decodeErr != nil || !tc.allowed && contracts.CodeOf(decodeErr) != contracts.ErrProviderProtocol || sawCall != tc.wantCall {
				t.Fatalf("call = %v (want %v), decode error = %v", sawCall, tc.wantCall, decodeErr)
			}
		})
	}
}

func TestOAuthMixedToolResultReplay(t *testing.T) {
	b := Backend{profile: OpenAIOAuthProfile()}
	wire, err := b.toWireRequest(tukamodel.Request{Model: DefaultModel, Messages: []tukamodel.Message{
		{Role: "assistant", ToolCalls: []tukamodel.ToolCall{
			{ID: "read", Name: "Read", Arguments: json.RawMessage(`{}`)},
			{ID: "patch", Name: codexApplyPatchName, Arguments: json.RawMessage(`{"patch":"example"}`)},
		}, RawItems: json.RawMessage(`[{"type":"function_call","call_id":"patch"},{"type":"function_call","call_id":"read"}]`)},
		{Role: "tool", ToolCallID: "read", Content: `{"result":"ok"}`},
		{Role: "tool", ToolCallID: "patch", Content: `{"message":"done"}`},
	}})
	if err != nil {
		t.Fatal(err)
	}
	items := wire.Input.OfInputItemList
	if len(items) != 4 || items[0].OfCustomToolCall == nil || items[1].OfFunctionCall == nil ||
		items[2].OfCustomToolCallOutput == nil || items[2].OfCustomToolCallOutput.CallID != "patch" ||
		items[3].OfFunctionCallOutput == nil || items[3].OfFunctionCallOutput.CallID.Value != "read" {
		t.Fatalf("mixed call outputs: %+v", items)
	}
}

func TestOAuthApplyPatchEmitsToolCallDelta(t *testing.T) {
	first := "*** Begin Patch\n*** Add File: a.txt\n"
	second := "+hello\n*** End Patch"
	patch := first + second
	item := map[string]any{"type": "custom_tool_call", "name": codexApplyPatchName, "id": "ctc_1", "call_id": "call_1", "input": ""}
	var body strings.Builder
	emit := func(typ string, fields map[string]any) {
		fields["type"] = typ
		data, err := json.Marshal(fields)
		if err != nil {
			t.Fatal(err)
		}
		_, _ = fmt.Fprintf(&body, "data: %s\n\n", data)
	}
	emit("response.output_item.added", map[string]any{"output_index": 0, "item": item})
	emit("response.custom_tool_call_input.delta", map[string]any{"output_index": 0, "item_id": "ctc_1", "delta": first})
	emit("response.custom_tool_call_input.delta", map[string]any{"output_index": 0, "item_id": "ctc_1", "delta": second})
	emit("response.custom_tool_call_input.done", map[string]any{"output_index": 0, "item_id": "ctc_1", "input": patch})
	emit("response.output_item.done", map[string]any{"output_index": 0, "item": item})
	item["input"] = patch
	emit("response.completed", map[string]any{"response": map[string]any{"id": "resp_1", "status": "completed", "output": []any{item}}})

	backend := &Backend{profile: OpenAIOAuthProfile()}
	resp := &http.Response{StatusCode: http.StatusOK, Body: io.NopCloser(strings.NewReader(body.String()))}
	var deltas []string
	var deltaItemID, endItemID string
	for event, err := range backend.decode(t.Context(), func() {}, resp, "", "", "", false, true) {
		if err != nil {
			t.Fatalf("decode: %v", err)
		}
		switch event.Type {
		case tukamodel.EventToolCallDelta:
			deltas = append(deltas, event.Delta)
			deltaItemID = event.ItemID
		case tukamodel.EventToolCallEnd:
			endItemID = event.ItemID
		}
	}
	if strings.Join(deltas, "") != patch {
		t.Fatalf("deltas = %q, want %q", strings.Join(deltas, ""), patch)
	}
	if deltaItemID != "ctc_1" || endItemID != "ctc_1" {
		t.Fatalf("item IDs = (%q, %q), want (ctc_1, ctc_1)", deltaItemID, endItemID)
	}
}
