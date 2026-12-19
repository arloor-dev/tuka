package mcpclient

import (
	"bytes"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net"
	"net/url"
	"path/filepath"
	"regexp"
	"slices"
	"strings"

	"golang.org/x/net/http/httpguts"
)

var (
	ErrConflict = errors.New("配置已变更或服务已存在，请刷新后重试")
	ErrStore    = errors.New("无法安全读写 mcp.json，请检查文件格式和权限")
	ErrMissing  = errors.New("服务不存在或不可用")
	ErrInvalid  = errors.New("JSON 格式无效、字段未知或重复")
	idPattern   = regexp.MustCompile("^[a-zA-Z0-9_.-]{1,64}$")
	envKey      = regexp.MustCompile("^[a-zA-Z_][a-zA-Z0-9_]*$")
	ref         = regexp.MustCompile(`\$\{env:([a-zA-Z_][a-zA-Z0-9_]*)\}`)
)

type ServerConfig struct {
	Type     string            `json:"type,omitempty"`
	Command  string            `json:"command,omitempty"`
	Args     []string          `json:"args,omitempty"`
	Cwd      string            `json:"cwd,omitempty"`
	Env      map[string]string `json:"env,omitempty"`
	URL      string            `json:"url,omitempty"`
	Headers  map[string]string `json:"headers,omitempty"`
	Startup  int               `json:"startupTimeoutSeconds,omitempty"`
	Timeout  int               `json:"timeoutSeconds,omitempty"`
	Disabled []string          `json:"disabledTools,omitempty"`
}

type Draft struct {
	ServerConfig
	Enabled     bool     `json:"enabled"` // ignored, including on overwrite
	KeepArgs    bool     `json:"keepArgs,omitempty"`
	KeepEnv     []string `json:"keepEnv,omitempty"`
	KeepHeaders []string `json:"keepHeaders,omitempty"`
}

type Import struct {
	Servers  map[string]Draft  `json:"mcpServers"`
	Expected map[string]string `json:"revisions,omitempty"`
}

// Check duplicate keys before encoding/json can silently replace them.
func checkValue(d *json.Decoder, depth int, config bool) error {
	t, e := d.Token()
	if e != nil || depth > 96 || config && t == nil {
		return ErrInvalid
	}
	if t != json.Delim('{') && t != json.Delim('[') {
		return nil
	}
	names := map[string]bool{}
	for d.More() {
		if t == json.Delim('{') {
			k, e := d.Token()
			s, ok := k.(string)
			if e != nil || !ok {
				return ErrInvalid
			}
			if config {
				s = strings.ToLower(s)
			}
			if names[s] {
				return ErrInvalid
			}
			names[s] = true
		}
		if e := checkValue(d, depth+1, config); e != nil {
			return e
		}
	}
	_, e = d.Token()
	return e
}

func Decode(b []byte, out any) error {
	d := json.NewDecoder(bytes.NewReader(b))
	d.UseNumber()
	if checkValue(d, 0, true) != nil {
		return ErrInvalid
	}
	if _, e := d.Token(); e != io.EOF {
		return ErrInvalid
	}
	d = json.NewDecoder(bytes.NewReader(b))
	d.DisallowUnknownFields()
	if d.Decode(out) != nil {
		return ErrInvalid
	}
	return nil
}

func (c *ServerConfig) validate(id string) error {
	bad := func(field string) error { return fmt.Errorf("%s.%s 配置无效", id, field) }
	if !idPattern.MatchString(id) || id == "." || id == ".." {
		return errors.New("服务 ID 无效")
	}
	if c.Startup < 0 || c.Startup > 120 {
		return bad("startupTimeoutSeconds")
	}
	if c.Timeout < 0 || c.Timeout > 600 {
		return bad("timeoutSeconds")
	}
	if c.Type == "streamable-http" {
		c.Type = "http"
	}
	if c.Type == "" {
		if c.URL != "" {
			c.Type = "http"
		} else {
			c.Type = "stdio"
		}
	}
	if c.Type == "stdio" {
		if len(c.Args) > 1024 || strings.TrimSpace(c.Command) == "" || c.URL != "" || c.Headers != nil {
			return bad("command/url/headers")
		}
		if c.Cwd != "" && !filepath.IsAbs(c.Cwd) {
			return bad("cwd")
		}
		for _, s := range append([]string{c.Cwd, c.Command}, c.Args...) {
			if strings.ContainsAny(s, "\x00\r\n") || strings.Contains(s, "${") {
				return bad("command/args/cwd")
			}
		}
	} else if c.Type == "http" {
		u, e := url.Parse(c.URL)
		if e != nil || u.Hostname() == "" || u.User != nil || u.RawQuery != "" || u.Fragment != "" || strings.Contains(c.URL, "${") || u.Scheme != "https" && !(u.Scheme == "http" && (net.ParseIP(u.Hostname()).IsLoopback() || u.Hostname() == "localhost")) {
			return bad("url")
		}
		if c.Command != "" || c.Args != nil || c.Env != nil || c.Cwd != "" {
			return bad("command/args/env/cwd")
		}
	} else {
		return bad("type")
	}
	for kind, values := range map[string]map[string]string{"headers": c.Headers, "env": c.Env} {
		if len(values) > 128 {
			return bad(kind)
		}
		seen := map[string]bool{}
		for k, v := range values {
			key := strings.ToLower(k)
			if len(k) > 128 || seen[key] || strings.Contains(ref.ReplaceAllString(v, ""), "${") || strings.ContainsRune(v, 0) {
				return bad(kind)
			}
			seen[key] = true
			if kind == "env" {
				if !envKey.MatchString(k) {
					return bad(kind)
				}
				continue
			}
			if !httpguts.ValidHeaderFieldName(k) || !httpguts.ValidHeaderFieldValue(v) || strings.HasPrefix(key, "mcp-") || strings.HasPrefix(key, "proxy-") || strings.HasPrefix(key, "content-") {
				return bad(kind)
			}
			switch key {
			case "host", "connection", "upgrade", "te", "transfer-encoding", "trailer", "accept", "accept-encoding", "origin", "expect", "last-event-id", "idempotency-key", "x-idempotency-key":
				return bad(kind)
			}
		}
	}
	if len(c.Disabled) > 1000 {
		return bad("disabledTools")
	}
	for _, n := range c.Disabled {
		if strings.TrimSpace(n) == "" || len(n) > 256 {
			return bad("disabledTools")
		}
	}
	slices.Sort(c.Disabled)
	c.Disabled = slices.Compact(c.Disabled)
	return nil
}

func (c ServerConfig) binding() string {
	c.Disabled = nil
	c.Startup = 0
	c.Timeout = 0
	b, _ := json.Marshal(c)
	return fmt.Sprintf("%x", sha256.Sum256(b))
}

func (d *Draft) merge(old ServerConfig) error {
	if d.KeepArgs {
		if d.Args != nil {
			return ErrInvalid
		}
		d.Args = old.Args
	}
	for _, f := range []struct {
		keys []string
		src  map[string]string
		dst  *map[string]string
	}{{d.KeepEnv, old.Env, &d.Env}, {d.KeepHeaders, old.Headers, &d.Headers}} {
		for _, k := range f.keys {
			v, ok := f.src[k]
			_, dup := (*f.dst)[k]
			if !ok || dup {
				return ErrInvalid
			}
			if *f.dst == nil {
				*f.dst = map[string]string{}
			}
			(*f.dst)[k] = v
		}
	}
	return nil
}
