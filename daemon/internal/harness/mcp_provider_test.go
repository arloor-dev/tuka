package harness

import (
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net/http"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/mcpclient"
	"github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/deepseek"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openaichat"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	"google.golang.org/genai"
)

func TestMCPProviderWire(t *testing.T) {
	tools, e := (*mcpclient.Manager)(nil).Tools()
	if e != nil {
		t.Fatal(e)
	}
	var defs []model.ToolDefinition
	for _, f := range tools {
		decl := f.(interface {
			Declaration() *genai.FunctionDeclaration
		}).Declaration()
		raw, e := json.Marshal(decl.ParametersJsonSchema)
		if e != nil {
			t.Fatal(e)
		}
		defs = append(defs, model.ToolDefinition{Name: f.Name(), Description: f.Description(), Parameters: raw})
	}
	in := mcpclient.CallInput{Server: "fixture", Name: "send", Arguments: `{"nested":[true,null,{"counter":9007199254740993}]}`}
	args, _ := json.Marshal(in)
	apiKey := func(context.Context) (string, error) { return "fixture", nil }
	for _, kind := range []string{"responses", "oauth", "compatible", "chat", "deepseek", "grok", "gemini"} {
		t.Run(kind, func(t *testing.T) {
			client := &http.Client{Transport: idleModelTransport(func(w http.ResponseWriter, r *http.Request) {
				raw, _ := io.ReadAll(r.Body)
				for _, expected := range []string{"mcp_call", "mcp_search", "arguments_json", "9007199254740993", "prior-output"} {
					if !strings.Contains(string(raw), expected) {
						t.Errorf("missing %s in replay", expected)
					}
				}
				w.Header().Set("Content-Type", "text/event-stream")
				switch kind {
				case "gemini":
					fmt.Fprintf(w, `data: {"candidates":[{"index":0,"content":{"role":"model","parts":[{"functionCall":{"name":"mcp_call","args":%s}}]},"finishReason":"STOP"}]}`+"\n\n", args)
				case "chat":
					for i, part := range []string{string(args[:10]), string(args[10:])} {
						fn := map[string]any{"arguments": part}
						if i == 0 {
							fn["name"] = "mcp_call"
						}
						b, _ := json.Marshal(fn)
						fmt.Fprintf(w, `data: {"id":"resp","choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":%s}]}}]}`+"\n\n", b)
					}
					fmt.Fprint(w, "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n")
				default:
					fmt.Fprintf(w, `event: response.completed
data: {"type":"response.completed","response":{"id":"resp","status":"completed","output":[{"type":"function_call","name":"mcp_call","call_id":"c","arguments":%q}]}}

`, args)
				}
			})}
			var backend model.LLMBackend
			var err error
			name := openairesponses.DefaultModel
			switch kind {
			case "gemini":
				name = gemini.DefaultModel
				backend, err = gemini.New(gemini.Config{UseDeveloperAPI: true, APIKey: apiKey, HTTPClient: client})
			case "deepseek":
				name = deepseek.DefaultModel
				backend, err = deepseek.New(deepseek.Config{APIKey: apiKey, HTTPClient: client})
			case "grok":
				name = grok.DefaultModel
				backend, err = grok.New(grok.Config{APIKey: apiKey, HTTPClient: client})
			case "chat":
				name = "fixture"
				backend, err = openaichat.New(openaichat.Config{BaseURL: "https://fixture.invalid", ID: "fixture", APIKey: apiKey, HTTPClient: client})
			default:
				cfg := openairesponses.Config{APIKey: apiKey, HTTPClient: client, Model: name, BaseURL: "https://fixture.invalid/v1"}
				if kind == "oauth" {
					profile := openairesponses.OpenAIOAuthProfile()
					cfg.Profile = &profile
				}
				if kind == "compatible" {
					profile := openairesponses.ThirdPartyResponsesProfile("responses-" + strings.Repeat("a", 32))
					cfg.Profile = &profile
				}
				backend, err = openairesponses.New(cfg)
			}
			if err != nil {
				t.Fatal(err)
			}
			events, err := backend.Stream(t.Context(), model.Request{Model: name, Tools: defs, PromptCacheKey: "fixture", Messages: []model.Message{
				{Role: "user", Content: "hello"},
				{Role: "assistant", ToolCalls: []model.ToolCall{{ID: "old", Name: "mcp_call", Arguments: args}}},
				{Role: "tool", ToolCallID: "old", Name: "mcp_call", Content: `{"text":"prior-output"}`},
			}})
			if err != nil {
				t.Fatal(err)
			}
			var got mcpclient.CallInput
			for ev, e := range events {
				if e != nil {
					t.Fatal(e)
				}
				if ev.ToolCall != nil {
					if e = json.Unmarshal(ev.ToolCall.Arguments, &got); e != nil {
						t.Fatal(e)
					}
				}
			}
			if got != in {
				t.Fatalf("round trip: %+v", got)
			}
		})
	}
}
