// Package computerclient connects external coding agents to the local daemon.
package computerclient

import (
	"bytes"
	"context"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/computeragent"
)

type Endpoint struct {
	URL   string `json:"url"`
	Token string `json:"token"`
	PID   int    `json:"pid"`
}

// Publish uses a private, atomically replaced discovery file. The token never
// appears in CLI arguments, MCP output, or daemon's public ready handshake.
func Publish(dataDir, addr, token string) (func(), error) {
	path := filepath.Join(dataDir, "computer-endpoint.json")
	data, err := json.Marshal(Endpoint{URL: "http://" + addr, Token: token, PID: os.Getpid()})
	if err != nil {
		return nil, err
	}
	f, err := os.CreateTemp(dataDir, ".computer-endpoint-*")
	if err != nil {
		return nil, err
	}
	defer func() { _ = os.Remove(f.Name()) }()
	if _, err = f.Write(data); err != nil {
		_ = f.Close()
		return nil, err
	}
	if err = f.Close(); err != nil {
		return nil, err
	}
	if err = os.Rename(f.Name(), path); err != nil {
		return nil, err
	}
	return func() {
		current, err := os.ReadFile(path)
		if err == nil && bytes.Equal(current, data) {
			_ = os.Remove(path)
		}
	}, nil
}

type Client struct {
	DataDir string
	URL     string
	Token   string
}

type TaskInput struct {
	Task     string  `json:"task" jsonschema:"Desktop task, target, expected observations and completion criteria; 1–8000 characters."`
	App      string  `json:"app,omitempty" jsonschema:"Optional target application name."`
	Title    string  `json:"title,omitempty" jsonschema:"Optional target window title."`
	WindowID *uint64 `json:"window_id,omitempty" jsonschema:"Optional explicit target window ID."`
	Model    string  `json:"model,omitempty" jsonschema:"Optional configured daemon model ID; defaults to the daemon default."`
}

func (c *Client) Do(ctx context.Context, method, path string, input, output any) error {
	ep := Endpoint{URL: c.URL, Token: c.Token}
	if ep.URL == "" {
		file := filepath.Join(c.DataDir, "computer-endpoint.json")
		info, err := os.Stat(file)
		if err != nil {
			return fmt.Errorf("daemon unavailable: start the updated Tuka app or tukad first (no endpoint in %s)", c.DataDir)
		}
		if runtime.GOOS != "windows" && info.Mode().Perm()&0o077 != 0 {
			return fmt.Errorf("daemon endpoint must be private (chmod 600 %s)", file)
		}
		data, err := os.ReadFile(file)
		if err != nil {
			return err
		}
		if err := json.Unmarshal(data, &ep); err != nil {
			return fmt.Errorf("invalid daemon endpoint: %w", err)
		}
	}
	u, err := url.Parse(ep.URL)
	if err != nil {
		return fmt.Errorf("invalid daemon URL")
	}
	ip := net.ParseIP(u.Hostname())
	if u.Scheme != "http" || (u.Hostname() != "localhost" && (ip == nil || !ip.IsLoopback())) || u.User != nil || u.RawQuery != "" || u.Fragment != "" || (u.Path != "" && u.Path != "/") {
		return fmt.Errorf("daemon URL must be a loopback http origin")
	}
	if len(ep.Token) < 32 {
		return fmt.Errorf("missing daemon token (TUKA_DAEMON_TOKEN must contain at least 32 bytes)")
	}
	var body io.Reader
	if input != nil {
		data, err := json.Marshal(input)
		if err != nil {
			return err
		}
		body = bytes.NewReader(data)
	}
	req, err := http.NewRequestWithContext(ctx, method, strings.TrimRight(ep.URL, "/")+path, body)
	if err != nil {
		return err
	}
	req.Header.Set("Authorization", "Bearer "+ep.Token)
	req.Header.Set("Content-Type", "application/json")
	req.Header.Set("X-Tuka-User-ID", "local")
	// Loopback traffic must not use the user's outbound proxy. Model traffic
	// still uses the daemon's normal proxy-aware transport.
	transport := &http.Transport{DialContext: (&net.Dialer{Timeout: 5 * time.Second}).DialContext}
	// Task POSTs send their first headers only after the agent finishes.
	// Let the caller's context bound that wait, not a transport deadline.
	if method == http.MethodGet {
		transport.ResponseHeaderTimeout = 12 * time.Minute
	}
	defer transport.CloseIdleConnections()
	httpClient := &http.Client{Transport: transport, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	resp, err := httpClient.Do(req)
	if err != nil {
		return fmt.Errorf("daemon request failed: %w", err)
	}
	defer func() { _ = resp.Body.Close() }()
	data, err := io.ReadAll(io.LimitReader(resp.Body, 2<<20))
	if err != nil {
		return err
	}
	if resp.StatusCode != http.StatusOK {
		return fmt.Errorf("daemon HTTP %d: %s", resp.StatusCode, strings.TrimSpace(string(data)))
	}
	return json.Unmarshal(data, output)
}

func (c *Client) Run(ctx context.Context, input TaskInput) (computeragent.ComputerAgentOutput, error) {
	var output computeragent.ComputerAgentOutput
	err := c.Do(ctx, http.MethodPost, "/api/computer/tasks", input, &output)
	return output, err
}
