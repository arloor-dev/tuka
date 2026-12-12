package grok

import (
	"context"
	"net/http"

	"github.com/arloor/tuka/daemon/internal/model"
)

// DiscoverModels uses the same endpoint validation and defaults as inference.
func DiscoverModels(ctx context.Context, baseURL, key string, client *http.Client) ([]model.ModelDescriptor, error) {
	backend, err := New(Config{BaseURL: baseURL, HTTPClient: client, APIKey: func(context.Context) (string, error) { return key, nil }})
	if err != nil {
		return nil, err
	}
	return backend.DiscoverModels(ctx)
}
