// Exercise a linked tukad on the current platform, never an installed app.
// No user profile or real API keys. The only server is a loopback mock.
package main

import (
	"bufio"
	"bytes"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httptest"
	"os"
	"os/exec"
	"path/filepath"
	"regexp"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

var emulator = flag.String("qemu-x86", "", "optional qemu-user executable in a disposable Linux guest")
var waves = flag.Int("waves", 0, "run this many four-session rounds against a persistent encrypted daemon")
var interval = flag.Duration("interval", 10*time.Second, "time between the starts of concurrent rounds")
var marker = regexp.MustCompile("input-(lane[0-3]-turn[0-9]{6})")

type ready struct {
	Ready          bool
	Addr           string
	PID            int
	DataDir        string
	DatabaseLocked bool
}

func check(ok bool, reason string) {
	if !ok {
		panic(reason)
	}
}
func must(err error) {
	if err != nil {
		panic(err)
	}
}
func random(n int) []byte { b := make([]byte, n); _, err := rand.Read(b); must(err); return b }

type harness struct {
	root, bin, token string
	db               map[string]any
	model            *httptest.Server
	rounds           atomic.Int32
	last             [4]string
	expected         int32
}

func (h *harness) provider(w http.ResponseWriter, r *http.Request) {
	if r.Method == "GET" && strings.HasSuffix(r.URL.Path, "/models") {
		w.Header().Set("Content-Type", "application/json")
		fmt.Fprint(w, `{"object":"list","data":[{"id":"gpt-5","object":"model"}]}`)
		return
	}
	if r.Method != "POST" || !strings.HasSuffix(r.URL.Path, "/responses") {
		http.NotFound(w, r)
		return
	}
	var request struct {
		Tools []struct{ Name string }
		Input json.RawMessage
	}
	if json.NewDecoder(r.Body).Decode(&request) != nil {
		http.Error(w, "bad request", 400)
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	// A title request must not advance the tool script.
	active := false
	for _, t := range request.Tools {
		active = active || t.Name == "current_time"
	}
	output := `{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"fixture title"}]}`
	id := "title"
	if active {
		n := h.rounds.Add(1)
		id = fmt.Sprintf("request-%d", n)
		switch n {
		case 1:
			output = `{"type":"function_call","id":"fc_clock","call_id":"clock_1","name":"current_time","arguments":"{}"}`
		case 2:
			if !bytes.Contains(request.Input, []byte("function_call_output")) || !bytes.Contains(request.Input, []byte("clock_1")) {
				http.Error(w, "missing tool output", 400)
				return
			}
			output = `{"type":"message","id":"msg","role":"assistant","content":[{"type":"output_text","text":"offline-complete"}]}`
			fmt.Fprint(w, `data: {"type":"response.output_text.delta","item_id":"msg","output_index":0,"content_index":0,"delta":"offline-complete"}`+"\n\n")
		default:
			inputs := marker.FindAllSubmatchIndex(request.Input, -1)
			if *waves == 0 || len(inputs) == 0 {
				http.Error(w, "unexpected model call", 400)
				return
			}
			last := inputs[len(inputs)-1]
			key := string(request.Input[last[2]:last[3]])
			tail := request.Input[last[1]:]
			if !bytes.Contains(tail, []byte("function_call_output")) {
				output = fmt.Sprintf(`{"type":"function_call","id":"fc_%s","call_id":"clock_%s","name":"current_time","arguments":"{}"}`, key, key)
			} else if bytes.Contains(tail, []byte("clock_"+key)) {
				output = fmt.Sprintf(`{"type":"message","id":"msg_%s","role":"assistant","content":[{"type":"output_text","text":"done-%s"}]}`, key, key)
				fmt.Fprintf(w, "data: {\"type\":\"response.output_text.delta\",\"item_id\":\"msg_%s\",\"output_index\":0,\"content_index\":0,\"delta\":\"done-%s\"}\n\n", key, key)
			} else {
				http.Error(w, "unpaired receipt", 400)
				return
			}
		}
	}
	fmt.Fprintf(w, `data: {"type":"response.completed","response":{"id":%q,"status":"completed","output":[%s]}}`+"\n\n", id, output)
}

func (h *harness) command(ctx context.Context, args ...string) *exec.Cmd {
	bin := h.bin
	if *emulator != "" {
		args = append([]string{"-E", "LD_LIBRARY_PATH=/lib64", bin}, args...)
		bin = *emulator
	}
	cmd := exec.CommandContext(ctx, bin, args...)
	cmd.Dir = h.root
	cmd.Env = []string{"HOME=" + h.root, "USERPROFILE=" + h.root, "APPDATA=" + h.root, "LOCALAPPDATA=" + h.root,
		"TMPDIR=" + h.root, "TEMP=" + h.root, "TMP=" + h.root, "TUKA_HOSTENV_PROBE=1", "TUKA_BROWSER_RELAY_ADDR=127.0.0.1:0",
		"PATH=/usr/bin:/bin", "OPENAI_API_KEY=offline_fixture", "OPENAI_BASE_URL=" + h.model.URL + "/v1",
		"OPENAI_MODEL=gpt-5", "TUKA_DEFAULT_MODEL=openai", "TUKA_MEMORY_ENABLED=false", "TUKA_IDLE_COMPACTION_ENABLED=false",
		"HTTP_PROXY=http://127.0.0.1:1", "HTTPS_PROXY=http://127.0.0.1:1", "NO_PROXY=localhost,127.0.0.1,::1"}
	if key := os.Getenv("SYSTEMROOT"); key != "" {
		cmd.Env = append(cmd.Env, "SYSTEMROOT="+key, "WINDIR="+key)
	}
	return cmd
}

func (h *harness) cycle(headless bool, previous string) (session string) {
	timeout := 40 * time.Second
	if previous == "" {
		timeout += time.Duration(*waves) * (*interval + time.Second)
	}
	ctx, cancel := context.WithTimeout(context.Background(), timeout)
	defer cancel()
	data := filepath.Join(h.root, "data")
	args := []string{"--data-dir", data, "--workspace-dir", filepath.Join(h.root, "work"), "--builtin-skills-dir", filepath.Join(h.root, "skills"), "--addr", "127.0.0.1:0", "--watch-stdin", "--token-stdin", "--db-key-stdin"}
	if headless {
		args = append(args, "--headless")
	}
	cmd := h.command(ctx, args...)
	in, err := cmd.StdinPipe()
	must(err)
	out, err := cmd.StdoutPipe()
	must(err)
	must(cmd.Start())
	defer func() {
		if cmd.ProcessState == nil {
			in.Close()
			cmd.Process.Kill()
			cmd.Wait()
		}
	}()
	_, err = fmt.Fprintln(in, h.token)
	must(err)
	must(json.NewEncoder(in).Encode(h.db))
	var start ready
	if err := json.NewDecoder(out).Decode(&start); err != nil {
		log, _ := os.ReadFile(filepath.Join(data, "logs", "tukad.log"))
		check(!bytes.Contains(log, []byte("ripgrep executable is not available")), "place rg next to tukad before running")
		panic("missing ready handshake")
	}
	host, _, err := net.SplitHostPort(start.Addr)
	check(err == nil && net.ParseIP(host).IsLoopback() && start.Ready && !start.DatabaseLocked && start.PID > 0 && filepath.Clean(start.DataDir) == data, "handshake")
	client := &http.Client{Timeout: 25 * time.Second, Transport: &http.Transport{}, CheckRedirect: func(*http.Request, []*http.Request) error { return http.ErrUseLastResponse }}
	defer client.CloseIdleConnections()
	request := func(method, path, token, user, body string, want int) string {
		req, err := http.NewRequestWithContext(ctx, method, "http://"+start.Addr+"/api/chat/"+path, strings.NewReader(body))
		must(err)
		req.Header.Set("Authorization", "Bearer "+token)
		req.Header.Set("X-Tuka-User-ID", user)
		if body != "" {
			req.Header.Set("Content-Type", "application/json")
		}
		resp, err := client.Do(req)
		must(err)
		defer resp.Body.Close()
		raw, err := io.ReadAll(io.LimitReader(resp.Body, 8<<20))
		must(err)
		check(resp.StatusCode == want, fmt.Sprintf("unexpected %s HTTP %d, want %d", path, resp.StatusCode, want))
		return string(raw)
	}
	request("GET", "sessions", "wrong", "local", "", 401)
	features := request("GET", "capabilities", h.token, "local", "", 200)
	check(strings.Contains(features, "features"), "capabilities")
	if previous == "" {
		body := request("POST", "run_sse", h.token, "local", `{"message":"exercise clock","model":"openai"}`, 200)
		check(strings.Contains(body, "event: done") && strings.Contains(body, "offline-complete") && !strings.Contains(body, "event: error") && h.rounds.Load() == 2, fmt.Sprintf("incomplete SSE, calls %d, error=%t", h.rounds.Load(), strings.Contains(body, "event: error")))
		scan := bufio.NewScanner(strings.NewReader(body))
		for scan.Scan() {
			if s, ok := strings.CutPrefix(scan.Text(), "data: "); ok {
				var item struct{ SessionID string }
				if json.Unmarshal([]byte(s), &item) == nil && item.SessionID != "" {
					session = item.SessionID
					break
				}
			}
		}
	} else {
		session = previous
	}
	check(session != "" && !strings.ContainsAny(session, "/?#"), "session id")
	path := "sessions/" + session
	detail := request("GET", path, h.token, "local", "", 200)
	check(strings.Contains(detail, "offline-complete") && strings.Contains(detail, "current_time"), "lost durable content")
	request("GET", path, h.token, "other", "", map[bool]int{true: 403, false: 404}[headless])
	if *waves > 0 {
		if previous == "" {
			h.exercise(start.PID, request)
		}
		for lane, id := range h.last {
			detail := request("GET", "sessions/"+id, h.token, "local", "", 200)
			check(strings.Contains(detail, fmt.Sprintf("done-lane%d-turn%06d", lane, *waves-1)), "missing last result")
			for other := range h.last {
				check(lane == other || !strings.Contains(detail, fmt.Sprintf("done-lane%d-", other)), "cross-session history")
			}
		}
	}
	// A second process, even with the right key, must not take the DB.
	verify := func(expected bool, cred map[string]any) {
		cmd := h.command(ctx, "db", "verify", "--json", "--data-dir", data, "--db-key-stdin")
		buf, err := json.Marshal(cred)
		must(err)
		cmd.Stdin = bytes.NewReader(append(buf, '\n'))
		result, err := cmd.Output()
		if !expected {
			var exit *exec.ExitError
			check(errors.As(err, &exit) && exit.ExitCode() == 1, "bad verification result")
			return
		}
		must(err)
		var got struct{ Format string }
		must(json.Unmarshal(result, &got))
		check(got.Format == map[bool]string{false: "plain", true: "sqlcipher4"}[h.db["mode"] == "encrypted"], "unexpected format")
	}
	verify(false, h.db)
	must(in.Close())
	must(cmd.Wait())
	verify(true, h.db)
	if h.db["mode"] == "encrypted" {
		verify(false, map[string]any{"version": 1, "mode": "plain"})
		verify(false, map[string]any{"version": 1, "mode": "encrypted", "databaseId": h.db["databaseId"], "key": random(32), "keyProvider": "external"})
	}
	check(h.rounds.Load() == h.expected, "unexpected regeneration")
	return session
}

// Sustain overlapping turns in four real sessions, periodically roll all four
// over and retain their history. A response for a different turn cannot pass
// the per-lane key check, even when the other three clients are still reading.
func (h *harness) exercise(pid int, request func(string, string, string, string, string, int) string) {
	start := time.Now()
	for wave := range *waves {
		if wave%16 == 0 {
			h.last = [4]string{}
		}
		var group sync.WaitGroup
		var failures [4]any
		for lane := range h.last {
			group.Go(func() {
				// Unwind on the owner after joining, so its deferred process
				// cleanup and removal of the isolated database always run.
				defer func() { failures[lane] = recover() }()
				key := fmt.Sprintf("lane%d-turn%06d", lane, wave)
				args := map[string]string{"model": "openai", "message": "input-" + key}
				if h.last[lane] != "" {
					args["sessionId"] = h.last[lane]
				}
				data, err := json.Marshal(args)
				must(err)
				body := request("POST", "run_sse", h.token, "local", string(data), 200)
				check(strings.Count(body, "event: done") == 1 && strings.Contains(body, "done-"+key) && !strings.Contains(body, "event: error"), "invalid concurrent SSE")
				var id string
				scan := bufio.NewScanner(strings.NewReader(body))
				for scan.Scan() {
					if data, ok := strings.CutPrefix(scan.Text(), "data: "); ok {
						var item struct{ SessionID string }
						if json.Unmarshal([]byte(data), &item) == nil && item.SessionID != "" {
							id = item.SessionID
							break
						}
					}
				}
				check(id != "" && !strings.ContainsAny(id, "/?#") && (h.last[lane] == "" || id == h.last[lane]), "session changed")
				h.last[lane] = id
			})
		}
		group.Wait()
		for _, err := range failures {
			if err != nil {
				panic(err)
			}
		}
		h.expected += 2 * int32(len(h.last))
		check(h.rounds.Load() == h.expected, "incorrect model calls")
		for i, id := range h.last {
			for _, other := range h.last[:i] {
				check(other != id, "concurrent sessions collided")
			}
		}
		if wave == 0 || (wave+1)%30 == 0 || wave+1 == *waves {
			usage, err := exec.Command("/bin/ps", "-o", "rss=", "-p", strconv.Itoa(pid)).Output()
			must(err)
			kb, err := strconv.Atoi(strings.TrimSpace(string(usage)))
			must(err)
			check(kb > 0, "empty RSS")
			fmt.Printf("SAMPLE waves=%d calls=%d rss_kib=%d elapsed_ms=%d\n", wave+1, h.expected, kb, time.Since(start).Milliseconds())
		}
		if wave+1 < *waves {
			time.Sleep(time.Until(start.Add(time.Duration(wave+1) * *interval)))
		}
	}
}

func run(binary string, headless, encrypted bool) {
	root, err := os.MkdirTemp("", "harness-launch-")
	must(err)
	defer os.RemoveAll(root)
	for _, name := range []string{"data", "skills", "work"} {
		must(os.Mkdir(filepath.Join(root, name), 0700))
	}
	h := harness{root: root, bin: binary, expected: 2, token: hex.EncodeToString(random(32)), db: map[string]any{"version": 1, "mode": "plain"}}
	if encrypted {
		h.db = map[string]any{"version": 1, "mode": "encrypted", "databaseId": hex.EncodeToString(random(16)), "key": random(32), "keyProvider": "external"}
	}
	h.model = httptest.NewServer(http.HandlerFunc(h.provider))
	defer h.model.Close()
	session := h.cycle(headless, "")
	h.cycle(headless, session)
	if *waves > 0 {
		fmt.Printf("PASS waves=%d turns=%d model_calls=%d encrypted, concurrent sessions, reconnect, isolation, lock, restart, shutdown\n", *waves, h.expected/2, h.expected)
		return
	}
	fmt.Printf("PASS headless=%t cipher=%t auth, capabilities, 2 model calls, tool, SSE, lock, restart, isolation, shutdown\n", headless, encrypted)
}
func main() {
	flag.Parse()
	check(flag.NArg() == 1, "specify isolated tukad binary")
	bin, err := filepath.Abs(flag.Arg(0))
	must(err)
	if *waves != 0 {
		check(*waves > 0 && *waves <= 100000 && *interval >= 100*time.Millisecond && *interval <= time.Minute, "invalid sustained test")
		check(*waves <= 7 || *interval >= 10*time.Second, "keep sustained traffic below 30 starts/minute")
		run(bin, true, true)
		return
	}
	for _, headless := range []bool{true, false} {
		for _, cipher := range []bool{false, true} {
			run(bin, headless, cipher)
		}
	}
}
