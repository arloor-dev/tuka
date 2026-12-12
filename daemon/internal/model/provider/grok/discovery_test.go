package grok

import (
	"context"
	"io"
	"net/http"
	"slices"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/model"
)

const testBaseURL = "https://custom.example/v1"

type catalogTransport struct {
	t      *testing.T
	status int
	body   string
	urls   []string
}

func (tr *catalogTransport) RoundTrip(r *http.Request) (*http.Response, error) {
	tr.urls = append(tr.urls, r.URL.String())
	if r.Method != "GET" || r.Header.Get("Authorization") != "Bearer fixture" {
		tr.t.Error("wrong catalog method or authorization")
	}
	status, body := tr.status, tr.body
	if r.URL.String() == DefaultBaseURL+"/models" {
		status, body = 200, `{"data":[{"id":"grok-4.6"},{"id":"grok-imagine-image"}]}`
	}
	if status == 0 {
		return nil, context.DeadlineExceeded
	}
	return &http.Response{StatusCode: status, Body: io.NopCloser(strings.NewReader(body)), Header: http.Header{"Location": {"https://invalid.example/"}}}, nil
}

func TestDiscoverModelsPrefersRichGatewayCatalog(t *testing.T) {
	tr := &catalogTransport{t: t, status: 200, body: `{"data":[{"id":"grok-4.7"}],"models":[{"slug":"grok-4.7","visibility":"list","supported_reasoning_levels":[{"effort":"medium"},"low","low","unknown"],"default_reasoning_level":"low"},{"slug":"grok-hidden","visibility":"hide"}]}`}
	models, err := DiscoverModels(t.Context(), testBaseURL, "fixture", &http.Client{Transport: tr, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }})
	if err != nil || len(models) != 1 || !slices.Equal(tr.urls, []string{testBaseURL + "/models"}) {
		t.Fatalf("calls=%v err=%v", tr.urls, err)
	}
	m := models[0]
	if m.ID != "grok-4.7" || m.InferredLevels || m.DefaultThinking != "low" || !slices.Equal(m.Capabilities.ThinkingLevels, []model.ThinkingLevel{"medium", "low"}) {
		t.Fatalf("model=%+v", m)
	}
}

func TestDiscoverModelsNeverFallsBack(t *testing.T) {
	for _, tc := range []struct {
		status int
		body   string
	}{{0, ""}, {302, ""}, {401, ""}, {500, ""}, {200, "<html>"}, {200, `{"data":[]}`}, {200, `{"data":[{"id":"unrelated"}]}`}} {
		tr := &catalogTransport{t: t, status: tc.status, body: tc.body}
		models, err := DiscoverModels(t.Context(), testBaseURL, "fixture", &http.Client{Transport: tr, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }})
		if err == nil || !slices.Equal(tr.urls, []string{testBaseURL + "/models"}) {
			t.Fatalf("case=%+v calls=%v models=%v err=%v", tc, tr.urls, models, err)
		}
	}
}

func TestDiscoverModelsDefaultEndpoint(t *testing.T) {
	tr := &catalogTransport{t: t}
	models, err := DiscoverModels(t.Context(), "", "fixture", &http.Client{Transport: tr})
	if err != nil || len(models) != 1 || !models[0].InferredLevels || !slices.Contains(models[0].Capabilities.ThinkingLevels, model.ThinkingXHigh) || !slices.Equal(tr.urls, []string{DefaultBaseURL + "/models"}) {
		t.Fatalf("calls=%v models=%v err=%v", tr.urls, models, err)
	}
}

func TestDiscoverModelsXAICatalogEffortObjects(t *testing.T) {
	tr := &catalogTransport{t: t, status: 200, body: `{"object":"list","data":[{"id":"grok-4.7-build-fast","reasoning_efforts":[{"id":"xhigh","value":"xhigh","default":false},{"id":"medium","value":"medium","default":true},"low"]},{"id":"grok-4.5","reasoning_efforts":["high"]}]}`}
	models, err := DiscoverModels(t.Context(), testBaseURL, "fixture", &http.Client{Transport: tr})
	if err != nil || len(models) != 2 {
		t.Fatalf("models=%v err=%v", models, err)
	}
	m := models[0]
	if m.ID != "grok-4.7-build-fast" || m.InferredLevels || m.DefaultThinking != model.ThinkingMedium || !slices.Equal(m.Capabilities.ThinkingLevels, []model.ThinkingLevel{model.ThinkingXHigh, model.ThinkingMedium, model.ThinkingLow}) {
		t.Fatalf("model=%+v", m)
	}
}

func TestDiscoverModelsPublicXAICapabilities(t *testing.T) {
	tr := &catalogTransport{t: t, status: 200, body: `{"object":"list","data":[
 {"id":"latest","context_length":256000,"reasoning_efforts":[{"value":"low","default":true}],"capabilities":{"reasoning_effort":["medium","high","xhigh"],"default_reasoning_effort":"medium"}},
 {"id":"grok-no-effort","capabilities":{"reasoning_effort":[]}},
 {"id":"grok-no-default","capabilities":{"reasoning_effort":["high"],"default_reasoning_effort":null}},
 {"id":"grok-art","image_price":100}
 ]}`}
	models, err := DiscoverModels(t.Context(), testBaseURL, "fixture", &http.Client{Transport: tr})
	if err != nil || len(models) != 3 {
		t.Fatalf("models=%v err=%v", models, err)
	}
	m := models[0]
	if m.ID != "latest" || m.InferredLevels || m.DefaultThinking != model.ThinkingMedium || m.Capabilities.MaxContextTokens != 256000 || m.TokenLimits.Context != 256000 || !slices.Equal(m.Capabilities.ThinkingLevels, []model.ThinkingLevel{model.ThinkingMedium, model.ThinkingHigh, model.ThinkingXHigh}) {
		t.Fatalf("model=%+v", m)
	}
	if models[1].InferredLevels || len(models[1].Capabilities.ThinkingLevels) != 0 || models[1].DefaultThinking != model.ThinkingAuto || models[2].DefaultThinking != model.ThinkingAuto {
		t.Fatalf("models=%+v", models)
	}
	if models[1].TokenLimits.HasInputBudget() {
		t.Fatal("configured fallback must not be mistaken for an advertised limit")
	}
}
