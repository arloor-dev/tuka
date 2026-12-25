package providerhttp

import (
	"net/http"
	"net/http/httptest"
	"testing"
)

func TestWithUserAgentSetsHeaderWithoutMutatingOriginalRequest(t *testing.T) {
	var gotUA string
	srv := httptest.NewServer(http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		gotUA = r.Header.Get("User-Agent")
		w.WriteHeader(http.StatusOK)
	}))
	defer srv.Close()

	client := WithUserAgent(srv.Client(), "Tuka/tukad")
	req, err := http.NewRequestWithContext(t.Context(), http.MethodGet, srv.URL, nil)
	if err != nil {
		t.Fatal(err)
	}
	req.Header.Set("User-Agent", "other-sdk/1.0")
	resp, err := client.Do(req)
	if err != nil {
		t.Fatal(err)
	}
	_ = resp.Body.Close()

	if gotUA != "Tuka/tukad" {
		t.Fatalf("outbound User-Agent = %q, want %q", gotUA, "Tuka/tukad")
	}
	if req.Header.Get("User-Agent") != "other-sdk/1.0" {
		t.Fatalf("original request mutated: %q", req.Header.Get("User-Agent"))
	}
}
