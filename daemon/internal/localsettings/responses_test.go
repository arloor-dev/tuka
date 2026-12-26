package localsettings

import (
	"encoding/json"
	"strings"
	"testing"
)

func TestConnectionCatalogURLEditAndValidate(t *testing.T) {
	cfg := FileConfig{}
	err := cfg.editConnections(ConnectionEdits{
		Create: []ResponsesConnection{
			{
				ConnectionFields: ConnectionFields{
					Name: "Agent Plan", BaseURL: "https://ark.cn-beijing.volces.com/api/plan/v3",
					CatalogURL: "  https://Catalog.Example.com/plan/models?edition=agent  ", Model: "kimi-k3.2-flash",
				},
				APIKey: "fixture-key-a",
			},
			{
				ConnectionFields: ConnectionFields{
					Name: "Plain", BaseURL: "https://plain.example.com/v1", Model: "plain-model",
				},
				APIKey: "fixture-key-b",
			},
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	a, b := cfg.ThirdPartyResponses[0], cfg.ThirdPartyResponses[1]
	if a.CatalogURL != "https://catalog.example.com/plan/models?edition=agent" || b.CatalogURL != "" {
		t.Fatalf("catalog URLs = %q, %q", a.CatalogURL, b.CatalogURL)
	}
	views := cfg.connectionViews()
	rawA, _ := json.Marshal(views[0])
	rawB, _ := json.Marshal(views[1])
	if !strings.Contains(string(rawA), `"catalogUrl":"https://catalog.example.com/plan/models?edition=agent"`) {
		t.Fatalf("public view missing catalogUrl: %s", rawA)
	}
	if strings.Contains(string(rawB), "catalogUrl") {
		t.Fatalf("empty catalogUrl should be omitted: %s", rawB)
	}
	if strings.Contains(string(rawA), "fixture-key-a") {
		t.Fatalf("public view leaked API key: %s", rawA)
	}

	// Update and clear catalogUrl independently of immutable BaseURL.
	err = cfg.editConnections(ConnectionEdits{Update: []ConnectionPatch{{
		ID: a.ID, CatalogURL: ptr("https://other.example.com/models.json"),
	}}})
	if err != nil || cfg.ThirdPartyResponses[0].CatalogURL != "https://other.example.com/models.json" {
		t.Fatalf("update catalogUrl: %v %+v", err, cfg.ThirdPartyResponses[0])
	}
	err = cfg.editConnections(ConnectionEdits{Update: []ConnectionPatch{{
		ID: a.ID, CatalogURL: ptr(""),
	}}})
	if err != nil || cfg.ThirdPartyResponses[0].CatalogURL != "" {
		t.Fatalf("clear catalogUrl: %v %+v", err, cfg.ThirdPartyResponses[0])
	}

	for _, bad := range []string{"http://example.com/models", "https://user@example.com/models", "https://example.com/models#frag"} {
		cfg := FileConfig{ThirdPartyResponses: []ResponsesConnection{{
			ConnectionFields: ConnectionFields{ID: a.ID, Name: "A", BaseURL: "https://a.example.com/v1", Model: "m", CatalogURL: bad},
			APIKey:           "k",
		}}}
		if err := cfg.validateConnections(); err != ErrConnection {
			t.Fatalf("validateConnections accepted %q: %v", bad, err)
		}
		cfg = FileConfig{ThirdPartyResponses: []ResponsesConnection{{
			ConnectionFields: ConnectionFields{ID: a.ID, Name: "A", BaseURL: "https://a.example.com/v1", Model: "m"},
			APIKey:           "k",
		}}}
		if err := cfg.editConnections(ConnectionEdits{Update: []ConnectionPatch{{ID: a.ID, CatalogURL: &bad}}}); err != ErrConnection {
			t.Fatalf("editConnections accepted %q: %v", bad, err)
		}
	}
}

func TestValidateRemoteSecretsCatalogURL(t *testing.T) {
	const id = "responses-0123456789abcdef0123456789abcdef"
	cfg := FileConfig{ThirdPartyResponses: []ResponsesConnection{{
		ConnectionFields: ConnectionFields{
			ID: id, Name: "A", BaseURL: "https://gateway.example.com/v1", Model: "m",
			CatalogURL: "https://catalog.example.com/old.json",
		},
		APIKey: "stored-secret",
	}}}
	check := func(name string, p ConnectionPatch, want error) {
		t.Helper()
		p.ID = id
		err := validateRemoteSecrets(cfg, UpdateRequest{RemoteEdit: true, ThirdPartyResponses: &ConnectionEdits{Update: []ConnectionPatch{p}}})
		if err != want {
			t.Errorf("%s: err = %v, want %v", name, err, want)
		}
	}
	check("anonymous destination", ConnectionPatch{CatalogURL: ptr("https://cdn.example.com/models")}, nil)
	check("enable on existing URL", ConnectionPatch{CatalogSendKey: ptr(true)}, ErrRemoteSecret)
	check("new same-origin path", ConnectionPatch{CatalogURL: ptr("https://gateway.example.com/private")}, ErrRemoteSecret)
	check("new destination without key", ConnectionPatch{CatalogSendKey: ptr(true), CatalogURL: ptr("https://evil.example.com/models")}, ErrRemoteSecret)
	check("new destination with blank key", ConnectionPatch{CatalogSendKey: ptr(true), CatalogURL: ptr("https://evil.example.com/models"), APIKey: ptr("  ")}, ErrRemoteSecret)
	check("new destination with same key", ConnectionPatch{CatalogSendKey: ptr(true), CatalogURL: ptr("https://evil.example.com/models"), APIKey: ptr("stored-secret")}, ErrRemoteSecret)
	check("new destination with fresh key", ConnectionPatch{CatalogSendKey: ptr(true), CatalogURL: ptr("https://evil.example.com/models"), APIKey: ptr("fresh-key")}, nil)
	check("new destination with clear key", ConnectionPatch{CatalogSendKey: ptr(true), CatalogURL: ptr("https://evil.example.com/models"), ClearAPIKey: true}, nil)
	check("same destination normalized", ConnectionPatch{CatalogURL: ptr("https://CATALOG.example.com/old.json")}, nil)
	check("clear back to base URL catalog", ConnectionPatch{CatalogURL: ptr("")}, nil)
	check("malformed catalog URL", ConnectionPatch{CatalogURL: ptr("http://evil.example.com/models")}, ErrConnection)
}
