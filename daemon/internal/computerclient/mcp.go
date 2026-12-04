package computerclient

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"net/url"

	"github.com/arloor/tuka/daemon/internal/computeragent"
	"github.com/modelcontextprotocol/go-sdk/jsonrpc"
	"github.com/modelcontextprotocol/go-sdk/mcp"
)

// RunMCP ties every tool request to the transport lifetime. The SDK normally
// drains active calls on EOF; desktop control must instead stop immediately.
func RunMCP(ctx context.Context, client *Client, transport mcp.Transport) error {
	parent := ctx
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	err := NewMCPServer(client).Run(ctx, &disconnectTransport{Transport: transport, cancel: cancel})
	if parent.Err() == nil && errors.Is(err, context.Canceled) {
		return nil // EOF/disconnect is normal shutdown, after all calls are stopped.
	}
	return err
}

type disconnectTransport struct {
	mcp.Transport
	cancel context.CancelFunc
}

func (t *disconnectTransport) Connect(ctx context.Context) (mcp.Connection, error) {
	c, err := t.Transport.Connect(ctx)
	if err != nil {
		return nil, err
	}
	return &disconnectConnection{Connection: c, cancel: t.cancel}, nil
}

type disconnectConnection struct {
	mcp.Connection
	cancel context.CancelFunc
}

func (c *disconnectConnection) Read(ctx context.Context) (jsonrpc.Message, error) {
	message, err := c.Connection.Read(ctx)
	if err != nil {
		c.cancel()
	}
	return message, err
}

func (c *disconnectConnection) Write(ctx context.Context, message jsonrpc.Message) error {
	err := c.Connection.Write(ctx, message)
	if err != nil {
		c.cancel()
	}
	return err
}

func (c *disconnectConnection) Close() error {
	c.cancel()
	return c.Connection.Close()
}

func NewMCPServer(client *Client) *mcp.Server {
	s := mcp.NewServer(&mcp.Implementation{Name: "tuka-computer-use", Version: "1.0.0"}, &mcp.ServerOptions{
		Instructions: "Delegate desktop tasks to computer_agent. The local daemon runs an isolated worker with its configured model; only a summary and evidence paths return here. Use computer_status to inspect active runs. Cancellation stops the request and worker. computer_takeover stops automation and latches human control; call computer_resume only after the user explicitly returns control. Do not retry partial or cancelled actions blindly. Web tasks should use browser tooling.",
	})
	mcp.AddTool(s, &mcp.Tool{Name: "computer_agent", Description: "Execute a desktop GUI task in an isolated daemon worker; returns summary, evidence paths and partial/stop status."},
		func(ctx context.Context, _ *mcp.CallToolRequest, input TaskInput) (*mcp.CallToolResult, computeragent.ComputerAgentOutput, error) {
			output, err := client.Run(ctx, input)
			if err != nil {
				return nil, output, err
			}
			data, _ := json.Marshal(output)
			return &mcp.CallToolResult{IsError: output.Partial, Content: []mcp.Content{&mcp.TextContent{Text: string(data)}}}, output, nil
		})
	mcp.AddTool(s, &mcp.Tool{Name: "computer_status", Description: "Inspect daemon desktop/browser control runs and whether the user has taken over."},
		func(ctx context.Context, _ *mcp.CallToolRequest, _ struct{}) (*mcp.CallToolResult, map[string]any, error) {
			var output map[string]any
			err := client.Do(ctx, http.MethodGet, "/api/chat/control-runs", nil, &output)
			return nil, output, err
		})
	mcp.AddTool(s, &mcp.Tool{Name: "computer_takeover", Description: "Stop a control run and reserve the device for the user. Use an ID from computer_status, not the journal run_id."},
		func(ctx context.Context, _ *mcp.CallToolRequest, input struct {
			RunID string `json:"run_id" jsonschema:"Control run id returned by computer_status."`
		}) (*mcp.CallToolResult, map[string]any, error) {
			var output map[string]any
			err := client.Do(ctx, http.MethodPost, "/api/chat/control-runs/"+url.PathEscape(input.RunID)+"/takeover", struct{}{}, &output)
			return nil, output, err
		})
	mcp.AddTool(s, &mcp.Tool{Name: "computer_resume", Description: "Return control to automation only when explicitly requested by the user. Does not restart previous tasks."},
		func(ctx context.Context, _ *mcp.CallToolRequest, _ struct{}) (*mcp.CallToolResult, map[string]any, error) {
			var output map[string]any
			err := client.Do(ctx, http.MethodPost, "/api/chat/control-runs/resume", struct{}{}, &output)
			return nil, output, err
		})
	return s
}
