package api

import (
	"bufio"
	"context"
	"encoding/json"
	"errors"
	"iter"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

// titleFixtureModel is a fake model.LLM for title generation tests.
type titleFixtureModel struct {
	mu    sync.Mutex
	calls int
	text  string
	err   error
	fail  int
	gate  <-chan struct{}
}

func (*titleFixtureModel) Capabilities() model.Capabilities { return model.Capabilities{} }

func (m *titleFixtureModel) Name() string { return "title-fixture" }

func (m *titleFixtureModel) GenerateContent(ctx context.Context, _ *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.mu.Lock()
	m.calls++
	call, text, err, failN, gate := m.calls, m.text, m.err, m.fail, m.gate
	m.mu.Unlock()
	return func(yield func(*model.LLMResponse, error) bool) {
		if gate != nil {
			select {
			case <-gate:
			case <-ctx.Done():
				yield(nil, ctx.Err())
				return
			}
		}
		if failN > 0 && call <= failN || failN == 0 && err != nil {
			if err == nil {
				err = errors.New("title fixture failure")
			}
			yield(nil, err)
			return
		}
		yield(&model.LLMResponse{
			Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: text}}},
		}, nil)
	}
}

func (m *titleFixtureModel) callCount() int {
	m.mu.Lock()
	defer m.mu.Unlock()
	return m.calls
}

func withTitleGenerator(fake *titleFixtureModel) func(*Config) {
	return func(cfg *Config) {
		cfg.TitleGenerator = &TitleGenerator{Model: fake, ModelName: fake.Name(), Timeout: 5 * time.Second}
	}
}

const longFirstMessage = "请详细比较MySQL和PostgreSQL在事务处理能力、索引实现、复制方案、水平扩展性和日常运维成本等各方面的优缺点，并给出选型建议"

func runNewSession(t *testing.T, server *Server, message string) []sseFrame {
	t.Helper()
	payload, err := json.Marshal(map[string]string{"message": message})
	if err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", strings.NewReader(string(payload)))
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("status = %d, body = %s", recorder.Code, recorder.Body.String())
	}
	return parseSSE(t, recorder.Body.Bytes())
}

func sessionFrames(frames []sseFrame) []sseFrame {
	var result []sseFrame
	for _, frame := range frames {
		if frame.Name == "session" {
			result = append(result, frame)
		}
	}
	return result
}

func frameTitle(t *testing.T, frame sseFrame) (sessionID, title string) {
	t.Helper()
	var payload struct {
		SessionID string `json:"sessionId"`
		Title     string `json:"title"`
	}
	if err := json.Unmarshal(frame.Data, &payload); err != nil {
		t.Fatal(err)
	}
	return payload.SessionID, payload.Title
}

func storedTitle(t *testing.T, server *Server, sessionID string) string {
	t.Helper()
	request := httptest.NewRequest(http.MethodGet, "/api/chat/sessions/"+sessionID, nil)
	setTestIdentity(request, "test-user")
	recorder := httptest.NewRecorder()
	server.ServeHTTP(recorder, request)
	if recorder.Code != http.StatusOK {
		t.Fatalf("detail status = %d, body = %s", recorder.Code, recorder.Body.String())
	}
	var detail struct {
		Session SessionSummary `json:"session"`
	}
	if err := json.Unmarshal(recorder.Body.Bytes(), &detail); err != nil {
		t.Fatal(err)
	}
	return detail.Session.Title
}

func TestRunSSEGeneratesTitleForFirstMessageAtThreshold(t *testing.T) {
	fake := &titleFixtureModel{text: "MySQL 与 PostgreSQL 选型对比"}
	server, _ := testServer(t, withTitleGenerator(fake))

	message := "12345678"
	frames := runNewSession(t, server, message)
	sessions := sessionFrames(frames)
	if len(sessions) != 2 {
		t.Fatalf("session frames = %d, want 2: %#v", len(sessions), frames)
	}
	sessionID, firstTitle := frameTitle(t, sessions[0])
	if firstTitle != deriveTitle(message) {
		t.Fatalf("first frame title = %q, want fallback %q", firstTitle, deriveTitle(message))
	}
	secondID, secondTitle := frameTitle(t, sessions[1])
	if secondID != sessionID || secondTitle != "MySQL 与 PostgreSQL 选型对比" {
		t.Fatalf("second frame = (%q, %q)", secondID, secondTitle)
	}
	if got := storedTitle(t, server, sessionID); got != "MySQL 与 PostgreSQL 选型对比" {
		t.Fatalf("stored title = %q", got)
	}
}

func TestRunSSEKeepsDirectTitleBelowGenerationThreshold(t *testing.T) {
	fake := &titleFixtureModel{text: "不应被调用"}
	server, _ := testServer(t, withTitleGenerator(fake))

	frames := runNewSession(t, server, "1234567")
	sessions := sessionFrames(frames)
	if len(sessions) != 1 {
		t.Fatalf("session frames = %d, want 1", len(sessions))
	}
	sessionID, title := frameTitle(t, sessions[0])
	if title != "1234567" {
		t.Fatalf("title = %q", title)
	}
	if fake.callCount() != 0 {
		t.Fatalf("title model called %d times for a short message", fake.callCount())
	}
	if got := storedTitle(t, server, sessionID); got != title {
		t.Fatalf("stored title = %q", got)
	}
}

func TestRunSSEFallsBackToTruncatedTitleWhenModelFails(t *testing.T) {
	fake := &titleFixtureModel{err: errors.New("model unavailable")}
	server, _ := testServer(t, withTitleGenerator(fake))

	frames := runNewSession(t, server, longFirstMessage)
	sessions := sessionFrames(frames)
	if len(sessions) != 1 {
		t.Fatalf("session frames = %d, want 1", len(sessions))
	}
	sessionID, title := frameTitle(t, sessions[0])
	if title != deriveTitle(longFirstMessage) {
		t.Fatalf("title = %q, want truncated fallback", title)
	}
	if got := storedTitle(t, server, sessionID); got != title {
		t.Fatalf("stored title = %q", got)
	}
}

func waitForTitleUpdatedEvent(t *testing.T, sub <-chan GlobalEvent, timeout time.Duration) (string, string) {
	t.Helper()
	deadline := time.After(timeout)
	for {
		select {
		case evt := <-sub:
			if evt.Type != "session_title_updated" {
				continue
			}
			sid, _ := evt.Payload["sessionId"].(string)
			title, _ := evt.Payload["title"].(string)
			return sid, title
		case <-deadline:
			t.Fatal("timed out waiting for session_title_updated hub event")
		}
	}
}

func TestRunSSERewritesTitleWhileLongRunIsStillInProgress(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(context.Background(), filepath.Join(t.TempDir(), "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	agentStarted := make(chan struct{}, 1)
	releaseAgent := make(chan struct{})
	slowAgent, err := agent.New(agent.Config{
		Name: "slow_browser_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				step1 := session.NewEvent(ctx, ctx.InvocationID())
				step1.Author = "slow_browser_agent"
				step1.LLMResponse = model.LLMResponse{
					Content: genai.NewContentFromText("正在调用浏览器子代理", genai.RoleModel),
				}
				if !yield(step1, nil) {
					return
				}
				select {
				case agentStarted <- struct{}{}:
				default:
				}
				<-releaseAgent
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "slow_browser_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText("浏览器任务已完成", genai.RoleModel),
					TurnComplete: true,
				}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: slowAgent, SessionService: services.Sessions, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	hub := NewEventHub()
	subID, sub := hub.subscribe()
	defer hub.unsubscribe(subID)

	fakeTitle := &titleFixtureModel{text: "浏览器订单排查任务"}
	server, err := NewServer(Config{
		AppName:        "tuka",
		Runner:         adkRunner,
		Sessions:       services.Sessions,
		InternalAPIKey: testInternalAPIKey,
		Events:         hub,
		TitleGenerator: &TitleGenerator{Model: fakeTitle, ModelName: fakeTitle.Name(), Timeout: 5 * time.Second},
	})
	if err != nil {
		t.Fatal(err)
	}

	ts := httptest.NewServer(server)
	defer ts.Close()

	payload, _ := json.Marshal(map[string]string{"message": longFirstMessage})
	req, err := http.NewRequest(http.MethodPost, ts.URL+"/api/chat/run_sse", strings.NewReader(string(payload)))
	if err != nil {
		t.Fatal(err)
	}
	setTestIdentity(req, "test-user")
	resp, err := ts.Client().Do(req)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = resp.Body.Close() }()

	framesCh := make(chan sseFrame, 16)
	readDone := make(chan error, 1)
	go func() {
		defer close(framesCh)
		scanner := bufio.NewScanner(resp.Body)
		var eventName string
		var dataLines []string
		for scanner.Scan() {
			line := scanner.Text()
			if line == "" {
				if eventName != "" {
					framesCh <- sseFrame{Name: eventName, Data: []byte(strings.Join(dataLines, "\n"))}
				}
				eventName = ""
				dataLines = nil
				continue
			}
			if strings.HasPrefix(line, "event:") {
				eventName = strings.TrimSpace(strings.TrimPrefix(line, "event:"))
			} else if strings.HasPrefix(line, "data:") {
				dataLines = append(dataLines, strings.TrimSpace(strings.TrimPrefix(line, "data:")))
			}
		}
		readDone <- scanner.Err()
	}()

	select {
	case <-agentStarted:
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for slow agent to start")
	}

	// Wait for the rewritten session frame BEFORE releasing the long-running agent!
	var sessionID string
	var sawInitial, sawRewritten bool
	deadline := time.After(3 * time.Second)
	for !sawRewritten {
		select {
		case frame, ok := <-framesCh:
			if !ok {
				t.Fatal("SSE stream ended before rewritten title arrived")
			}
			if frame.Name == "error" {
				t.Fatalf("unexpected error frame mid-run: %s", string(frame.Data))
			}
			if frame.Name == "session" {
				sid, title := frameTitle(t, frame)
				if !sawInitial {
					sawInitial = true
					sessionID = sid
					if title != deriveTitle(longFirstMessage) {
						t.Fatalf("initial title = %q, want %q", title, deriveTitle(longFirstMessage))
					}
				} else {
					if sid != sessionID || title != "浏览器订单排查任务" {
						t.Fatalf("rewritten session frame = (%q, %q)", sid, title)
					}
					sawRewritten = true
				}
			}
		case <-deadline:
			t.Fatal("timed out waiting for mid-run rewritten session frame while agent is still running")
		}
	}

	// Verify hub event and SQLite persistence ALSO happened before agent completion.
	hubSID, hubTitle := waitForTitleUpdatedEvent(t, sub, 2*time.Second)
	if hubSID != sessionID || hubTitle != "浏览器订单排查任务" {
		t.Fatalf("hub event = (%q, %q)", hubSID, hubTitle)
	}
	if got := storedTitle(t, server, sessionID); got != "浏览器订单排查任务" {
		t.Fatalf("SQLite stored title mid-run = %q, want %q", got, "浏览器订单排查任务")
	}

	// Release the long-running agent; subsequent AppendEvent must NOT fail with stale session error.
	close(releaseAgent)
	sawDone := false
	sawFinalText := false
	for frame := range framesCh {
		if frame.Name == "error" {
			t.Fatalf("agent failed after mid-run title persist (stale session?): %s", string(frame.Data))
		}
		if frame.Name == "event" && strings.Contains(string(frame.Data), "浏览器任务已完成") {
			sawFinalText = true
		}
		if frame.Name == "done" {
			sawDone = true
		}
	}
	if err := <-readDone; err != nil {
		t.Fatalf("read SSE stream: %v", err)
	}
	if !sawDone || !sawFinalText {
		t.Fatalf("sawDone=%v sawFinalText=%v", sawDone, sawFinalText)
	}
	if got := storedTitle(t, server, sessionID); got != "浏览器订单排查任务" {
		t.Fatalf("SQLite stored title after completion = %q, want %q", got, "浏览器订单排查任务")
	}
}

func TestRunSSESlowTitlePersistsAfterFastRunCompletes(t *testing.T) {
	origWait := titleApplyWait
	titleApplyWait = 25 * time.Millisecond
	t.Cleanup(func() { titleApplyWait = origWait })

	hub := NewEventHub()
	subID, sub := hub.subscribe()
	defer hub.unsubscribe(subID)

	releaseTitle := make(chan struct{})
	fake := &titleFixtureModel{text: "迟到异步落库标题", gate: releaseTitle}
	server, _ := testServer(t, withTitleGenerator(fake), func(cfg *Config) { cfg.Events = hub })

	frames := runNewSession(t, server, longFirstMessage)
	sessions := sessionFrames(frames)
	if len(sessions) != 1 {
		t.Fatalf("session frames before done = %d, want 1", len(sessions))
	}
	sessionID, initialTitle := frameTitle(t, sessions[0])
	if initialTitle != deriveTitle(longFirstMessage) {
		t.Fatalf("initial title = %q", initialTitle)
	}

	// Unblock the slow title generator after the HTTP handler has already returned.
	close(releaseTitle)
	hubSID, hubTitle := waitForTitleUpdatedEvent(t, sub, 2*time.Second)
	if hubSID != sessionID || hubTitle != "迟到异步落库标题" {
		t.Fatalf("hub event = (%q, %q)", hubSID, hubTitle)
	}
	if got := storedTitle(t, server, sessionID); got != "迟到异步落库标题" {
		t.Fatalf("stored title = %q, want %q", got, "迟到异步落库标题")
	}
}

func TestAsyncTitleRewriteSkipsManuallyRenamedSession(t *testing.T) {
	server, _ := testServer(t)
	frames := runNewSession(t, server, "请比较两种数据库的优缺点")
	sessionID, initialTitle := frameTitle(t, sessionFrames(frames)[0])

	renameReq := httptest.NewRequest(http.MethodPatch, "/api/chat/sessions/"+sessionID, strings.NewReader(`{"title":"用户手动命名"}`))
	setTestIdentity(renameReq, "test-user")
	renameRec := httptest.NewRecorder()
	server.ServeHTTP(renameRec, renameReq)
	if renameRec.Code != http.StatusOK {
		t.Fatalf("rename status = %d, body = %s", renameRec.Code, renameRec.Body.String())
	}

	persisted, err := server.persistGeneratedTitle(context.Background(), "test-user", sessionID, initialTitle, "不应覆盖的标题")
	if err != nil {
		t.Fatalf("persistGeneratedTitle err = %v", err)
	}
	if persisted {
		t.Fatal("expected generated title to be skipped after manual rename")
	}
	if got := storedTitle(t, server, sessionID); got != "用户手动命名" {
		t.Fatalf("stored title = %q, want %q", got, "用户手动命名")
	}
}

func TestAsyncTitleRewritePersistsAfterStreamClosed(t *testing.T) {
	hub := NewEventHub()
	subID, sub := hub.subscribe()
	defer hub.unsubscribe(subID)

	server, _ := testServer(t, func(cfg *Config) { cfg.Events = hub })
	frames := runNewSession(t, server, "请比较两种数据库的优缺点")
	sessionID, initialTitle := frameTitle(t, sessionFrames(frames)[0])

	recorder := httptest.NewRecorder()
	stream := &sseStreamWriter{w: recorder, flusher: recorder, timeout: time.Second}
	stream.close()

	fake := &titleFixtureModel{text: "断连后生成的新标题"}
	done := server.startAsyncTitleRewrite("test-user", sessionID, initialTitle, &TitleGenerator{
		Model: fake, ModelName: fake.Name(), Timeout: time.Second,
	}, longFirstMessage, stream)
	<-done

	if recorder.Body.Len() != 0 {
		t.Fatalf("closed stream should not receive bytes, got %q", recorder.Body.String())
	}
	if got := storedTitle(t, server, sessionID); got != "断连后生成的新标题" {
		t.Fatalf("stored title = %q, want %q", got, "断连后生成的新标题")
	}
	hubSID, hubTitle := waitForTitleUpdatedEvent(t, sub, 2*time.Second)
	if hubSID != sessionID || hubTitle != "断连后生成的新标题" {
		t.Fatalf("hub event = (%q, %q)", hubSID, hubTitle)
	}
}

func TestSanitizeTitle(t *testing.T) {
	cases := []struct {
		name string
		raw  string
		want string
	}{
		{name: "plain", raw: "数据库选型对比", want: "数据库选型对比"},
		{name: "quoted", raw: "“数据库选型对比”", want: "数据库选型对比"},
		{name: "trailing punctuation", raw: "数据库选型对比。", want: "数据库选型对比"},
		{name: "whitespace", raw: "  数据库  选型  对比  ", want: "数据库 选型 对比"},
		{name: "first line", raw: "数据库选型对比\n后面是解释", want: "数据库选型对比"},
		{name: "prefix", raw: "标题：数据库选型对比", want: "数据库选型对比"},
		{name: "english prefix", raw: "Title: Database comparison", want: "Database comparison"},
		{name: "markdown", raw: "**数据库选型对比**", want: "数据库选型对比"},
		{name: "long", raw: "这是一个长度远远超过三十个字符限制的会话标题需要被截断处理才行", want: "这是一个长度远远超过三十个字符限制的会话标题需要被截断处理…"},
		{name: "empty", raw: "  ", want: ""},
		{name: "only quotes", raw: "“”", want: ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			if got := sanitizeTitle(tc.raw); got != tc.want {
				t.Fatalf("sanitizeTitle(%q) = %q, want %q", tc.raw, got, tc.want)
			}
		})
	}
}

func TestTitleGeneratorGenerate(t *testing.T) {
	fake := &titleFixtureModel{text: "  “数据库选型对比”。 \n"}
	generator := &TitleGenerator{Model: fake, ModelName: fake.Name(), Timeout: 5 * time.Second}
	title, err := generator.Generate(context.Background(), longFirstMessage)
	if err != nil {
		t.Fatal(err)
	}
	if title != "数据库选型对比" {
		t.Fatalf("title = %q", title)
	}
}

func TestTitleGeneratorRejectsEmptyOutput(t *testing.T) {
	generator := &TitleGenerator{Model: &titleFixtureModel{text: " “” "}, ModelName: "title-fixture", Timeout: 5 * time.Second}
	if _, err := generator.Generate(context.Background(), longFirstMessage); !errors.Is(err, errEmptyTitle) {
		t.Fatal("expected an error for an empty sanitized title")
	}
}

func TestTruncateBytesKeepsRunesIntact(t *testing.T) {
	if got := truncateBytes("你好世界", 5); got != "你" {
		t.Fatalf("truncateBytes = %q", got)
	}
	if got := truncateBytes("短", 16); got != "短" {
		t.Fatalf("truncateBytes = %q", got)
	}
}

func TestRunSSERetriesTitleAfterTransientFailure(t *testing.T) {
	fake := &titleFixtureModel{
		text: "MySQL 与 PostgreSQL 选型对比",
		err:  &contracts.Error{Code: contracts.ErrRateLimited, Message: "slow down", Retryable: true},
		fail: 1,
	}
	server, _ := testServer(t, withTitleGenerator(fake))

	frames := runNewSession(t, server, longFirstMessage)
	sessions := sessionFrames(frames)
	if len(sessions) != 2 {
		t.Fatalf("session frames = %d, want 2: %#v", len(sessions), frames)
	}
	sessionID, secondTitle := frameTitle(t, sessions[1])
	if secondTitle != "MySQL 与 PostgreSQL 选型对比" {
		t.Fatalf("second frame title = %q", secondTitle)
	}
	if fake.callCount() != 2 {
		t.Fatalf("title model called %d times, want 2", fake.callCount())
	}
	if got := storedTitle(t, server, sessionID); got != secondTitle {
		t.Fatalf("stored title = %q", got)
	}
}

func TestAsyncTitleRewriteRetriesTransientFailureAfterStreamClosed(t *testing.T) {
	fake := &titleFixtureModel{
		text: "迟到重试的标题",
		err:  &contracts.Error{Code: contracts.ErrTimeout, Message: "timed out", Retryable: true},
		fail: 1,
	}
	server, _ := testServer(t, withTitleGenerator(fake))
	frames := runNewSession(t, server, "短消息")
	sessionID, initialTitle := frameTitle(t, sessionFrames(frames)[0])
	if fake.callCount() != 0 {
		t.Fatalf("short setup message should not call the title model")
	}

	done := server.startAsyncTitleRewrite("test-user", sessionID, initialTitle, &TitleGenerator{
		Model: fake, ModelName: fake.Name(), Timeout: time.Second,
	}, longFirstMessage, nil)
	<-done
	if got := storedTitle(t, server, sessionID); got != "迟到重试的标题" {
		t.Fatalf("stored title = %q, want the retried title", got)
	}
	if fake.callCount() != 2 {
		t.Fatalf("title model called %d times, want 2 (initial + 1 retry)", fake.callCount())
	}
}

func TestShouldRetryTitle(t *testing.T) {
	if !shouldRetryTitle(errEmptyTitle) {
		t.Fatal("empty title should retry")
	}
	if !shouldRetryTitle(&contracts.Error{Code: contracts.ErrRateLimited, Message: "slow", Retryable: true}) {
		t.Fatal("rate limit should retry")
	}
	if shouldRetryTitle(errors.New("model unavailable")) {
		t.Fatal("generic errors should not retry")
	}
}
