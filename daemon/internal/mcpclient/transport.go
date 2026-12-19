package mcpclient

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"io"
	"log/slog"
	"net"
	"net/http"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/arloor/tuka/daemon/internal/hostenv"
	"github.com/modelcontextprotocol/go-sdk/mcp"
	"golang.org/x/net/http/httpguts"
)

var (
	errAuth    = errors.New("认证失败，请检查请求头或凭据")
	errConnect = errors.New("MCP 连接或协议失败，请检查服务状态")
	errLaunch  = errors.New("启动失败，请确认程序绝对路径和工作目录，Windows 请使用 exe 或 Node 入口")
)

type credentials struct {
	values  map[string]string
	secrets []string
	scope   [32]byte
}

func resolve(c ServerConfig) (credentials, error) {
	a := credentials{values: map[string]string{}}
	values := c.Env
	if c.Type == "http" {
		values = c.Headers
	}
	for k, v := range values {
		var missing string
		v = ref.ReplaceAllStringFunc(v, func(s string) string {
			key := ref.FindStringSubmatch(s)[1]
			value, ok := os.LookupEnv(key)
			if !ok || hostenv.IsSensitiveKey(key) {
				missing = key
				return ""
			}
			a.secrets = append(a.secrets, value)
			return value
		})
		if missing != "" {
			return a, errors.New("环境变量不可用: " + missing)
		}
		if c.Type == "http" && !httpguts.ValidHeaderFieldValue(v) {
			return a, errors.New("请求头包含非法字符")
		}
		a.values[k] = v
		a.secrets = append(a.secrets, v)
		if strings.HasPrefix(strings.ToLower(v), "bearer ") {
			a.secrets = append(a.secrets, v[7:])
		}
	}
	b, _ := json.Marshal(a.values)
	a.scope = sha256.Sum256(b)
	for _, arg := range c.Args {
		if len(arg) > 4 && !strings.HasPrefix(arg, "-") {
			a.secrets = append(a.secrets, arg)
		}
		if _, v, ok := strings.Cut(arg, "="); ok {
			a.secrets = append(a.secrets, v)
		}
	}
	return a, nil
}

type commandTransport struct {
	mcp.CommandTransport
	kill func()
}

func (t *commandTransport) Connect(ctx context.Context) (mcp.Connection, error) {
	conn, e := t.CommandTransport.Connect(ctx)
	if e != nil {
		return nil, errLaunch
	}
	t.kill, e = track(t.Command)
	if e != nil {
		t.Command.Process.Kill()
		conn.Close()
		return nil, errLaunch
	}
	return conn, nil
}

func command(ctx context.Context, dir string, c ServerConfig, a credentials) (*commandTransport, error) {
	var env []string
	var path string
	for _, pair := range hostenv.LocalEnviron(ctx) {
		k, v, _ := strings.Cut(pair, "=")
		switch strings.ToUpper(k) {
		case "PATH":
			path = v
		case "HOME", "USERPROFILE", "SYSTEMROOT", "WINDIR", "APPDATA", "LOCALAPPDATA", "TMP", "TEMP", "TMPDIR", "LANG", "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY":
		default:
			continue
		}
		env = append(env, pair)
	}
	for k, v := range a.values {
		env = append(env, k+"="+v)
	}
	candidates := []string{c.Command}
	if !filepath.IsAbs(c.Command) {
		if filepath.Base(c.Command) != c.Command {
			return nil, errLaunch
		}
		candidates = nil
		for _, p := range filepath.SplitList(path) {
			if filepath.IsAbs(p) {
				candidates = append(candidates, filepath.Join(p, c.Command))
			}
		}
	}
	var bin string
	args := c.Args
	for _, p := range candidates {
		found, e := exec.LookPath(p)
		if e != nil {
			continue
		}
		if runtime.GOOS == "windows" && !strings.EqualFold(filepath.Ext(found), ".exe") {
			if !strings.EqualFold(filepath.Base(found), "npx.cmd") {
				return nil, errLaunch
			}
			base := filepath.Dir(found)
			found = filepath.Join(base, "node.exe")
			script := filepath.Join(base, "node_modules", "npm", "bin", "npx-cli.js")
			if _, e := os.Stat(script); e != nil {
				return nil, errLaunch
			}
			args = append([]string{script}, args...)
		}
		bin = found
		break
	}
	if bin == "" {
		return nil, errLaunch
	}
	cmd := exec.Command(bin, args...)
	cmd.Env = env
	cmd.Dir = c.Cwd
	if cmd.Dir == "" {
		cmd.Dir = filepath.Join(dir, "mcp-work")
		if os.MkdirAll(cmd.Dir, 0700) != nil {
			return nil, errLaunch
		}
		if st, e := os.Lstat(cmd.Dir); e != nil || !st.IsDir() {
			return nil, errLaunch
		}
	}
	prepare(cmd) // nil Stderr goes to the null device
	return &commandTransport{CommandTransport: mcp.CommandTransport{Command: cmd, TerminateDuration: 300 * time.Millisecond}}, nil
}

type fixedTarget struct {
	transport *http.Transport
	url       string
	headers   map[string]string
	denied    atomic.Bool
}

type limitedBody struct {
	io.ReadCloser
	left   int
	stream bool
	prev   byte
}

func (b *limitedBody) Read(p []byte) (int, error) {
	n, e := b.ReadCloser.Read(p)
	for i, c := range p[:n] {
		b.left--
		if b.left < 0 {
			return i, errors.New("MCP 响应超过限制")
		}
		if b.stream && c == '\n' && b.prev == '\n' {
			b.left = 8 << 20
		}
		if c != '\r' {
			b.prev = c
		}
	}
	return n, e
}

func (f *fixedTarget) RoundTrip(r *http.Request) (*http.Response, error) {
	if r.URL.String() != f.url {
		return nil, errConnect
	}
	r = r.Clone(r.Context())
	for k, v := range f.headers {
		r.Header.Set(k, v)
	}
	res, e := f.transport.RoundTrip(r)
	if e != nil {
		return nil, e
	}
	if res.StatusCode == 401 || res.StatusCode == 403 {
		f.denied.Store(true)
	}
	res.Body = &limitedBody{ReadCloser: res.Body, left: 8 << 20, stream: strings.HasPrefix(res.Header.Get("Content-Type"), "text/event-stream")}
	return res, nil
}

type connection struct {
	cs      *mcp.ClientSession
	auth    credentials
	cat     *Catalog
	dirty   atomic.Bool
	cleanup func()
	timer   *time.Timer
	lastUse time.Time
}

func (c *connection) close() {
	if c.timer != nil {
		c.timer.Stop()
	}
	// Let the SDK signal EOF (or DELETE the HTTP session) before reaping
	// launchers. A descendant holding a pipe must not block Close forever.
	cleanup := sync.OnceFunc(c.cleanup)
	fallback := time.AfterFunc(time.Second, cleanup)
	_ = c.cs.Close()
	fallback.Stop()
	cleanup()
}

func connect(ctx context.Context, dir string, c ServerConfig, a credentials) (*connection, error) {
	conn := &connection{auth: a}
	opts := &mcp.ClientOptions{Capabilities: &mcp.ClientCapabilities{}, Logger: slog.New(slog.DiscardHandler), MultiRoundTrip: &mcp.MultiRoundTripOptions{Disabled: true}, ToolListChangedHandler: func(context.Context, *mcp.ToolListChangedRequest) { conn.dirty.Store(true) }}
	client := mcp.NewClient(&mcp.Implementation{Name: "tuka", Version: "1"}, opts)
	var t mcp.Transport
	var target *fixedTarget
	if c.Type == "http" {
		tr := &http.Transport{Proxy: hostenv.ProxyFromEnvironment, DialContext: (&net.Dialer{Timeout: 10 * time.Second}).DialContext, TLSHandshakeTimeout: 10 * time.Second, ResponseHeaderTimeout: seconds(c.Timeout, 60), IdleConnTimeout: time.Minute}
		target = &fixedTarget{transport: tr, url: c.URL, headers: a.values}
		hc := &http.Client{Transport: target, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
		t = &mcp.StreamableClientTransport{Endpoint: c.URL, HTTPClient: hc, MaxRetries: -1}
		conn.cleanup = tr.CloseIdleConnections
	} else {
		cmd, e := command(ctx, dir, c, a)
		if e != nil {
			return nil, e
		}
		t = cmd
		conn.cleanup = func() {
			if cmd.kill != nil {
				cmd.kill()
			}
		}
	}
	var e error
	conn.cs, e = client.Connect(ctx, t, nil)
	if e != nil {
		conn.cleanup()
		if target != nil && target.denied.Load() {
			return nil, errAuth
		}
		if c.Type == "stdio" && errors.Is(e, errLaunch) {
			return nil, errLaunch
		}
		return nil, errConnect
	}
	go func() { _ = conn.cs.Wait(); conn.dirty.Store(true) }()
	return conn, nil
}

func seconds(n, def int) time.Duration {
	if n == 0 {
		n = def
	}
	return time.Duration(n) * time.Second
}
