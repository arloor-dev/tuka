package mcpclient

import (
	"context"
	"encoding/json"
	"math"
	"reflect"
	"regexp"
	"strings"

	"github.com/google/jsonschema-go/jsonschema"
	"github.com/modelcontextprotocol/go-sdk/mcp"
)

const budget = 48 << 10

var sensitive = regexp.MustCompile("(?i)authorization|password|secret|token|api[-_]?key|cookie|private[-_]?key")
var authText = regexp.MustCompile(`(?i)(bearer\s+|(?:token|password|secret|api[_-]?key)\s*[:=]\s*)[^\s,;]+`)

func (a credentials) clean(s string) string {
	for _, v := range a.secrets {
		if v != "" {
			s = strings.ReplaceAll(s, v, "[redacted]")
		}
	}
	return authText.ReplaceAllString(s, "[redacted]")
}

func (a credentials) scrub(v any) any {
	switch x := v.(type) {
	case string:
		return a.clean(x)
	case []any:
		out := make([]any, len(x))
		for i, t := range x {
			out[i] = a.scrub(t)
		}
		return out
	case map[string]any:
		out := map[string]any{}
		for k, t := range x {
			if sensitive.MatchString(k) {
				out[a.clean(k)] = "[redacted]"
			} else {
				out[a.clean(k)] = a.scrub(t)
			}
		}
		return out
	}
	return v
}

func DisplayArgs(name string, args map[string]any) map[string]any {
	if name != "mcp_call" && name != "mcp_search" {
		return args
	}
	out := map[string]any{}
	for _, k := range []string{"server", "name", "query", "limit", "cursor"} {
		if v, ok := args[k]; ok {
			out[k] = credentials{}.scrub(v)
		}
	}
	if raw, ok := args["arguments_json"].(string); ok {
		var obj map[string]any
		if json.Unmarshal([]byte(raw), &obj) == nil {
			out["arguments"] = credentials{}.scrub(obj)
		}
	} else if obj, ok := args["arguments"]; ok {
		out["arguments"] = credentials{}.scrub(obj)
	}
	return out
}

func failure(code, msg string) map[string]any {
	return map[string]any{"isError": true, "error_code": code, "error": msg, "retryable": false}
}

func unknownOutcome() map[string]any {
	return failure("outcome_unknown", "结果未知，请先核实操作状态，勿直接重试")
}

func safeNumbers(v any) bool {
	switch x := v.(type) {
	case float64:
		return math.Abs(x) < 1<<53
	case map[string]any:
		for _, value := range x {
			if !safeNumbers(value) {
				return false
			}
		}
	case []any:
		for _, value := range x {
			if !safeNumbers(value) {
				return false
			}
		}
	}
	return true
}

func (c *connection) invoke(ctx context.Context, in CallInput, cfg ServerConfig) (map[string]any, error) {
	var spec *ToolSpec
	for i, t := range c.cat.Tools {
		if t.Name == in.Name {
			spec = &c.cat.Tools[i]
			break
		}
	}
	if spec == nil {
		return failure("unknown_tool", "工具不存在"), nil
	}
	var schema jsonschema.Schema
	if json.Unmarshal(spec.Schema, &schema) != nil || schema.Type != "object" {
		return failure("unsupported_schema", "不支持该工具的输入定义"), nil
	}
	resolved, e := schema.Resolve(nil) // default loader rejects external references
	if e != nil {
		return failure("unsupported_schema", "无法解析工具输入定义"), nil
	}
	var args map[string]any
	raw := json.RawMessage(in.Arguments)
	if len(raw) > 1<<20 || checkValue(json.NewDecoder(strings.NewReader(in.Arguments)), 0, false) != nil || json.Unmarshal(raw, &args) != nil || args == nil || !safeNumbers(args) || resolved.Validate(args) != nil {
		return failure("invalid_arguments", "参数须为符合 inputSchema 的单个 JSON 对象，数字绝对值须小于 2^53"), nil
	}
	if c.dirty.Load() {
		return failure("catalog_changed", "工具目录已变更，请重新查询"), nil
	}
	ctx, cancel := context.WithTimeout(ctx, seconds(cfg.Timeout, 60))
	defer cancel()
	if ctx.Err() != nil {
		return nil, ctx.Err()
	}
	r, e := c.cs.CallTool(ctx, &mcp.CallToolParams{Name: in.Name, Arguments: raw})
	if e != nil || r == nil {
		c.dirty.Store(true)
		return unknownOutcome(), nil
	}
	return c.auth.result(r), nil
}

func (a credentials) result(r *mcp.CallToolResult) map[string]any {
	out := map[string]any{"isError": false}
	if r.IsError {
		out = failure("tool_error", "MCP 工具返回错误")
	}
	if r.StructuredContent != nil {
		out["structuredContent"] = a.scrub(r.StructuredContent)
	}
	var items []any
	for _, v := range r.Content {
		switch t := v.(type) {
		case *mcp.TextContent:
			var obj any
			if json.Unmarshal([]byte(t.Text), &obj) == nil {
				if r.StructuredContent != nil && reflect.DeepEqual(obj, r.StructuredContent) {
					continue
				}
				items = append(items, a.scrub(obj))
			} else {
				items = append(items, a.clean(t.Text))
			}
		case *mcp.ImageContent:
			items = append(items, map[string]any{"mime": a.clean(t.MIMEType), "bytes": len(t.Data)})
		case *mcp.AudioContent:
			items = append(items, map[string]any{"mime": a.clean(t.MIMEType), "bytes": len(t.Data)})
		case *mcp.EmbeddedResource:
			if t.Resource != nil {
				items = append(items, map[string]any{"mime": a.clean(t.Resource.MIMEType), "bytes": len(t.Resource.Blob) + len(t.Resource.Text)})
			}
		case *mcp.ResourceLink:
			items = append(items, map[string]any{"mime": a.clean(t.MIMEType), "bytes": t.Size})
		}
	}
	if len(items) > 0 {
		out["content"] = items
	}
	b, _ := json.Marshal(out)
	if len(b) > budget-2048 {
		out["truncated"] = true
		out["originalBytes"] = len(b)
		delete(out, "content")
		short, _ := json.Marshal(out)
		if len(short) > budget-2048 {
			delete(out, "structuredContent")
			out["preview"] = string(b[:6000])
		}
	}
	return out
}
