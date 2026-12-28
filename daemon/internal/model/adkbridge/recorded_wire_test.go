package adkbridge

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"hash"
	"io"
	"net/http"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukamodel "github.com/arloor/tuka/daemon/internal/model"
	"github.com/arloor/tuka/daemon/internal/model/provider/gemini"
	"github.com/arloor/tuka/daemon/internal/model/provider/grok"
	"github.com/arloor/tuka/daemon/internal/model/provider/openairesponses"
	adkmodel "google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

// replayTransport never creates a socket. Compare serialized requests in
// memory only. Even the per-run digest is discarded by the parent process.
type replayTransport struct {
	digest       hash.Hash
	kind, model  string
	calls, items int
}

func (t *replayTransport) RoundTrip(req *http.Request) (*http.Response, error) {
	t.calls++
	if req.Body == nil {
		return nil, errReplayMismatch
	}
	defer req.Body.Close()
	raw, err := io.ReadAll(req.Body)
	if err != nil || req.Method != http.MethodPost || !json.Valid(raw) {
		return nil, errReplayMismatch
	}
	var reply string
	if t.kind == "gemini" {
		var body struct{ Contents []struct{ Role string } }
		if json.Unmarshal(raw, &body) != nil || len(body.Contents) == 0 || body.Contents[len(body.Contents)-1].Role != "user" ||
			!strings.Contains(req.URL.Path, "streamGenerateContent") || req.Header.Get("session_id") != "" {
			return nil, errReplayMismatch
		}
		t.items += len(body.Contents)
		reply = `data: {"candidates":[{"index":0,"content":{"role":"model","parts":[{"text":"probe ok"}]},"finishReason":"STOP"}]}` + "\n\n"
	} else {
		var body struct {
			Model        string
			Stream       bool
			Store        *bool
			Instructions json.RawMessage
			Key          string `json:"prompt_cache_key"`
			Input        []struct{ Role string }
		}
		if json.Unmarshal(raw, &body) != nil || !strings.HasSuffix(req.URL.Path, "/responses") || body.Model != t.model ||
			!body.Stream || (body.Store != nil && *body.Store) || len(body.Input) < 2 || body.Input[len(body.Input)-1].Role != "user" {
			return nil, errReplayMismatch
		}
		if t.kind == "openai" {
			if len(body.Instructions) != 0 || body.Store == nil || body.Key == "" || body.Key != req.Header.Get("session_id") || body.Input[0].Role != "developer" {
				return nil, errReplayMismatch
			}
		} else if req.Header.Get("session_id") != "" {
			return nil, errReplayMismatch
		}
		t.items += len(body.Input)
		reply = "event: response.created\ndata: " + `{"type":"response.created","response":{"id":"replay","status":"in_progress"}}` + "\n\n" +
			"event: response.output_text.delta\ndata: " + `{"type":"response.output_text.delta","item_id":"test","output_index":0,"content_index":0,"delta":"probe "}` + "\n\n" +
			"event: response.output_text.delta\ndata: " + `{"type":"response.output_text.delta","item_id":"test","output_index":0,"content_index":0,"delta":"ok"}` + "\n\n" +
			"event: response.completed\ndata: " + `{"type":"response.completed","response":{"id":"replay","status":"completed","output":[{"id":"test","type":"message","role":"assistant","status":"completed","content":[{"type":"output_text","text":"probe ok"}]}]}}` + "\n\n"
	}
	t.digest.Write(raw)
	return &http.Response{
		Request: req, StatusCode: 200, Header: http.Header{"Content-Type": {"text/event-stream"}},
		Body: io.NopCloser(strings.NewReader(reply)),
	}, nil
}

// Make a synthetic follow-up after the last saved event. Resolve the binding
// from session state and the same continuation envelopes as production. Use
// fixture models, a fixed system marker and no real tools, files or URLs.
func replayWire(ctx context.Context, req *adkmodel.LLMRequest, provider string, digest hash.Hash, report *replayReport) error {
	ic, ok := ctx.(promptCacheContext)
	if !ok || ic.Session() == nil {
		return errors.New("wire_session")
	}
	saved := HistoryProvider(ic.Session().Events(), "")
	kind := saved
	if tukamodel.IsResponsesConnection(saved) {
		kind = "third-party"
	}
	if provider != "" {
		if kind != "" && kind != provider {
			return errors.New("wire_binding")
		}
		kind = provider
		report.StateBindings++
	} else if kind != "" {
		report.LegacyBindings++
	} else {
		report.UnboundProbes++
		kind = "openai"
	}
	transport := &replayTransport{digest: digest, kind: kind}
	client := &http.Client{Transport: transport}
	key := func(context.Context) (string, error) { return "offline", nil }
	read := func(context.Context, string) ([]byte, string, error) {
		report.MediaPlaceholders++
		return []byte("offline-media"), "", nil
	}
	var backend tukamodel.LLMBackend
	var err error
	if kind == "gemini" {
		transport.model = gemini.DefaultModel
		backend, err = gemini.New(gemini.Config{UseDeveloperAPI: true, BaseURL: "https://replay.invalid", APIKey: key, HTTPClient: client, MediaReader: read})
	} else {
		var profile openairesponses.ProviderProfile
		switch kind {
		case "deepseek":
			transport.model = openairesponses.DeepSeekFlashModel
			profile = openairesponses.DeepSeekProfile()
		case "grok":
			transport.model = grok.DefaultModel
			profile = openairesponses.GrokProfile()
		case "opencode-go":
			transport.model = openairesponses.OpenCodeGoModel
			profile = openairesponses.OpenCodeGoProfile()
		case "openai":
			transport.model = "gpt-6.2"
			profile = openairesponses.OpenAIOAuthProfile()
		case "third-party":
			if saved == "" {
				saved = "responses-" + strings.Repeat("a", 32)
			}
			transport.model = "replay-fixture"
			profile = openairesponses.ThirdPartyResponsesProfile(saved)
		default:
			return errors.New("wire_provider")
		}
		backend, err = openairesponses.New(openairesponses.Config{
			Model: transport.model, Profile: &profile, BaseURL: "https://replay.invalid/v1", HTTPClient: client, APIKey: key, MediaReader: read,
		})
	}
	if err != nil {
		return errors.New("wire_config")
	}
	bridge := &Bridge{Backend: backend, DefaultModel: transport.model}
	_, canonical, err := bridge.prepare(ctx, &adkmodel.LLMRequest{Contents: req.Contents,
		Config: &genai.GenerateContentConfig{SystemInstruction: genai.NewContentFromText("isolated replay fixture", "system")},
	})
	if err != nil {
		return errors.New("wire_projection")
	}
	canonical.PromptCacheKey = promptCacheKey(ctx, canonical.Model)
	if canonical.PromptCacheKey == "" {
		return errors.New("wire_cache")
	}
	events, err := backend.Stream(ctx, canonical)
	if err != nil {
		if transport.calls != 0 {
			return errors.New("wire_envelope")
		}
		var status *contracts.Error
		if errors.As(err, &status) {
			if strings.Contains(status.Message, "continuation item") {
				return errors.New("wire_continuation_" + strings.ReplaceAll(kind, "-", "_"))
			}
			return errors.New("wire_encode_" + string(status.Code))
		}
		return errors.New("wire_encode")
	}
	done := false
	var text strings.Builder
	for event, err := range events {
		if err != nil || done {
			return errors.New("wire_decode")
		}
		switch event.Type {
		case tukamodel.EventTextDelta:
			text.WriteString(event.Delta)
		case tukamodel.EventResponseDone:
			if event.Finish == nil {
				return errors.New("wire_finish")
			}
			done = true
		}
	}
	if !done || text.String() != "probe ok" || transport.calls != 1 {
		return errors.New("wire_count")
	}
	if report.WireProfiles == nil {
		report.WireProfiles = map[string]int{}
	}
	report.WireProfiles[kind]++
	report.WireRequests++
	report.WireItems += transport.items
	return nil
}

func TestHarnessRecordedWireProfiles(t *testing.T) {
	for _, kind := range []string{"openai", "third-party", "gemini", "grok", "opencode-go", "deepseek", "unsupported"} {
		t.Run(kind, func(t *testing.T) {
			rows := []recordedEvent{
				{Provider: kind, User: true, Content: genai.NewContentFromText("question", genai.RoleUser)},
				{Content: genai.NewContentFromText("answer", genai.RoleModel)},
			}
			report := replayReport{Excluded: map[string]int{}}
			err := replaySession(t.Context(), rows, &report, sha256.New())
			if kind == "unsupported" {
				if err == nil || report.WireRequests != 0 {
					t.Fatal("unrecognized binding used a fallback provider")
				}
				return
			}
			if err != nil || report.WireProfiles[kind] != 1 || report.WireRequests != 1 || report.StateBindings != 1 || report.WireItems < 3 {
				t.Fatalf("request projection failed: %v", err)
			}
		})
	}
}
