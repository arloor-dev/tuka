package api

import (
	"context"
	"encoding/json"
	"errors"
	"iter"
	"net/http"
	"net/http/httptest"
	"strings"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

// titleFixtureModel is a fake model.LLM for title generation tests.
type titleFixtureModel struct {
	mu    sync.Mutex
	calls int
	text  string
	err   error
	fail  int
}

func (m *titleFixtureModel) Name() string { return "title-fixture" }

func (m *titleFixtureModel) GenerateContent(_ context.Context, _ *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.mu.Lock()
	m.calls++
	call, text, err, failN := m.calls, m.text, m.err, m.fail
	m.mu.Unlock()
	return func(yield func(*model.LLMResponse, error) bool) {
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

func TestPersistLateTitlePersistsWhenIdle(t *testing.T) {
	server, _ := testServer(t)
	frames := runNewSession(t, server, "请比较两种数据库的优缺点")
	sessionID, _ := frameTitle(t, sessionFrames(frames)[0])

	results := make(chan titleResult, 1)
	results <- titleResult{title: "迟到的新标题"}
	server.persistLateTitle("test-user", sessionID, &titleJob{results: results})
	if got := storedTitle(t, server, sessionID); got != "迟到的新标题" {
		t.Fatalf("stored title = %q, want the late generated title", got)
	}
}

func TestApplyGeneratedTitlePersistsAfterClientDisconnect(t *testing.T) {
	server, _ := testServer(t)
	frames := runNewSession(t, server, "请比较两种数据库的优缺点")
	sessionID, _ := frameTitle(t, sessionFrames(frames)[0])

	requestContext, cancelRequest := context.WithCancel(context.Background())
	request := httptest.NewRequest(http.MethodPost, "/api/chat/run_sse", nil).WithContext(requestContext)
	cancelRequest()
	results := make(chan titleResult, 1)
	results <- titleResult{title: "断连后生成的新标题"}
	recorder := httptest.NewRecorder()

	server.applyGeneratedTitle(recorder, recorder, request, "test-user", sessionID, &titleJob{results: results})

	if got := storedTitle(t, server, sessionID); got != "断连后生成的新标题" {
		t.Fatalf("stored title = %q, want the generated title after disconnect", got)
	}
	sessions := sessionFrames(parseSSE(t, recorder.Body.Bytes()))
	if len(sessions) != 1 {
		t.Fatalf("session frames = %d, want 1", len(sessions))
	}
	frameSessionID, title := frameTitle(t, sessions[0])
	if frameSessionID != sessionID || title != "断连后生成的新标题" {
		t.Fatalf("session frame = (%q, %q)", frameSessionID, title)
	}
}

func TestPersistLateTitleSkipsBusySession(t *testing.T) {
	server, _ := testServer(t)
	frames := runNewSession(t, server, "请比较两种数据库的优缺点")
	sessionID, title := frameTitle(t, sessionFrames(frames)[0])

	release, acquired := server.turns.tryAcquire("test-user", sessionID)
	if !acquired {
		t.Fatal("turn lock should be free after the run")
	}
	defer release()
	results := make(chan titleResult, 1)
	results <- titleResult{title: "不该落库的标题"}
	server.persistLateTitle("test-user", sessionID, &titleJob{results: results})
	if got := storedTitle(t, server, sessionID); got != title {
		t.Fatalf("stored title = %q, want unchanged %q", got, title)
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

func TestPersistLateTitleRetriesTransientFailure(t *testing.T) {
	fake := &titleFixtureModel{text: "迟到重试的标题"}
	server, _ := testServer(t, withTitleGenerator(fake))
	frames := runNewSession(t, server, "短消息")
	sessionID, _ := frameTitle(t, sessionFrames(frames)[0])
	if fake.callCount() != 0 {
		t.Fatalf("short setup message should not call the title model")
	}

	results := make(chan titleResult, 1)
	results <- titleResult{err: &contracts.Error{Code: contracts.ErrTimeout, Message: "timed out", Retryable: true}}
	server.persistLateTitle("test-user", sessionID, &titleJob{
		results:   results,
		generator: &TitleGenerator{Model: fake, ModelName: fake.Name(), Timeout: time.Second},
		message:   longFirstMessage,
	})
	if got := storedTitle(t, server, sessionID); got != "迟到重试的标题" {
		t.Fatalf("stored title = %q, want the retried title", got)
	}
	if fake.callCount() != 1 {
		t.Fatalf("title model called %d times, want 1 retry", fake.callCount())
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
