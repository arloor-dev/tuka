package feishu

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/json"
	"errors"
	"fmt"
	"image"
	"image/png"
	"io"
	"iter"
	"log/slog"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localsettings"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
	larkim "github.com/larksuite/oapi-sdk-go/v3/service/im/v1"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type recordingStream struct {
	appended []string
	closed   bool
}

func testModelRuntimes(adkRunner *runner.Runner, modelName string) map[string]ModelRuntime {
	return map[string]ModelRuntime{
		modelName: {Runner: adkRunner, ModelSystem: modelName},
	}
}

type recordingOutbound struct {
	sent []*channeltypes.SendInput
}

func findCardAction(t *testing.T, card, action, field, expected string) map[string]any {
	t.Helper()
	var document any
	if err := json.Unmarshal([]byte(card), &document); err != nil {
		t.Fatalf("decode card: %v", err)
	}
	var found map[string]any
	var visit func(any)
	visit = func(value any) {
		if found != nil {
			return
		}
		switch typed := value.(type) {
		case []any:
			for _, child := range typed {
				visit(child)
			}
		case map[string]any:
			if typed["type"] == "callback" {
				if payload, ok := typed["value"].(map[string]any); ok && payload["action"] == action {
					if field == "" || payload[field] == expected {
						found = payload
						return
					}
				}
			}
			for _, child := range typed {
				visit(child)
			}
		}
	}
	visit(document)
	if found == nil {
		t.Fatalf("card action %q with %s=%q not found in %s", action, field, expected, card)
	}
	return found
}

func findSessionCardAction(t *testing.T, card, action, sessionID string) map[string]any {
	t.Helper()
	field := ""
	if sessionID != "" {
		field = "session_id"
	}
	return findCardAction(t, card, action, field, sessionID)
}

type fixedTitleGenerator struct {
	title string
	calls int
}

type fakeModelResolver struct {
	model  string
	userID string
	calls  int
}

func (r *fakeModelResolver) DefaultModel(_ context.Context, userID string) (string, error) {
	r.calls++
	r.userID = userID
	return r.model, nil
}

func newAnswerRunner(t *testing.T, service session.Service, provider, answer string, calls *int) *runner.Runner {
	t.Helper()
	fakeAgent, err := agent.New(agent.Config{
		Name: provider + "_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				(*calls)++
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = provider + "_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText(answer, genai.RoleModel),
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
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	return adkRunner
}

func TestStreamAgentMirrorsEventsToRunObserver(t *testing.T) {
	service := session.InMemoryService()
	var calls int
	adkRunner := newAnswerRunner(t, service, "grok", "最终答案", &calls)
	var seenAnswer int
	var lifecycle []string
	plugin := &Plugin{
		cfg: Config{
			AppName:  "tuka",
			Sessions: service,
			Logger:   slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	plugin.SetRunObserver(func(userID, source string, turn *tukaruntime.ChannelRun) (func(*session.Event), func(error)) {
		if userID != "owner" || source != sessionSourceFeishu || turn.SessionID != "feishu-live" || turn.Cancel == nil {
			t.Errorf("observer args = %q %q %q", userID, source, turn.SessionID)
		}
		lifecycle = append(lifecycle, "run_started")
		return func(event *session.Event) {
				if event == nil || event.Content == nil {
					return
				}
				for _, part := range event.Content.Parts {
					if part != nil && part.Text == "最终答案" {
						seenAnswer++
					}
				}
			}, func(err error) {
				if err != nil || turn.Context.Err() != nil {
					t.Errorf("unexpected failure: %v, context: %v", err, turn.Context.Err())
				}
				turn.Close()
				lifecycle = append(lifecycle, "run_finished")
			}
	})
	created, err := service.Create(t.Context(), &session.CreateRequest{
		AppName: "tuka", UserID: "owner", SessionID: "feishu-live", State: map[string]any{"source": "feishu"},
	})
	if err != nil {
		t.Fatal(err)
	}
	turn, err := tukaruntime.BeginChannelRun(t.Context(), service, "tuka", "owner", created.Session)
	if err != nil {
		t.Fatal(err)
	}
	if err := plugin.streamAgent(turn, ModelRuntime{Runner: adkRunner}, "grok", "owner", sessionSourceFeishu, "你好", nil, nil); err != nil {
		t.Fatal(err)
	}
	if seenAnswer != 1 {
		t.Fatalf("mirrored answer=%d", seenAnswer)
	}
	wantLifecycle := []string{"run_started", "run_finished"}
	if strings.Join(lifecycle, ",") != strings.Join(wantLifecycle, ",") {
		t.Fatalf("lifecycle = %v, want %v", lifecycle, wantLifecycle)
	}
}

func (g *fixedTitleGenerator) Generate(_ context.Context, _ string) (string, error) {
	g.calls++
	return g.title, nil
}

func (o *recordingOutbound) Send(_ context.Context, input *channeltypes.SendInput) (*channeltypes.SendResult, error) {
	copy := *input
	o.sent = append(o.sent, &copy)
	return &channeltypes.SendResult{MessageID: "reply-id"}, nil
}

func (o *recordingOutbound) Stream(context.Context, *channeltypes.SendInput) (channeltypes.StreamController, error) {
	return &recordingStream{}, nil
}

func (s *recordingStream) Append(_ context.Context, text string) error {
	s.appended = append(s.appended, text)
	return nil
}

func (s *recordingStream) UpdateCard(context.Context, string) error { return nil }
func (s *recordingStream) Flush(context.Context) error              { return nil }
func (s *recordingStream) Close(context.Context) error {
	s.closed = true
	return nil
}

func TestRunAgentSplitsFormalModelResponsesWithoutDuplicatingCanonicalEvents(t *testing.T) {
	service := session.InMemoryService()
	fakeAgent, err := agent.New(agent.Config{
		Name: "test_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				thinking := session.NewEvent(ctx, ctx.InvocationID())
				thinking.Author = "test_agent"
				thinking.LLMResponse = model.LLMResponse{
					Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "private-canary", Thought: true}}},
					Partial: true,
				}
				thinking.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "response-1"}
				if !yield(thinking, nil) {
					return
				}
				for _, chunk := range []string{"阶段", "结果"} {
					partial := session.NewEvent(ctx, ctx.InvocationID())
					partial.Author = "test_agent"
					partial.LLMResponse = model.LLMResponse{
						Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: chunk}}},
						Partial: true,
					}
					partial.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "response-1"}
					if !yield(partial, nil) {
						return
					}
				}
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "test_agent"
				final.LLMResponse = model.LLMResponse{
					Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{
						{Text: "private-canary", Thought: true}, {Text: "阶段结果"},
					}},
				}
				final.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "response-1"}
				if !yield(final, nil) {
					return
				}
				for _, chunk := range []string{"最终", "答案"} {
					partial := session.NewEvent(ctx, ctx.InvocationID())
					partial.Author = "test_agent"
					partial.LLMResponse = model.LLMResponse{
						Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: chunk}}},
						Partial: true,
					}
					partial.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "response-2"}
					if !yield(partial, nil) {
						return
					}
				}
				final = session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "test_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "最终答案"}}},
					TurnComplete: true,
				}
				final.CustomMetadata = map[string]any{contracts.ResponseIDMetadataKey: "response-2"}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	plugin := &Plugin{cfg: Config{
		AppName: "tuka", Runtimes: testModelRuntimes(adkRunner, "deepseek"), DefaultModel: "deepseek", Sessions: service,
		Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
	}}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_raw_chat_id", ChatType: "group", UserID: "ou_raw_sender_id",
	}
	streams := []*recordingStream{{}}
	responses := &responseCardSet{
		current: streams[0],
		start: func(context.Context) (responseStream, error) {
			stream := &recordingStream{}
			streams = append(streams, stream)
			return stream, nil
		},
	}
	if err := plugin.runAgent(context.Background(), scopeForMessage(message), message, "请回答", nil, responses); err != nil {
		t.Fatal(err)
	}

	if len(streams) != 2 {
		t.Fatalf("response cards = %d, want 2", len(streams))
	}
	got := []string{
		strings.Join(streams[0].appended, ""),
		strings.Join(streams[1].appended, ""),
	}
	if got[0] != "阶段结果" || got[1] != "最终答案" {
		t.Fatalf("streamed cards = %#v", got)
	}
	if !streams[0].closed || !streams[1].closed {
		t.Fatalf("response cards were not closed: %#v", streams)
	}
	if strings.Contains(strings.Join(got, ""), "private-canary") {
		t.Fatal("private thinking leaked to Feishu output")
	}

	userID := scopeForMessage(message).userID
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: userID})
	if err != nil {
		t.Fatal(err)
	}
	if len(listed.Sessions) != 1 {
		t.Fatalf("session count = %d", len(listed.Sessions))
	}
	sessionID := listed.Sessions[0].ID()
	if userID != "feishu:group:"+message.ChatID {
		t.Fatalf("group user ID = %q", userID)
	}
	if strings.Contains(sessionID, message.ChatID) {
		t.Fatal("generated session ID contains the Feishu chat ID")
	}
	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: userID, SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	var userPrompt string
	for event := range stored.Session.Events().All() {
		if event.Content != nil && event.Content.Role == genai.RoleUser {
			for _, part := range event.Content.Parts {
				if part != nil {
					userPrompt += part.Text
				}
			}
		}
	}
	if !strings.Contains(userPrompt, hashedMemberID(message.UserID)) || !strings.Contains(userPrompt, "请回答") {
		t.Fatalf("stored group prompt = %q", userPrompt)
	}
	if strings.Contains(userPrompt, message.UserID) {
		t.Fatal("raw Feishu sender ID leaked into group prompt")
	}
}

func TestResponseCardSetRotatesOnResponseIDAndIgnoresStaleFinal(t *testing.T) {
	streams := []*recordingStream{{}}
	responses := &responseCardSet{
		current: streams[0],
		start: func(context.Context) (responseStream, error) {
			stream := &recordingStream{}
			streams = append(streams, stream)
			return stream, nil
		},
	}
	ctx := context.Background()
	if err := responses.AppendResponse(ctx, "response-1", "第一轮"); err != nil {
		t.Fatal(err)
	}
	if err := responses.AppendResponse(ctx, "response-2", "第二轮"); err != nil {
		t.Fatal(err)
	}
	if len(streams) != 2 || !streams[0].closed || streams[1].closed {
		t.Fatalf("response card rotation = %#v", streams)
	}
	if err := responses.FinishResponseID(ctx, "response-1"); err != nil {
		t.Fatal(err)
	}
	if streams[1].closed {
		t.Fatal("stale final closed the active response card")
	}
	if err := responses.FinishResponseID(ctx, "response-2"); err != nil {
		t.Fatal(err)
	}
	if !streams[1].closed {
		t.Fatal("active response final did not close its card")
	}
	if err := responses.AppendResponse(ctx, "response-2", "重复正文"); err != nil {
		t.Fatal(err)
	}
	if len(streams) != 2 {
		t.Fatalf("completed response created another card: %d", len(streams))
	}
	got := []string{strings.Join(streams[0].appended, ""), strings.Join(streams[1].appended, "")}
	if got[0] != "第一轮" || got[1] != "第二轮" {
		t.Fatalf("response card text = %#v", got)
	}
}

func TestResponseCardSetClosesStartedCardOnFinalResponse(t *testing.T) {
	stream := &recordingStream{}
	responses := &responseCardSet{current: stream}
	ctx := context.Background()

	if err := responses.FinishFinalResponseID(ctx, "response-1"); err != nil {
		t.Fatal(err)
	}
	if stream.closed {
		t.Fatal("final response closed an empty card")
	}
	if err := responses.AppendResponse(ctx, "response-1", "最终答案"); err != nil {
		t.Fatal(err)
	}
	if err := responses.FinishFinalResponseID(ctx, "response-1"); err != nil {
		t.Fatal(err)
	}
	if !stream.closed {
		t.Fatal("final response did not close the started card")
	}
}

func TestNewCommandReusesSelectedEmptySession(t *testing.T) {
	service := session.InMemoryService()
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			AppName: "tuka", Sessions: service,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_command", Content: "/new",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	time.Sleep(2 * time.Millisecond)
	message.MessageID = "om_command_2"
	message.Content = "/NEW"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}

	userID := scopeForMessage(message).userID
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: userID})
	if err != nil {
		t.Fatal(err)
	}
	if len(listed.Sessions) != 1 {
		t.Fatalf("session count = %d, want 1 after reusing the empty /new session", len(listed.Sessions))
	}
	current, currentIsNew, err := plugin.currentSessionID(context.Background(), conversationScope{userID: userID})
	if err != nil {
		t.Fatal(err)
	}
	if current != listed.Sessions[0].ID() || !currentIsNew {
		t.Fatal("zero-event /new session must initialize on its first real message")
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[0].Text, current) || !strings.Contains(outbound.sent[1].Text, current) {
		t.Fatalf("replies = %#v, current session = %q", outbound.sent, current)
	}
	if !strings.Contains(outbound.sent[1].Text, "当前已是新会话") {
		t.Fatalf("second /new reply = %q, want reuse notice", outbound.sent[1].Text)
	}
	if outbound.sent[1].ReplyMessageID != message.MessageID {
		t.Fatalf("reply target = %q", outbound.sent[1].ReplyMessageID)
	}

	threadID := "omt_topic"
	topicMessage := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_topic_command", Content: "/new",
		RawEvent: &larkim.P2MessageReceiveV1{Event: &larkim.P2MessageReceiveV1Data{
			Message: &larkim.EventMessage{ThreadId: &threadID},
		}},
	}
	if err := plugin.handleMessage(context.Background(), topicMessage); err != nil {
		t.Fatal(err)
	}
	topicScope := scopeForMessage(topicMessage)
	topicSessions, err := service.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: topicScope.userID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if topicScope.kind != conversationTopic || len(topicSessions.Sessions) != 1 {
		t.Fatalf("topic scope = %#v, sessions = %d", topicScope, len(topicSessions.Sessions))
	}
	groupSessions, err := service.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: userID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(groupSessions.Sessions) != 1 {
		t.Fatalf("topic /new changed group sessions: %d", len(groupSessions.Sessions))
	}
}

func TestNewCommandKeepsSessionWithConversation(t *testing.T) {
	service := session.InMemoryService()
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			AppName: "tuka", Sessions: service,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_new", Content: "/new",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	userID := scopeForMessage(message).userID
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: userID})
	if err != nil || len(listed.Sessions) != 1 {
		t.Fatalf("after first /new: sessions=%d err=%v", len(listed.Sessions), err)
	}
	usedID := listed.Sessions[0].ID()
	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: userID, SessionID: usedID,
	})
	if err != nil {
		t.Fatal(err)
	}
	event := session.NewEvent(context.Background(), "user-turn")
	event.Author = "user"
	event.Actions.StateDelta[sessionStateFeishuEmpty] = false
	if err := service.AppendEvent(context.Background(), stored.Session, event); err != nil {
		t.Fatal(err)
	}

	message.MessageID = "om_new_2"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	listed, err = service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: userID})
	if err != nil || len(listed.Sessions) != 2 {
		t.Fatalf("used session must be kept: sessions=%d err=%v", len(listed.Sessions), err)
	}
	if _, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: userID, SessionID: usedID,
	}); err != nil {
		t.Fatalf("used session was deleted: %v", err)
	}
}

func TestNewCommandReusesBoundUserEmptyFeishuSession(t *testing.T) {
	service := session.InMemoryService()
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			AppName: "tuka", Sessions: service, Binder: &fakeBinder{userID: "demo@arloor.com"},
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "from-new",
		State: plugin.newSessionState(context.Background(), conversationPrivate, "", ""),
	}); err != nil {
		t.Fatal(err)
	}
	time.Sleep(2 * time.Millisecond)
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "web-session",
		State: map[string]any{"title": "网页会话"},
	}); err != nil {
		t.Fatal(err)
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_new", UserID: "ou_bound", Content: "/new",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if _, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "web-session",
	}); err != nil {
		t.Fatalf("web session was deleted: %v", err)
	}
	if _, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "from-new",
	}); err != nil {
		t.Fatalf("empty Feishu /new session was not reused: %v", err)
	}
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "demo@arloor.com"})
	if err != nil || len(listed.Sessions) != 2 {
		t.Fatalf("product sessions = %d err=%v", len(listed.Sessions), err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "from-new") {
		t.Fatalf("reply = %#v, want reused Feishu session", outbound.sent)
	}
}

func TestMenuCommandSendsInteractiveCardWithMarkdownFallback(t *testing.T) {
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg:             Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_menu", Content: "/MENU",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 {
		t.Fatalf("/menu replies = %d, want 1", len(outbound.sent))
	}
	sent := outbound.sent[0]
	if sent.ReplyMessageID != message.MessageID || sent.Card == "" || sent.Markdown == "" {
		t.Fatalf("/menu send input = %#v", sent)
	}
	for _, command := range []string{
		"/new", "/sessions", "/use <Session ID>", "/model", "/stop",
		"/bind", "/unbind", "/whoami", "/memory", "/menu",
	} {
		if !strings.Contains(sent.Markdown, command) {
			t.Fatalf("menu fallback omitted %q: %q", command, sent.Markdown)
		}
	}
	var card map[string]any
	if err := json.Unmarshal([]byte(sent.Card), &card); err != nil {
		t.Fatalf("menu card JSON: %v", err)
	}
	if card["schema"] != "2.0" {
		t.Fatalf("menu card schema = %#v", card["schema"])
	}
	for _, confirmation := range []string{"新建会话", "解除绑定"} {
		if !strings.Contains(sent.Card, `"content":"`+confirmation+`"`) {
			t.Fatalf("menu card omitted confirmation %q: %s", confirmation, sent.Card)
		}
	}
	for _, command := range []string{
		"/new", "/sessions", "/use <Session ID>", "/model", "/stop",
		"/bind", "/unbind", "/whoami", "/memory", "/menu",
	} {
		action := findCardAction(t, sent.Card, menuActionCommand, "display_command", command)
		if action["scope_kind"] != string(conversationGroup) {
			t.Fatalf("menu action %q scope = %#v", command, action)
		}
	}

	stopAction := findCardAction(t, sent.Card, menuActionCommand, "display_command", "/stop")
	if err := plugin.handleCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_menu_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: "ou_member"},
		Action:    channeltypes.CardActionPayload{Value: stopAction},
	}); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[1].Text, "当前没有正在执行") {
		t.Fatalf("menu stop action reply = %#v", outbound.sent)
	}
}

func TestMenuCardActionPreservesTopicScope(t *testing.T) {
	outbound := &recordingOutbound{}
	runContext, cancel := context.WithCancel(context.Background())
	defer cancel()
	const topicUserID = "feishu:topic:oc_chat:omt_thread"
	plugin := &Plugin{
		outboundChannel: outbound,
		runs: map[string]*activeRun{
			topicUserID: {cancel: cancel},
		},
		cfg: Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))},
	}
	if err := plugin.handleCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_menu_card",
		ChatID:    "oc_chat",
		Operator:  channeltypes.CardActionOperator{OpenID: "ou_member"},
		Action: channeltypes.CardActionPayload{Value: map[string]any{
			"action":     menuActionCommand,
			"command":    "/stop",
			"scope_kind": string(conversationTopic),
			"thread_id":  "omt_thread",
		}},
	}); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "已停止当前回复") {
		t.Fatalf("topic menu stop reply = %#v", outbound.sent)
	}
	select {
	case <-runContext.Done():
	default:
		t.Fatal("topic run was not cancelled")
	}
}

func TestModelMenuSwitchesProviderWithNewEmptySession(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(
		context.Background(), filepath.Join(t.TempDir(), "sessions.db"),
	)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	store, err := localsettings.New(t.Context(), t.TempDir(), "", services.DB())
	if err != nil {
		t.Fatal(err)
	}

	const owner = "demo@arloor.com"
	var calls int
	grokRunner := newAnswerRunner(t, services.Sessions, "grok", "Grok", &calls)
	deepSeekRunner := newAnswerRunner(t, services.Sessions, "deepseek", "DeepSeek", &calls)
	outbound := &recordingOutbound{}
	var patchedCards []string
	plugin := &Plugin{
		outboundChannel: outbound,
		patchCard: func(_ context.Context, messageID, card string) error {
			if messageID != "om_model_card" {
				t.Fatalf("patched message ID = %q", messageID)
			}
			patchedCards = append(patchedCards, card)
			return nil
		},
		runs: map[string]*activeRun{},
		cfg: Config{
			AppName: "tuka", DefaultModel: "grok", Sessions: services.Sessions,
			SessionCatalog: services.Catalog, SessionSelections: services.FeishuSelections,
			ModelResolver: store, SetDefaultModel: store.SetDefaultModelOnly,
			Runtimes: map[string]ModelRuntime{
				"grok":     {Runner: grokRunner, ModelSystem: "grok"},
				"deepseek": {Runner: deepSeekRunner, ModelSystem: "deepseek"},
			},
			Binder: &fakeBinder{userID: owner},
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_model",
		UserID: "ou_bound", Content: "/model",
	}
	scope := plugin.resolveScope(context.Background(), message)
	if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: owner, SessionID: "existing-grok",
		State: map[string]any{
			"title": "已有会话", "source": sessionSourceFeishu, "modelProvider": "grok",
			sessionStateFeishuEmpty: false,
		},
	}); err != nil {
		t.Fatal(err)
	}
	if err := services.FeishuSelections.Set(
		context.Background(), scope.key, scope.userID, "existing-grok",
	); err != nil {
		t.Fatal(err)
	}

	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 {
		t.Fatalf("/model replies = %d, want 1", len(outbound.sent))
	}
	card := outbound.sent[0].Card
	fallback := outbound.sent[0].Markdown
	if card == "" || !strings.Contains(fallback, "当前模型：grok") ||
		strings.Index(fallback, "deepseek") > strings.Index(fallback, "grok（当前）") {
		t.Fatalf("/model card = %q fallback = %q", card, fallback)
	}
	if strings.Contains(card, `"horizontal_gap"`) ||
		!strings.Contains(card, `"horizontal_spacing":"small"`) {
		t.Fatalf("/model card uses invalid Card 2.0 spacing fields: %s", card)
	}
	deepSeekAction := findCardAction(t, card, modelActionUse, "provider", "deepseek")
	if deepSeekAction["scope_kind"] != string(conversationPrivate) {
		t.Fatalf("model action scope = %#v", deepSeekAction)
	}
	if strings.Contains(card, `"provider":"grok"`) {
		t.Fatalf("current provider must not have a callback: %s", card)
	}

	if err := plugin.handleCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_model_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:    channeltypes.CardActionPayload{Value: deepSeekAction},
	}); err != nil {
		t.Fatal(err)
	}
	if len(patchedCards) != 1 || !strings.Contains(patchedCards[0], "实例默认：deepseek") {
		t.Fatalf("model card patches = %#v", patchedCards)
	}
	if got, err := store.DefaultModel(t.Context(), owner); err != nil || got != "deepseek" {
		t.Fatalf("instance default = %q, err=%v", got, err)
	}
	if len(outbound.sent) != 1 {
		t.Fatalf("successful switch sent extra notices: %#v", outbound.sent)
	}
	selectedID, ok, err := services.FeishuSelections.Get(
		context.Background(), scope.key, scope.userID,
	)
	if err != nil || !ok || selectedID == "existing-grok" {
		t.Fatalf("selected model session = (%q, %v, %v)", selectedID, ok, err)
	}
	selected, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: owner, SessionID: selectedID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if !sessioncatalog.IsEmptyChannel(selected.Session) ||
		sessionModel(selected.Session) != "deepseek" ||
		!isFeishuSession(selected.Session) {
		t.Fatalf("selected model session state = %#v", selected.Session.State())
	}

	before, err := services.Sessions.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: owner,
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := plugin.handleCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_model_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:    channeltypes.CardActionPayload{Value: deepSeekAction},
	}); err != nil {
		t.Fatal(err)
	}
	after, err := services.Sessions.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: owner,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(after.Sessions) != len(before.Sessions) {
		t.Fatalf("same provider created another session: before=%d after=%d",
			len(before.Sessions), len(after.Sessions))
	}
	reusedID, _, err := services.FeishuSelections.Get(
		context.Background(), scope.key, scope.userID,
	)
	if err != nil || reusedID != selectedID {
		t.Fatalf("same provider selection = %q, want %q, err=%v", reusedID, selectedID, err)
	}

	if err := plugin.createNewSession(t.Context(), message); err != nil {
		t.Fatal(err)
	}
	if current, err := plugin.currentSession(t.Context(), scope); err != nil || sessionModel(current) != "deepseek" {
		t.Fatalf("/new did not inherit saved default: model=%q err=%v", sessionModel(current), err)
	}

	// Returning to history must not change the default. Explicitly setting the
	// current provider as default must not replace that conversation either.
	if err := plugin.selectSession(t.Context(), scope, "existing-grok"); err != nil {
		t.Fatal(err)
	}
	if err := plugin.showModelMenu(t.Context(), message, nil); err != nil {
		t.Fatal(err)
	}
	card = outbound.sent[len(outbound.sent)-1].Card
	if !strings.Contains(card, "设为默认") || !strings.Contains(card, "实例默认：deepseek") {
		t.Fatalf("missing default action: %s", card)
	}
	if err := plugin.handleCardAction(t.Context(), &channeltypes.CardActionEvent{
		MessageID: "om_model_card", ChatID: message.ChatID,
		Operator: channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:   channeltypes.CardActionPayload{Value: findCardAction(t, card, modelActionUse, "provider", "grok")},
	}); err != nil {
		t.Fatal(err)
	}
	if got, err := store.DefaultModel(t.Context(), owner); err != nil || got != "grok" {
		t.Fatalf("instance default = %q, err=%v", got, err)
	}
	if current, err := plugin.currentSession(t.Context(), scope); err != nil || currentSessionID(current) != "existing-grok" {
		t.Fatalf("history replaced: id=%q err=%v", currentSessionID(current), err)
	}
}

func TestModelCardIsolatedScopesDoNotWriteInstanceDefault(t *testing.T) {
	p := &Plugin{
		cfg: Config{
			AppName: "tuka", Sessions: session.InMemoryService(), Binder: &fakeBinder{},
			Runtimes: testModelRuntimes(&runner.Runner{}, "grok"), Logger: slog.Default(),
			SetDefaultModel: func(context.Context, string) error {
				t.Fatal("isolated chat changed the instance default")
				return nil
			},
		},
		patchCard: func(_ context.Context, _ string, card string) error {
			if strings.Contains(card, "实例默认") {
				t.Fatal("isolated chat exposed the instance default")
			}
			return nil
		},
	}
	for _, kind := range []conversationKind{conversationPrivate, conversationGroup, conversationTopic} {
		if err := p.handleCardAction(t.Context(), &channeltypes.CardActionEvent{
			MessageID: "card", ChatID: "chat", Operator: channeltypes.CardActionOperator{OpenID: "unbound"},
			Action: channeltypes.CardActionPayload{Value: map[string]any{
				"action": modelActionUse, "scope_kind": string(kind), "thread_id": "thread", "provider": "grok",
			}},
		}); err != nil {
			t.Fatal(err)
		}
	}
}

func TestModelCardRejectsActiveRunAndUnknownProvider(t *testing.T) {
	service := session.InMemoryService()
	var calls int
	runtime := newAnswerRunner(t, service, "grok", "Grok", &calls)
	outbound := &recordingOutbound{}
	runContext, cancel := context.WithCancel(context.Background())
	defer cancel()
	plugin := &Plugin{
		outboundChannel: outbound,
		runs: map[string]*activeRun{
			"feishu:group:oc_chat": {cancel: cancel},
		},
		cfg: Config{
			AppName: "tuka", Sessions: service, DefaultModel: "grok",
			Runtimes: map[string]ModelRuntime{"grok": {Runner: runtime}},
			Logger:   slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	baseEvent := channeltypes.CardActionEvent{
		MessageID: "om_model_card",
		ChatID:    "oc_chat",
		Operator:  channeltypes.CardActionOperator{OpenID: "ou_member"},
		Action: channeltypes.CardActionPayload{Value: map[string]any{
			"action": modelActionUse, "scope_kind": string(conversationGroup), "provider": "grok",
		}},
	}
	if err := plugin.handleCardAction(runContext, &baseEvent); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "当前回复仍在执行") {
		t.Fatalf("active-run model reply = %#v", outbound.sent)
	}

	delete(plugin.runs, "feishu:group:oc_chat")
	baseEvent.Action.Value["provider"] = "missing"
	if err := plugin.handleCardAction(runContext, &baseEvent); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[1].Text, "Provider 不可用") {
		t.Fatalf("unknown-provider reply = %#v", outbound.sent)
	}
	listed, err := service.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: "feishu:group:oc_chat",
	})
	if err != nil || len(listed.Sessions) != 0 {
		t.Fatalf("rejected model actions created sessions: %#v err=%v", listed, err)
	}
}

func TestModelSwitchReusesCurrentEmptySessionAcrossProviders(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(
		context.Background(), filepath.Join(t.TempDir(), "sessions.db"),
	)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	const owner = "demo@arloor.com"
	var calls int
	grokRunner := newAnswerRunner(t, services.Sessions, "grok", "Grok", &calls)
	deepSeekRunner := newAnswerRunner(t, services.Sessions, "deepseek", "DeepSeek", &calls)
	plugin := &Plugin{
		cfg: Config{
			AppName: "tuka", DefaultModel: "grok", Sessions: services.Sessions,
			SessionCatalog: services.Catalog, SessionSelections: services.FeishuSelections,
			Runtimes: map[string]ModelRuntime{
				"grok":     {Runner: grokRunner, ModelSystem: "grok"},
				"deepseek": {Runner: deepSeekRunner, ModelSystem: "deepseek"},
			},
			Binder: &fakeBinder{userID: owner},
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_model", UserID: "ou_bound",
	}
	scope := plugin.resolveScope(context.Background(), message)
	const sessionID = "empty-grok"
	if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: owner, SessionID: sessionID,
		State: map[string]any{
			"title": scopeTitle(conversationPrivate), "source": sessionSourceFeishu,
			"modelProvider": "grok", sessionStateFeishuEmpty: true,
		},
	}); err != nil {
		t.Fatal(err)
	}
	if err := services.FeishuSelections.Set(
		context.Background(), scope.key, scope.userID, sessionID,
	); err != nil {
		t.Fatal(err)
	}

	if err := plugin.selectModelProvider(context.Background(), scope, "deepseek"); err != nil {
		t.Fatal(err)
	}
	selectedID, ok, err := services.FeishuSelections.Get(
		context.Background(), scope.key, scope.userID,
	)
	if err != nil || !ok || selectedID != sessionID {
		t.Fatalf("selected session = (%q, %v, %v), want reused %q", selectedID, ok, err, sessionID)
	}
	listed, err := services.Sessions.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: owner,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(listed.Sessions) != 1 {
		t.Fatalf("sessions after provider switch = %d, want 1", len(listed.Sessions))
	}
	stored, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: owner, SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if sessionModel(stored.Session) != "deepseek" || !sessioncatalog.IsEmptyChannel(stored.Session) {
		t.Fatalf("reused session state = %#v", stored.Session.State())
	}
}

func TestPatchInteractiveCardPrefersCallbackTokenAndFallsBack(t *testing.T) {
	t.Run("callback token", func(t *testing.T) {
		var updatedToken, updatedCard string
		plugin := &Plugin{
			updateCard: func(_ context.Context, token, card string) error {
				updatedToken, updatedCard = token, card
				return nil
			},
			patchCard: func(context.Context, string, string) error {
				t.Fatal("message patch must not run after callback-token update succeeds")
				return nil
			},
			cfg: Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))},
		}
		event := &channeltypes.CardActionEvent{Token: "callback-token", MessageID: "om_card"}
		if err := plugin.patchInteractiveCard(context.Background(), event, `{"schema":"2.0"}`); err != nil {
			t.Fatal(err)
		}
		if updatedToken != "callback-token" || updatedCard != `{"schema":"2.0"}` {
			t.Fatalf("callback update = (%q, %q)", updatedToken, updatedCard)
		}
	})

	t.Run("message patch fallback", func(t *testing.T) {
		var patchedMessageID, patchedCard string
		plugin := &Plugin{
			updateCard: func(context.Context, string, string) error {
				return fmt.Errorf("expired callback token")
			},
			patchCard: func(_ context.Context, messageID, card string) error {
				patchedMessageID, patchedCard = messageID, card
				return nil
			},
			cfg: Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))},
		}
		event := &channeltypes.CardActionEvent{Token: "callback-token", MessageID: "om_card"}
		if err := plugin.patchInteractiveCard(context.Background(), event, `{"schema":"2.0"}`); err != nil {
			t.Fatal(err)
		}
		if patchedMessageID != "om_card" || patchedCard != `{"schema":"2.0"}` {
			t.Fatalf("message patch fallback = (%q, %q)", patchedMessageID, patchedCard)
		}
	})
}

func TestSessionCommandsListAndSwitchBoundSessions(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(
		context.Background(), filepath.Join(t.TempDir(), "sessions.db"),
	)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()

	const owner = "demo@arloor.com"
	items := []struct {
		id, title, source string
		activity          int64
	}{
		{"web-session", "网页会话", "", 20000},
		{"schedule-session", "早报", "schedule", 18000},
		{"wx-session", "微信会话", "weixin", 15000},
		{"feishu-latest", "最新飞书会话", sessionSourceFeishu, 12000},
	}
	for position := 2; position <= 11; position++ {
		items = append(items, struct {
			id, title, source string
			activity          int64
		}{
			id: fmt.Sprintf("feishu-%02d", position), title: fmt.Sprintf("飞书会话 %02d", position),
			source: sessionSourceFeishu, activity: int64(13000 - position*1000),
		})
	}
	items = append(items, struct {
		id, title, source string
		activity          int64
	}{"feishu-older", "较早飞书会话", sessionSourceFeishu, 1000})
	existingIDs := make(map[string]bool, len(items))
	for _, item := range items {
		existingIDs[item.id] = true
		state := map[string]any{
			"title":                             item.title,
			sessioncatalog.ActivityTimeStateKey: item.activity,
		}
		if item.source != "" {
			state["source"] = item.source
			if item.source != "schedule" {
				state[item.source+"Empty"] = false
			}
		}
		if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
			AppName: "tuka", UserID: owner, SessionID: item.id, State: state,
		}); err != nil {
			t.Fatal(err)
		}
	}

	outbound := &recordingOutbound{}
	var patchedCards []string
	plugin := &Plugin{
		outboundChannel: outbound,
		patchCard: func(_ context.Context, messageID, card string) error {
			if messageID != "om_sessions_card" {
				t.Fatalf("patched message ID = %q", messageID)
			}
			patchedCards = append(patchedCards, card)
			return nil
		},
		cfg: Config{
			AppName: "tuka", Sessions: services.Sessions,
			SessionCatalog: services.Catalog, SessionSelections: services.FeishuSelections,
			Binder: &fakeBinder{userID: owner},
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_sessions",
		UserID: "ou_bound", Content: "/sessions",
	}
	scope := plugin.resolveScope(context.Background(), message)
	if err := services.FeishuSelections.Set(
		context.Background(), scope.key, scope.userID, "web-session", // stale selection from before channel filtering
	); err != nil {
		t.Fatal(err)
	}

	before, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuka", UserID: owner, Source: sessionSourceFeishu,
		Limit: 10, IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 {
		t.Fatalf("/sessions replies = %d", len(outbound.sent))
	}
	firstCard := outbound.sent[0].Card
	firstFallback := outbound.sent[0].Markdown
	if firstCard == "" ||
		!strings.Contains(firstFallback, "最新飞书会话") ||
		!strings.Contains(firstFallback, "【定时任务】早报") ||
		!strings.Contains(firstFallback, "飞书会话 08") ||
		strings.Contains(firstFallback, "较早飞书会话") ||
		strings.Contains(firstFallback, "网页会话") || !strings.Contains(firstFallback, "微信会话") {
		t.Fatalf("/sessions first page card = %q fallback = %q", firstCard, firstFallback)
	}
	if strings.Contains(firstCard, `"horizontal_gap"`) ||
		!strings.Contains(firstCard, `"horizontal_spacing":"small"`) {
		t.Fatalf("/sessions card uses invalid Card 2.0 spacing fields: %s", firstCard)
	}
	if current, err := plugin.currentSession(t.Context(), scope); err != nil || currentSessionID(current) != "feishu-latest" {
		t.Fatalf("stale selection did not fall back to latest Feishu session: %v, %v", currentSessionID(current), err)
	}
	nextAction := findSessionCardAction(t, firstCard, sessionActionNext, "")
	if err := plugin.handleSessionCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_sessions_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:    channeltypes.CardActionPayload{Value: nextAction},
	}); err != nil {
		t.Fatal(err)
	}
	if len(patchedCards) != 1 {
		t.Fatalf("next page patches = %d", len(patchedCards))
	}
	secondCard := patchedCards[0]
	if !strings.Contains(secondCard, "飞书会话 11") ||
		!strings.Contains(secondCard, "较早飞书会话") ||
		strings.Contains(secondCard, "最新飞书会话") {
		t.Fatalf("/sessions second page card = %q", secondCard)
	}

	useAction := findSessionCardAction(t, secondCard, sessionActionUse, "feishu-older")
	if err := plugin.handleSessionCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_sessions_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:    channeltypes.CardActionPayload{Value: useAction},
	}); err != nil {
		t.Fatal(err)
	}
	current, err := plugin.currentSession(context.Background(), scope)
	if err != nil {
		t.Fatal(err)
	}
	if current.ID() != "feishu-older" {
		t.Fatalf("current after card selection = %q", current.ID())
	}

	previousAction := findSessionCardAction(t, secondCard, sessionActionPrev, "")
	if err := plugin.handleSessionCardAction(context.Background(), &channeltypes.CardActionEvent{
		MessageID: "om_sessions_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:    channeltypes.CardActionPayload{Value: previousAction},
	}); err != nil {
		t.Fatal(err)
	}
	if len(patchedCards) != 2 ||
		!strings.Contains(patchedCards[1], "最新飞书会话") ||
		strings.Contains(patchedCards[1], "较早飞书会话") {
		t.Fatalf("previous page card = %#v", patchedCards)
	}

	message.MessageID = "om_use_id"
	message.Content = "/use feishu-older"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	current, err = plugin.currentSession(context.Background(), scope)
	if err != nil {
		t.Fatal(err)
	}
	if current.ID() != "feishu-older" {
		t.Fatalf("current after /use ID = %q", current.ID())
	}

	message.MessageID = "om_use_number"
	message.Content = "/use 11"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[len(outbound.sent)-1].Text, "未找到该会话") {
		t.Fatalf("numeric /use reply = %q", outbound.sent[len(outbound.sent)-1].Text)
	}

	message.MessageID = "om_use_web"
	message.Content = "/use web-session"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[len(outbound.sent)-1].Text, "只能切换") {
		t.Fatalf("web selection reply = %q", outbound.sent[len(outbound.sent)-1].Text)
	}
	// Stale cards must go through the same source check as typed IDs.
	useAction["session_id"] = "web-session"
	if err := plugin.handleSessionCardAction(t.Context(), &channeltypes.CardActionEvent{
		MessageID: "om_old_card", ChatID: message.ChatID,
		Operator: channeltypes.CardActionOperator{OpenID: message.UserID},
		Action:   channeltypes.CardActionPayload{Value: useAction},
	}); err != nil {
		t.Fatal(err)
	}
	current, err = plugin.currentSession(t.Context(), scope)
	if err != nil || currentSessionID(current) != "feishu-older" {
		t.Fatalf("rejected switch changed selection: %q, %v", currentSessionID(current), err)
	}
	message.MessageID, message.Content = "om_use_wx", "/use wx-session"
	if err := plugin.handleMessage(t.Context(), message); err != nil {
		t.Fatal(err)
	}
	current, err = plugin.currentSession(t.Context(), scope)
	if err != nil || currentSessionID(current) != "wx-session" {
		t.Fatalf("Weixin selection = %q, %v", currentSessionID(current), err)
	}
	message.MessageID, message.Content = "om_plan", "/plan design"
	if err := plugin.handleMessage(t.Context(), message); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[len(outbound.sent)-1].Text, "不支持 Plan") {
		t.Fatal("/plan should not start a normal turn")
	}

	// /stop must cancel a run started by another channel on the selected session.
	runContext, cancelRun := context.WithCancel(context.Background())
	defer cancelRun()
	guard := services.Sessions.(interface {
		AcquireRun(string, string, string, context.CancelFunc) (func(), bool)
	})
	release, acquired := guard.AcquireRun("tuka", owner, "wx-session", cancelRun)
	if !acquired {
		t.Fatal("could not acquire cross-channel run")
	}
	if err := plugin.runAgent(t.Context(), scope, message, "overlap", nil, newRecordingResponses()); !errors.Is(err, tukaruntime.ErrSessionBusy) || !strings.Contains(userFacingError(err), "会话正在处理另一条消息") {
		t.Fatalf("Feishu did not reject concurrent cross-channel run: %v", err)
	}
	if err := plugin.stopCurrentRun(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if runContext.Err() == nil {
		t.Fatal("/stop did not cancel selected cross-channel run")
	}
	release()

	// Other users remain inaccessible even for channel sessions.
	if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: "other", SessionID: "foreign-session", State: map[string]any{"source": "weixin"},
	}); err != nil {
		t.Fatal(err)
	}
	if err := plugin.selectSessionByID(context.Background(), message, scope, "foreign-session"); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[len(outbound.sent)-1].Text, "未找到该会话") {
		t.Fatal("selected another user's session")
	}
	// Only an explicit switch selects the schedule; even an eventless run is not a /new placeholder.
	if err := plugin.selectSessionByID(context.Background(), message, scope, "schedule-session"); err != nil {
		t.Fatal(err)
	}
	current, err = plugin.currentSession(context.Background(), scope)
	if err != nil || currentSessionID(current) != "schedule-session" || sessioncatalog.IsEmptyChannel(current) {
		t.Fatalf("scheduled selection = %q: %v", currentSessionID(current), err)
	}

	after, err := services.Catalog.List(context.Background(), sessioncatalog.Query{
		AppName: "tuka", UserID: owner, Source: sessionSourceFeishu,
		Limit: 10, IncludeEmptyFeishu: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if len(before.Items) != len(after.Items) {
		t.Fatalf("catalog size changed: before=%d after=%d", len(before.Items), len(after.Items))
	}
	for index := range before.Items {
		if before.Items[index].ID != after.Items[index].ID ||
			!before.Items[index].UpdatedAt.Equal(after.Items[index].UpdatedAt) {
			t.Fatalf("selection changed activity order: before=%#v after=%#v", before.Items, after.Items)
		}
	}

	message.MessageID = "om_new"
	message.Content = "/new"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	selectedID, ok, err := services.FeishuSelections.Get(
		context.Background(), scope.key, scope.userID,
	)
	if err != nil || !ok {
		t.Fatalf("selection after /new = (%q, %v, %v)", selectedID, ok, err)
	}
	if existingIDs[selectedID] {
		t.Fatalf("/new did not select a new session: %q", selectedID)
	}
	created, err := services.Sessions.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: owner, SessionID: selectedID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if !sessioncatalog.IsEmptyChannel(created.Session) {
		t.Fatalf("/new selection %q is not an empty placeholder", selectedID)
	}
}

func TestUseCommandRejectsActiveRun(t *testing.T) {
	service := session.InMemoryService()
	outbound := &recordingOutbound{}
	runContext, cancel := context.WithCancel(context.Background())
	defer cancel()
	plugin := &Plugin{
		outboundChannel: outbound,
		runs: map[string]*activeRun{
			"feishu:group:oc_chat": {cancel: cancel},
		},
		cfg: Config{
			AppName: "tuka", Sessions: service,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_use", Content: "/use session-1",
	}
	if err := plugin.handleMessage(runContext, message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "当前回复仍在执行") {
		t.Fatalf("active-run reply = %#v", outbound.sent)
	}
	if err := plugin.handleSessionCardAction(runContext, &channeltypes.CardActionEvent{
		MessageID: "om_sessions_card",
		ChatID:    message.ChatID,
		Operator:  channeltypes.CardActionOperator{OpenID: "ou_member"},
		Action: channeltypes.CardActionPayload{Value: map[string]any{
			"action": sessionActionUse, "scope_kind": string(conversationGroup), "session_id": "session-1",
		}},
	}); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[1].Text, "当前回复仍在执行") {
		t.Fatalf("active-run card reply = %#v", outbound.sent)
	}
	message.MessageID = "om_new"
	message.Content = "/new"
	if err := plugin.handleMessage(runContext, message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 3 || !strings.Contains(outbound.sent[2].Text, "等待完成后再创建新会话") {
		t.Fatalf("active-run /new reply = %#v", outbound.sent)
	}
}

func TestCurrentSessionRepairsInvalidSelectionAndKeepsScopesIsolated(t *testing.T) {
	services, err := tukaruntime.NewPersistentServices(
		context.Background(), filepath.Join(t.TempDir(), "sessions.db"),
	)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = services.Close() }()
	plugin := &Plugin{cfg: Config{
		AppName: "tuka", Sessions: services.Sessions,
		SessionCatalog: services.Catalog, SessionSelections: services.FeishuSelections,
		Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
	}}
	for _, item := range []struct {
		owner, id string
		activity  int64
	}{
		{"feishu:group:oc_chat", "group-session", 2000},
		{"feishu:topic:oc_chat:thread-1", "topic-session", 3000},
	} {
		if _, err := services.Sessions.Create(context.Background(), &session.CreateRequest{
			AppName: "tuka", UserID: item.owner, SessionID: item.id,
			State: map[string]any{
				"title": item.id, "source": sessionSourceFeishu,
				sessioncatalog.ActivityTimeStateKey: item.activity,
			},
		}); err != nil {
			t.Fatal(err)
		}
	}
	groupScope := conversationScope{
		kind: conversationGroup, key: "group:oc_chat", userID: "feishu:group:oc_chat",
	}
	topicScope := conversationScope{
		kind: conversationTopic, key: "topic:oc_chat:thread-1",
		userID: "feishu:topic:oc_chat:thread-1",
	}
	if err := services.FeishuSelections.Set(
		context.Background(), groupScope.key, groupScope.userID, "missing-session",
	); err != nil {
		t.Fatal(err)
	}
	group, err := plugin.currentSession(context.Background(), groupScope)
	if err != nil {
		t.Fatal(err)
	}
	if group.ID() != "group-session" {
		t.Fatalf("group fallback = %q", group.ID())
	}
	repaired, ok, err := services.FeishuSelections.Get(
		context.Background(), groupScope.key, groupScope.userID,
	)
	if err != nil || !ok || repaired != "group-session" {
		t.Fatalf("repaired group selection = (%q, %v, %v)", repaired, ok, err)
	}
	topic, err := plugin.currentSession(context.Background(), topicScope)
	if err != nil {
		t.Fatal(err)
	}
	if topic.ID() != "topic-session" {
		t.Fatalf("topic fallback = %q", topic.ID())
	}
	if groupScope.key == topicScope.key {
		t.Fatal("group and topic scope keys are not isolated")
	}
}

func TestScopeKeysUseChatAndThreadBoundaries(t *testing.T) {
	private := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", UserID: "ou_user",
	})
	if private.key != "p2p:oc_private" {
		t.Fatalf("private scope key = %q", private.key)
	}
	group := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatID: "oc_group", ChatType: "group", UserID: "ou_user",
	})
	if group.key != "group:oc_group" {
		t.Fatalf("group scope key = %q", group.key)
	}
	threadID := "omt_thread"
	topic := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatID: "oc_group", ChatType: "group", UserID: "ou_user",
		RawEvent: &larkim.P2MessageReceiveV1{Event: &larkim.P2MessageReceiveV1Data{
			Message: &larkim.EventMessage{ThreadId: &threadID},
		}},
	})
	if topic.key != "topic:oc_group:omt_thread" {
		t.Fatalf("topic scope key = %q", topic.key)
	}
}

func TestStopCommandWithoutActiveRun(t *testing.T) {
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_stop", Content: "/STOP",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "当前没有正在执行的回复") {
		t.Fatalf("stop reply = %#v", outbound.sent)
	}
}

// Exercise the message entry point: a cancelled SDK context and the HTTP
// deadline must not limit a Feishu run, but /stop must still cancel the Agent.
func TestMessageRunHasNoDeadlineAndStops(t *testing.T) {
	service := session.InMemoryService()
	started := make(chan context.Context, 1)
	fakeAgent, err := agent.New(agent.Config{
		Name: "long_running_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				started <- ctx
				<-ctx.Done()
				yield(nil, ctx.Err())
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	stream := &recordingStream{}
	plugin := &Plugin{
		cfg: Config{
			AppName: "tuka", Runtimes: testModelRuntimes(adkRunner, "deepseek"),
			DefaultModel: "deepseek", Sessions: service,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
		outboundChannel: &recordingOutbound{},
		slots:           make(chan struct{}, 1),
		startCard:       func(context.Context, cardMessageTarget) (responseStream, error) { return stream, nil },
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_long", ChatType: "group", MessageID: "om_long", Content: "持续关注",
	}
	userID := scopeForMessage(message).userID
	eventContext, cancel := context.WithTimeout(context.Background(), time.Minute)
	cancel()
	if err := plugin.handleMessage(eventContext, message); err != nil {
		t.Fatal(err)
	}
	defer plugin.stopRun(userID)
	select {
	case ctx := <-started:
		if deadline, ok := ctx.Deadline(); ok {
			t.Fatalf("Feishu run has deadline %v", deadline)
		}
		if err := ctx.Err(); err != nil {
			t.Fatalf("SDK cancellation reached Agent: %v", err)
		}
	case <-time.After(2 * time.Second):
		t.Fatal("Agent did not start")
	}
	stop := &channeltypes.NormalizedMessage{
		ChatID: message.ChatID, ChatType: message.ChatType, MessageID: "om_stop", Content: "/stop",
	}
	if err := plugin.handleMessage(context.Background(), stop); err != nil {
		t.Fatal(err)
	}
	deadline := time.After(2 * time.Second)
	for plugin.hasActiveRun(userID) {
		select {
		case <-deadline:
			t.Fatal("run did not stop")
		case <-time.After(time.Millisecond):
		}
	}
	if !stream.closed {
		t.Fatal("response card was not closed")
	}
	if !strings.Contains(strings.Join(stream.appended, ""), "请求已取消") {
		t.Fatalf("reply = %v", stream.appended)
	}
	if len(plugin.slots) != 0 {
		t.Fatal("run slot was not released")
	}
}

func TestStopCommandCancelsActiveRun(t *testing.T) {
	service := session.InMemoryService()
	started := make(chan struct{})
	gate := make(chan struct{})
	fakeAgent, err := agent.New(agent.Config{
		Name: "cancellable_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				partial := session.NewEvent(ctx, ctx.InvocationID())
				partial.Author = "cancellable_agent"
				partial.LLMResponse = model.LLMResponse{
					Content: genai.NewContentFromText("流式片段", genai.RoleModel),
					Partial: true,
				}
				if !yield(partial, nil) {
					return
				}
				close(started)
				select {
				case <-gate:
				case <-ctx.Done():
					yield(nil, ctx.Err())
					return
				}
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "cancellable_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      genai.NewContentFromText("最终答案", genai.RoleModel),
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
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			AppName: "tuka", Runtimes: testModelRuntimes(adkRunner, "deepseek"), DefaultModel: "deepseek", Sessions: service,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_user", Content: "请回答",
	}
	stream := &recordingStream{}
	responses := &responseCardSet{current: stream}
	runContext, cancel := context.WithCancel(context.Background())
	run := &activeRun{cancel: cancel}
	userID := scopeForMessage(message).userID
	if !plugin.tryStartRun(userID, run) {
		t.Fatal("failed to register run")
	}
	done := make(chan error, 1)
	go func() {
		defer plugin.finishRun(userID, run)
		done <- plugin.runAgent(runContext, scopeForMessage(message), message, "请回答", nil, responses)
	}()
	select {
	case <-started:
	case <-time.After(2 * time.Second):
		t.Fatal("run did not start")
	}

	busy := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_busy", Content: "再问一句",
	}
	if err := plugin.handleMessage(context.Background(), busy); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "发送 /stop 可中止") {
		t.Fatalf("busy reply = %#v", outbound.sent)
	}

	stop := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_stop", Content: "/stop",
	}
	if err := plugin.handleMessage(context.Background(), stop); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[1].Text, "已停止当前回复") {
		t.Fatalf("stop reply = %#v", outbound.sent)
	}

	select {
	case err := <-done:
		if !strings.Contains(fmt.Sprint(err), "canceled") && !strings.Contains(fmt.Sprint(err), "cancelled") {
			// ADK/context may wrap the error; the important part is the run unwound.
			if err == nil {
				t.Fatal("cancelled run returned nil")
			}
		}
	case <-time.After(2 * time.Second):
		t.Fatal("run did not stop after /stop")
	}

	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: userID})
	if err != nil {
		t.Fatal(err)
	}
	if len(listed.Sessions) != 1 {
		t.Fatalf("session count = %d", len(listed.Sessions))
	}
	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: userID, SessionID: listed.Sessions[0].ID(),
	})
	if err != nil {
		t.Fatal(err)
	}
	for event := range stored.Session.Events().All() {
		if event.TurnComplete {
			t.Fatalf("cancelled run persisted a final event: %#v", event)
		}
	}

	other := &channeltypes.NormalizedMessage{
		ChatID: "oc_other", ChatType: "group", MessageID: "om_other_stop", Content: "/stop",
	}
	if err := plugin.handleMessage(context.Background(), other); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[len(outbound.sent)-1].Text, "当前没有正在执行的回复") {
		t.Fatalf("other-scope stop reply = %#v", outbound.sent[len(outbound.sent)-1])
	}
}

type fakeBinder struct {
	url     string
	userID  string
	removed bool
	err     error
}

func (f *fakeBinder) CreatePairingCode(context.Context, string) (string, time.Time, error) {
	code := f.url
	if code == "" {
		code = "ABCDEF"
	}
	return code, time.Now().UTC().Add(10 * time.Minute), f.err
}

func (f *fakeBinder) BoundUserID(context.Context, string) (string, bool, error) {
	if f.userID == "" {
		return "", false, f.err
	}
	return f.userID, true, f.err
}

func (f *fakeBinder) UnbindOpenID(context.Context, string) (bool, error) {
	return f.removed, f.err
}

func TestDisplayBoundAccount(t *testing.T) {
	if got := displayBoundAccount("demo@arloor.com"); got != "demo（arloor.com）" {
		t.Fatalf("displayBoundAccount = %q", got)
	}
	if got := displayBoundAccount("plain"); got != "当前网页账号" {
		t.Fatalf("non-email = %q", got)
	}
}

func TestBindCommandsStayInPrivateChat(t *testing.T) {
	outbound := &recordingOutbound{}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
			Binder: &fakeBinder{url: "https://tuka.arloor.com/bind-feishu?token=abc"},
		},
	}
	group := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "group", MessageID: "om_group", Content: "/bind", UserID: "ou_user",
	}
	if err := plugin.handleMessage(context.Background(), group); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 1 || !strings.Contains(outbound.sent[0].Text, "请私聊") {
		t.Fatalf("group bind reply = %#v", outbound.sent)
	}

	private := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_private", Content: "/bind", UserID: "ou_user",
	}
	if err := plugin.handleMessage(context.Background(), private); err != nil {
		t.Fatal(err)
	}
	if len(outbound.sent) != 2 || !strings.Contains(outbound.sent[1].Text, "https://tuka.arloor.com/bind-feishu?token=abc") {
		t.Fatalf("private bind reply = %#v", outbound.sent)
	}

	private.MessageID = "om_whoami"
	private.Content = "/whoami"
	plugin.cfg.Binder = &fakeBinder{userID: "demo@arloor.com"}
	if err := plugin.handleMessage(context.Background(), private); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[2].Text, "demo（arloor.com）") || strings.Contains(outbound.sent[2].Text, "@") {
		t.Fatalf("whoami reply = %#v", outbound.sent[2])
	}

	private.MessageID = "om_unbind"
	private.Content = "/unbind"
	plugin.cfg.Binder = &fakeBinder{removed: true}
	if err := plugin.handleMessage(context.Background(), private); err != nil {
		t.Fatal(err)
	}
	if !strings.Contains(outbound.sent[3].Text, "已解除绑定") {
		t.Fatalf("unbind reply = %#v", outbound.sent[3])
	}
}

func TestConversationScopesSeparatePrivateGroupAndTopics(t *testing.T) {
	privateOne := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatType: "p2p", ChatID: "oc_private_1", UserID: "ou_user",
	})
	privateTwo := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatType: "p2p", ChatID: "oc_private_2", UserID: "ou_user",
	})
	if privateOne.kind != conversationPrivate || privateOne.userID != privateTwo.userID {
		t.Fatalf("private scopes = %#v, %#v", privateOne, privateTwo)
	}
	if privateOne.userID != "feishu:private:ou_user" {
		t.Fatalf("private user ID = %q", privateOne.userID)
	}

	groupOne := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatType: "group", ChatID: "oc_group", UserID: "ou_user_1",
	})
	groupTwo := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatType: "group", ChatID: "oc_group", UserID: "ou_user_2",
	})
	if groupOne.kind != conversationGroup || groupOne.userID != groupTwo.userID {
		t.Fatalf("group scopes = %#v, %#v", groupOne, groupTwo)
	}
	if groupOne.userID != "feishu:group:oc_group" {
		t.Fatalf("group user ID = %q", groupOne.userID)
	}
	if groupOne.userID == privateOne.userID {
		t.Fatal("private and group scopes collided")
	}

	threadOne := "omt_1"
	threadTwo := "omt_2"
	topicOne := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatType: "group", ChatID: "oc_group",
		RawEvent: &larkim.P2MessageReceiveV1{Event: &larkim.P2MessageReceiveV1Data{
			Message: &larkim.EventMessage{ThreadId: &threadOne},
		}},
	})
	topicTwo := scopeForMessage(&channeltypes.NormalizedMessage{
		ChatType: "group", ChatID: "oc_group",
		RawEvent: &larkim.P2MessageReceiveV1{Event: &larkim.P2MessageReceiveV1Data{
			Message: &larkim.EventMessage{ThreadId: &threadTwo},
		}},
	})
	if topicOne.kind != conversationTopic || topicOne.userID == topicTwo.userID || topicOne.userID == groupOne.userID {
		t.Fatalf("topic scopes = %#v, %#v; group = %#v", topicOne, topicTwo, groupOne)
	}
	if topicOne.userID != "feishu:topic:oc_group:omt_1" {
		t.Fatalf("topic user ID = %q", topicOne.userID)
	}
}

func TestNormalizedContentRemovesOnlyBotMention(t *testing.T) {
	message := &channeltypes.NormalizedMessage{
		Content: "@_user_1 请和 @_user_2 一起分析",
		Mentions: []channeltypes.Mention{
			{Key: "@_user_1", IsBot: true},
			{Key: "@_user_2", Name: "同事"},
		},
	}
	if got := normalizedContent(message); got != "请和 @_user_2 一起分析" {
		t.Fatalf("normalized content = %q", got)
	}
}

type fakeDownloader struct {
	data      map[string][]byte
	err       map[string]error
	messageID string
}

func (f fakeDownloader) DownloadImage(_ context.Context, messageID, fileKey string) ([]byte, error) {
	if messageID == "" {
		return nil, fmt.Errorf("message ID is required")
	}
	if f.messageID != "" && messageID != f.messageID {
		return nil, fmt.Errorf("unexpected message ID %q", messageID)
	}
	if err, ok := f.err[fileKey]; ok {
		return nil, err
	}
	data, ok := f.data[fileKey]
	if !ok {
		return nil, fmt.Errorf("unknown file key %q", fileKey)
	}
	return data, nil
}

var pngHeader = func() []byte {
	data, err := base64.StdEncoding.DecodeString("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
	if err != nil {
		panic(err)
	}
	return data
}()

func feishuTestPNG(t *testing.T, width, height int) []byte {
	t.Helper()
	var encoded bytes.Buffer
	if err := png.Encode(&encoded, image.NewRGBA(image.Rect(0, 0, width, height))); err != nil {
		t.Fatal(err)
	}
	return encoded.Bytes()
}

func TestImageFileKeysDedupesAndSkipsNonImages(t *testing.T) {
	message := &channeltypes.NormalizedMessage{
		Resources: []channeltypes.Resource{
			{Type: "image", FileKey: "img_1"},
			{Type: "file", FileKey: "file_1"},
			{Type: "image", FileKey: "img_1"},
			{Type: "image", FileKey: " img_2 "},
			{Type: "image"},
		},
	}
	got := imageFileKeys(message)
	if len(got) != 2 || got[0] != "img_1" || got[1] != "img_2" {
		t.Fatalf("image file keys = %#v", got)
	}
}

func TestStripImagePlaceholdersRemovesOnlyKnownKeys(t *testing.T) {
	content := "看这张图\n![image](img_1)\n和链接 ![docs](https://example.com)\n![image](img_2)"
	got := stripImagePlaceholders(content, []string{"img_1", "img_2"})
	if got != "看这张图\n\n和链接 ![docs](https://example.com)" {
		t.Fatalf("stripped content = %q", got)
	}
	if got := stripImagePlaceholders("![image](img_1)", []string{"img_1"}); got != "" {
		t.Fatalf("pure image content = %q, want empty", got)
	}
	if got := stripImagePlaceholders(content, nil); got != content {
		t.Fatal("no keys should leave content unchanged")
	}
}

func TestDownloadImagesValidatesTypeAndSize(t *testing.T) {
	oversized := append([]byte("\x89PNG\r\n\x1a\n"), make([]byte, maxImageBytes)...)
	plugin := &Plugin{
		downloader: fakeDownloader{
			data: map[string][]byte{
				"img_ok":       pngHeader,
				"img_text":     []byte("not an image"),
				"img_oversize": oversized,
			},
			err: map[string]error{"img_broken": fmt.Errorf("permission denied")},
		},
		cfg: Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))},
	}
	parts, failed := plugin.downloadImages(context.Background(), "om_msg",
		[]string{"img_ok", "img_text", "img_broken", "img_oversize"})
	if len(parts) != 1 {
		t.Fatalf("downloaded parts = %d, want 1", len(parts))
	}
	part := parts[0]
	if part.InlineData == nil || part.InlineData.MIMEType != "image/png" || string(part.InlineData.Data) != string(pngHeader) {
		t.Fatalf("image part = %#v", part.InlineData)
	}
	if len(failed) != 3 || failed[0] != 2 || failed[1] != 3 || failed[2] != 4 {
		t.Fatalf("failed positions = %#v", failed)
	}

	noDownloader := &Plugin{cfg: Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))}}
	parts, failed = noDownloader.downloadImages(context.Background(), "om_msg", []string{"img_ok"})
	if len(parts) != 0 || len(failed) != 1 {
		t.Fatalf("nil downloader parts = %d, failed = %#v", len(parts), failed)
	}

	withDownloader := &Plugin{
		downloader: fakeDownloader{data: map[string][]byte{"img_ok": pngHeader}},
		cfg:        Config{Logger: slog.New(slog.NewTextHandler(io.Discard, nil))},
	}
	parts, failed = withDownloader.downloadImages(context.Background(), "", []string{"img_ok"})
	if len(parts) != 0 || len(failed) != 1 {
		t.Fatalf("empty message ID parts = %d, failed = %#v", len(parts), failed)
	}
}

func TestValidateImagePartsAppliesModelDimensionLimit(t *testing.T) {
	oversized := feishuTestPNG(t, maxDeepSeekImageDim+1, 1)
	parts := []*genai.Part{{InlineData: &genai.Blob{
		Data: oversized, MIMEType: "image/png", DisplayName: "feishu-image-1",
	}}}
	err := validateImageParts(parts, "deepseek")
	if contracts.CodeOf(err) != contracts.ErrInvalidArgument ||
		!strings.Contains(err.Error(), "8192") {
		t.Fatalf("deepseek validation error = %v", err)
	}
	if message := userFacingError(err); !strings.Contains(message, "8192") || strings.Contains(message, "稍后重试") {
		t.Fatalf("user-facing validation error = %q", message)
	}
	if err := validateImageParts(parts, "grok"); err != nil {
		t.Fatalf("grok validation error = %v", err)
	}
	malformed := []*genai.Part{{InlineData: &genai.Blob{
		Data: []byte("\x89PNG\r\n\x1a\n"), MIMEType: "image/png",
	}}}
	if err := validateImageParts(malformed, "deepseek"); contracts.CodeOf(err) != contracts.ErrInvalidArgument {
		t.Fatalf("malformed validation error = %v", err)
	}
}

func TestAppendImageFailureNote(t *testing.T) {
	if got := appendImageFailureNote("看看这个", []int{2}); got != "看看这个\n\n（第 2 张图片下载失败）" {
		t.Fatalf("note with content = %q", got)
	}
	if got := appendImageFailureNote("", []int{1, 3}); got != "（第 1、3 张图片下载失败）" {
		t.Fatalf("note without content = %q", got)
	}
}

func TestRunAgentStoresImagePartsInUserContent(t *testing.T) {
	service := session.InMemoryService()
	fakeAgent, err := agent.New(agent.Config{
		Name: "test_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "test_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "看到了图片"}}},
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
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	plugin := &Plugin{cfg: Config{
		AppName: "tuka", Runtimes: testModelRuntimes(adkRunner, "deepseek"), DefaultModel: "deepseek", Sessions: service,
		Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
	}}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "p2p", UserID: "ou_user",
	}
	imageParts := []*genai.Part{{InlineData: &genai.Blob{
		Data: pngHeader, MIMEType: "image/png", DisplayName: "feishu-image-1",
	}}}
	stream := &recordingStream{}
	responses := &responseCardSet{current: stream}
	if err := plugin.runAgent(context.Background(), scopeForMessage(message), message, "", imageParts, responses); err != nil {
		t.Fatal(err)
	}
	if strings.Join(stream.appended, "") != "看到了图片" || !stream.closed {
		t.Fatalf("stream = %#v", stream)
	}

	userID := scopeForMessage(message).userID
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: userID})
	if err != nil {
		t.Fatal(err)
	}
	if len(listed.Sessions) != 1 {
		t.Fatalf("session count = %d", len(listed.Sessions))
	}
	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: userID, SessionID: listed.Sessions[0].ID(),
	})
	if err != nil {
		t.Fatal(err)
	}
	var storedImages int
	var storedText string
	for event := range stored.Session.Events().All() {
		if event.Content == nil || event.Content.Role != genai.RoleUser {
			continue
		}
		for _, part := range event.Content.Parts {
			if part == nil {
				continue
			}
			if part.InlineData != nil {
				storedImages++
				if part.InlineData.MIMEType != "image/png" || string(part.InlineData.Data) != string(pngHeader) {
					t.Fatalf("stored image = %#v", part.InlineData)
				}
			}
			storedText += part.Text
		}
	}
	if storedImages != 1 {
		t.Fatalf("stored image parts = %d, want 1", storedImages)
	}
	if strings.Contains(storedText, "![image]") {
		t.Fatalf("image placeholder leaked into stored prompt %q", storedText)
	}
}

func TestCardStreamPreservesRepeatedDeltaBoundary(t *testing.T) {
	stream := &cardKitStream{lastFlush: time.Now().Add(time.Hour)}
	if err := stream.Append(context.Background(), "200"); err != nil {
		t.Fatal(err)
	}
	if err := stream.Append(context.Background(), "0"); err != nil {
		t.Fatal(err)
	}
	if stream.content != "2000" {
		t.Fatalf("stream content = %q, want 2000", stream.content)
	}
}

func TestRunAgentIgnoresTransientProgressEvents(t *testing.T) {
	service := session.InMemoryService()
	responseMetadata := func(responseID string) map[string]any {
		return map[string]any{contracts.ResponseIDMetadataKey: responseID}
	}
	newEvent := func(ctx agent.InvocationContext, response model.LLMResponse) *session.Event {
		event := session.NewEvent(ctx, ctx.InvocationID())
		event.Author = "test_agent"
		event.LLMResponse = response
		return event
	}
	fakeAgent, err := agent.New(agent.Config{
		Name: "test_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				if !yield(newEvent(ctx, model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "推理中", Thought: true}}},
					Partial:        true,
					CustomMetadata: responseMetadata("response-1"),
				}), nil) {
					return
				}
				searchingMetadata := responseMetadata("response-1")
				searchingMetadata[contracts.HostedToolStatusMetadataKey] = map[string]any{
					"name": "web_search", "call_id": "ws_1", "status": "searching",
				}
				if !yield(newEvent(ctx, model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{}},
					Partial:        true,
					CustomMetadata: searchingMetadata,
				}), nil) {
					return
				}
				if !yield(newEvent(ctx, model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "先查一下"}}},
					Partial:        true,
					CustomMetadata: responseMetadata("response-1"),
				}), nil) {
					return
				}
				if !yield(newEvent(ctx, model.LLMResponse{
					Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{
						FunctionCall: &genai.FunctionCall{Name: "shell", Args: map[string]any{"command": "ls"}},
					}}},
					CustomMetadata: responseMetadata("response-1"),
				}), nil) {
					return
				}
				if !yield(newEvent(ctx, model.LLMResponse{
					Content: &genai.Content{Role: genai.RoleUser, Parts: []*genai.Part{{
						FunctionResponse: &genai.FunctionResponse{Name: "shell", Response: map[string]any{"output": "ok"}},
					}}},
				}), nil) {
					return
				}
				if !yield(newEvent(ctx, model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "最终答案"}}},
					Partial:        true,
					CustomMetadata: responseMetadata("response-2"),
				}), nil) {
					return
				}
				yield(newEvent(ctx, model.LLMResponse{
					Content:        &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "最终答案"}}},
					TurnComplete:   true,
					CustomMetadata: responseMetadata("response-2"),
				}), nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	adkRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	plugin := &Plugin{cfg: Config{
		AppName: "tuka", Runtimes: testModelRuntimes(adkRunner, "deepseek"), DefaultModel: "deepseek", Sessions: service,
		Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
	}}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_chat", ChatType: "p2p", UserID: "ou_user",
	}
	streams := []*recordingStream{{}}
	responses := &responseCardSet{
		current: streams[0],
		start: func(context.Context) (responseStream, error) {
			stream := &recordingStream{}
			streams = append(streams, stream)
			return stream, nil
		},
	}
	if err := plugin.runAgent(context.Background(), scopeForMessage(message), message, "查一下", nil, responses); err != nil {
		t.Fatal(err)
	}

	if len(streams) != 2 {
		t.Fatalf("response cards = %d, want 2", len(streams))
	}
	if got := strings.Join(streams[0].appended, ""); got != "先查一下" {
		t.Fatalf("first card text = %q", got)
	}
	if got := strings.Join(streams[1].appended, ""); got != "最终答案" {
		t.Fatalf("second card text = %q", got)
	}
	if !streams[0].closed || !streams[1].closed {
		t.Fatal("both cards should be closed")
	}
}

func TestResponseCardTargetsOnlyReplyToUserForFirstResponse(t *testing.T) {
	message := &channeltypes.NormalizedMessage{ChatID: "oc_chat", MessageID: "om_user"}
	first, followup := responseCardTargets(message)
	if first.replyMessageID != message.MessageID || first.chatID != "" {
		t.Fatalf("first response target = %#v", first)
	}
	if followup.chatID != message.ChatID || followup.replyMessageID != "" {
		t.Fatalf("follow-up response target = %#v", followup)
	}
}

func TestRunScheduledStreamsToOpenIDAndIsolatesSession(t *testing.T) {
	service := session.InMemoryService()
	fakeAgent, err := agent.New(agent.Config{
		Name: "test_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "test_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "早报正文"}}},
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
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	var targets []cardMessageTarget
	stream := &recordingStream{}
	resolver := &fakeModelResolver{model: "deepseek"}
	plugin := &Plugin{cfg: Config{
		AppName: "tuka", DefaultModel: "grok", Sessions: service,
		Runtimes: map[string]ModelRuntime{
			"deepseek": {Runner: adkRunner, ModelSystem: "deepseek"},
			"grok":     {Runner: adkRunner, ModelSystem: "grok"},
		},
		ModelResolver: resolver, Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
	}}
	plugin.startCard = func(_ context.Context, target cardMessageTarget) (responseStream, error) {
		targets = append(targets, target)
		return stream, nil
	}
	sessionID, err := plugin.RunScheduled(context.Background(), "demo@arloor.com", "ou_user", "早报", "早报 12-15 09", "总结行情")
	if err != nil {
		t.Fatal(err)
	}
	if sessionID == "" {
		t.Fatal("missing session id")
	}
	if len(targets) == 0 || targets[0].openID != "ou_user" || !strings.Contains(targets[0].title, "早报") {
		t.Fatalf("targets = %#v", targets)
	}
	if text := strings.Join(stream.appended, ""); !strings.HasPrefix(text, "早报正文\n\n") ||
		!strings.Contains(text, "不支持直接续聊") || strings.Count(text, "/sessions") != 1 || len(targets) != 1 || !stream.closed {
		t.Fatalf("streamed = %#v", stream.appended)
	}
	full, err := service.Get(t.Context(), &session.GetRequest{AppName: "tuka", UserID: "demo@arloor.com", SessionID: sessionID})
	if err != nil {
		t.Fatal(err)
	}
	var storedAnswer string
	for ev := range full.Session.Events().All() {
		if ev.Content == nil {
			continue
		}
		text := answerText(ev.Content)
		if strings.Contains(text, "/sessions") {
			t.Fatal("delivery footer leaked into session history")
		}
		if ev.Content.Role == genai.RoleModel {
			storedAnswer += text
		}
	}
	if storedAnswer != "早报正文" {
		t.Fatalf("stored answer = %q", storedAnswer)
	}
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "demo@arloor.com"})
	if err != nil || len(listed.Sessions) != 1 {
		t.Fatalf("schedule sessions = %#v err=%v", listed, err)
	}
	stored := listed.Sessions[0]
	if title, _ := stored.State().Get("title"); title != "早报 12-15 09" {
		t.Fatalf("title = %#v", title)
	}
	if source, _ := stored.State().Get("source"); source != "schedule" {
		t.Fatalf("source = %#v", source)
	}
	if modelProvider, _ := stored.State().Get("modelProvider"); modelProvider != "deepseek" || resolver.calls != 1 {
		t.Fatalf("modelProvider = %#v, resolver calls = %d", modelProvider, resolver.calls)
	}
	isolated, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "feishu:private:ou_user"})
	if err != nil || len(isolated.Sessions) != 0 {
		t.Fatalf("private sessions = %#v err=%v", isolated, err)
	}
	legacy, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "feishu:schedule:ou_user"})
	if err != nil || len(legacy.Sessions) != 0 {
		t.Fatalf("legacy schedule sessions = %#v err=%v", legacy, err)
	}
}

func newBoundTestPlugin(t *testing.T, binder AccountBinder) (*Plugin, session.Service) {
	t.Helper()
	service := session.InMemoryService()
	fakeAgent, err := agent.New(agent.Config{
		Name: "test_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "test_agent"
				final.LLMResponse = model.LLMResponse{
					Content:      &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{Text: "答复"}}},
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
		AppName: "tuka", Agent: fakeAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	return &Plugin{cfg: Config{
		AppName: "tuka", Runtimes: testModelRuntimes(adkRunner, "grok"), DefaultModel: "grok", Sessions: service,
		Binder: binder,
		Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
	}}, service
}

func newRecordingResponses() *responseCardSet {
	return &responseCardSet{
		current: &recordingStream{},
		start: func(context.Context) (responseStream, error) {
			return &recordingStream{}, nil
		},
	}
}

func TestBoundUserModelPreferenceRoutesNewFeishuSessionsAndKeepsExistingLock(t *testing.T) {
	service := session.InMemoryService()
	var deepSeekCalls, grokCalls int
	resolver := &fakeModelResolver{model: "deepseek"}
	plugin := &Plugin{
		outboundChannel: &recordingOutbound{},
		cfg: Config{
			AppName: "tuka", Sessions: service, DefaultModel: "grok",
			Runtimes: map[string]ModelRuntime{
				"deepseek": {Runner: newAnswerRunner(t, service, "deepseek", "DeepSeek答复", &deepSeekCalls), ModelSystem: "deepseek"},
				"grok":     {Runner: newAnswerRunner(t, service, "grok", "Grok答复", &grokCalls), ModelSystem: "grok"},
			},
			Binder: &fakeBinder{userID: "demo@arloor.com"}, ModelResolver: resolver,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_bound",
	}
	scope := plugin.resolveScope(context.Background(), message)
	imageParts := []*genai.Part{{InlineData: &genai.Blob{
		Data: pngHeader, MIMEType: "image/png", DisplayName: "feishu-image-1",
	}}}
	if err := plugin.runAgent(context.Background(), scope, message, "看看这张图", imageParts, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	if resolver.calls != 1 || resolver.userID != "demo@arloor.com" || deepSeekCalls != 1 || grokCalls != 0 {
		t.Fatalf("resolver=(calls=%d user=%q), runtime calls=(deepseek=%d grok=%d)",
			resolver.calls, resolver.userID, deepSeekCalls, grokCalls)
	}
	current, err := plugin.currentSession(context.Background(), scope)
	if err != nil {
		t.Fatal(err)
	}
	if got := sessionModel(current); got != "deepseek" {
		t.Fatalf("session model = %q, want deepseek", got)
	}
	full, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: scope.userID, SessionID: current.ID(),
	})
	if err != nil {
		t.Fatal(err)
	}
	var storedImage bool
	for event := range full.Session.Events().All() {
		if event.Author != "user" || event.Content == nil {
			continue
		}
		for _, part := range event.Content.Parts {
			storedImage = storedImage || part.InlineData != nil
		}
	}
	if !storedImage {
		t.Fatal("DeepSeek-routed Feishu turn did not retain its image input")
	}

	resolver.model = "grok"
	message.MessageID = "om_second"
	if err := plugin.runAgent(context.Background(), scope, message, "继续", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	if resolver.calls != 1 || deepSeekCalls != 2 || grokCalls != 0 {
		t.Fatalf("existing model lock changed: resolver=%d deepseek=%d grok=%d", resolver.calls, deepSeekCalls, grokCalls)
	}

	// Keep the old session's final event and the new session creation on
	// distinct Windows clock ticks so latest-session selection is deterministic.
	time.Sleep(2 * time.Millisecond)
	message.MessageID = "om_new"
	if err := plugin.createNewSession(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	newSession, err := plugin.currentSession(context.Background(), scope)
	if err != nil {
		t.Fatal(err)
	}
	if newSession.ID() == current.ID() || newSession.Events().Len() != 0 || sessionModel(newSession) != "grok" {
		t.Fatalf("created session = (id=%q events=%d model=%q), previous=%q",
			newSession.ID(), newSession.Events().Len(), sessionModel(newSession), current.ID())
	}
	message.MessageID = "om_third"
	if err := plugin.runAgent(context.Background(), scope, message, "新会话", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	if resolver.calls != 2 || deepSeekCalls != 2 || grokCalls != 1 {
		t.Fatalf("new session did not use changed preference: resolver=%d deepseek=%d grok=%d", resolver.calls, deepSeekCalls, grokCalls)
	}
}

func TestRepeatedNewReappliesBoundUserDefaultModel(t *testing.T) {
	service := session.InMemoryService()
	outbound := &recordingOutbound{}
	resolver := &fakeModelResolver{model: "deepseek"}
	plugin := &Plugin{
		outboundChannel: outbound,
		cfg: Config{
			AppName: "tuka", Sessions: service, DefaultModel: "deepseek",
			Runtimes: map[string]ModelRuntime{"deepseek": {}, "grok": {}},
			Binder:   &fakeBinder{userID: "demo@arloor.com"}, ModelResolver: resolver,
			Logger: slog.New(slog.NewTextHandler(io.Discard, nil)),
		},
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_new_1", UserID: "ou_bound", Content: "/new",
	}
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	listed, err := service.List(context.Background(), &session.ListRequest{
		AppName: "tuka", UserID: "demo@arloor.com",
	})
	if err != nil || len(listed.Sessions) != 1 {
		t.Fatalf("initial sessions = %d, err = %v", len(listed.Sessions), err)
	}
	sessionID := listed.Sessions[0].ID()

	resolver.model = "grok"
	message.MessageID = "om_new_2"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if got := sessionModel(stored.Session); got != "grok" {
		t.Fatalf("reused session model = %q, want grok", got)
	}
	if stored.Session.Events().Len() != 1 {
		t.Fatalf("metadata events = %d, want 1", stored.Session.Events().Len())
	}
	metadata := stored.Session.Events().At(0)
	if !strings.HasPrefix(metadata.InvocationID, "metadata-") {
		t.Fatalf("model update invocation = %q, want metadata-*", metadata.InvocationID)
	}
	currentID, isNew, err := plugin.currentSessionID(context.Background(), conversationScope{
		kind: conversationPrivate, userID: "demo@arloor.com", bound: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	if currentID != sessionID || !isNew {
		t.Fatalf("current session = (id=%q isNew=%v), want reused empty %q", currentID, isNew, sessionID)
	}

	message.MessageID = "om_new_3"
	if err := plugin.handleMessage(context.Background(), message); err != nil {
		t.Fatal(err)
	}
	stored, err = service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: sessionID,
	})
	if err != nil {
		t.Fatal(err)
	}
	if stored.Session.Events().Len() != 1 {
		t.Fatalf("unchanged default added metadata: events=%d", stored.Session.Events().Len())
	}
	if resolver.calls != 3 {
		t.Fatalf("default model resolver calls = %d, want 3", resolver.calls)
	}
	if len(outbound.sent) != 3 || !strings.Contains(outbound.sent[1].Text, sessionID) || !strings.Contains(outbound.sent[2].Text, sessionID) {
		t.Fatalf("replies = %#v, want reused session %q", outbound.sent, sessionID)
	}
}

func TestBoundPrivateChatOwnsSessionsUnderProductUser(t *testing.T) {
	plugin, service := newBoundTestPlugin(t, &fakeBinder{userID: "demo@arloor.com"})
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_bound",
	}
	scope := plugin.resolveScope(context.Background(), message)
	if !scope.bound || scope.userID != "demo@arloor.com" || scope.kind != conversationPrivate {
		t.Fatalf("resolved scope = %#v", scope)
	}

	if err := plugin.runAgent(context.Background(), scope, message, "请分析今天的大盘走势", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	listed, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "demo@arloor.com"})
	if err != nil || len(listed.Sessions) != 1 {
		t.Fatalf("product sessions = %d err=%v", len(listed.Sessions), err)
	}
	feishuSession := listed.Sessions[0]
	if source, _ := feishuSession.State().Get("source"); source != "feishu" {
		t.Fatalf("source = %#v", source)
	}
	if title, _ := feishuSession.State().Get("title"); title != "请分析今天的大盘走势" {
		t.Fatalf("title = %#v", title)
	}
	if modelProvider, _ := feishuSession.State().Get("modelProvider"); modelProvider != "grok" {
		t.Fatalf("modelProvider = %#v", modelProvider)
	}
	isolated, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "feishu:private:ou_bound"})
	if err != nil || len(isolated.Sessions) != 0 {
		t.Fatalf("channel-identity sessions = %d err=%v", len(isolated.Sessions), err)
	}

	// 网页侧随后创建了一个更新的普通会话；飞书续聊必须仍回到 source=feishu
	// 的会话，而不是接管这条网页会话。
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "web-session",
		State: map[string]any{"title": "网页会话"},
	}); err != nil {
		t.Fatal(err)
	}
	message.MessageID = "om_second"
	scope = plugin.resolveScope(context.Background(), message)
	if err := plugin.runAgent(context.Background(), scope, message, "继续", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	listed, err = service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "demo@arloor.com"})
	if err != nil || len(listed.Sessions) != 2 {
		t.Fatalf("product sessions after second turn = %d err=%v", len(listed.Sessions), err)
	}
	web, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "web-session",
	})
	if err != nil {
		t.Fatal(err)
	}
	if web.Session.Events().Len() != 0 {
		t.Fatalf("Feishu turn leaked into the web session: %d events", web.Session.Events().Len())
	}
	continued, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: feishuSession.ID(),
	})
	if err != nil {
		t.Fatal(err)
	}
	if continued.Session.Events().Len() < 4 {
		t.Fatalf("second turn did not continue the Feishu session: %d events", continued.Session.Events().Len())
	}
}

func TestEmptySessionFromNewUsesFirstMessageForGeneratedTitle(t *testing.T) {
	plugin, service := newBoundTestPlugin(t, &fakeBinder{userID: "demo@arloor.com"})
	generator := &fixedTitleGenerator{title: "A股大盘走势分析"}
	runtime := plugin.cfg.Runtimes["grok"]
	runtime.TitleGenerator = generator
	plugin.cfg.Runtimes["grok"] = runtime
	if _, err := service.Create(context.Background(), &session.CreateRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "from-new",
		State: plugin.newSessionState(context.Background(), conversationPrivate, "", "grok"),
	}); err != nil {
		t.Fatal(err)
	}
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_bound",
	}
	scope := plugin.resolveScope(context.Background(), message)
	sessionID, isNew, err := plugin.currentSessionID(context.Background(), scope)
	if err != nil || sessionID != "from-new" || !isNew {
		t.Fatalf("current session = (%q, %v), err=%v", sessionID, isNew, err)
	}
	if err := plugin.runAgent(context.Background(), scope, message, "请分析今天的大盘走势和主要板块", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	stored, err := service.Get(context.Background(), &session.GetRequest{
		AppName: "tuka", UserID: "demo@arloor.com", SessionID: "from-new",
	})
	if err != nil {
		t.Fatal(err)
	}
	if title, _ := stored.Session.State().Get("title"); title != generator.title {
		t.Fatalf("title = %#v, want %q", title, generator.title)
	}
	if generator.calls != 1 {
		t.Fatalf("title generator calls = %d, want 1", generator.calls)
	}
}

func TestFeishuRewritesTitleWhileLongRunIsStillInProgress(t *testing.T) {
	plugin, _ := newBoundTestPlugin(t, &fakeBinder{userID: "demo@arloor.com"})
	svc, err := tukaruntime.NewPersistentServices(t.Context(), filepath.Join(t.TempDir(), "feishu.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer svc.Close()
	service := svc.Sessions
	plugin.cfg.Sessions = service
	titleUpdated := make(chan string, 1)
	plugin.cfg.OnTitleUpdated = func(_ string, title string) {
		titleUpdated <- title
	}
	releaseAgent := make(chan struct{})
	slowAgent, err := agent.New(agent.Config{
		Name: "feishu_slow_agent",
		Run: func(ctx agent.InvocationContext) iter.Seq2[*session.Event, error] {
			return func(yield func(*session.Event, error) bool) {
				step := session.NewEvent(ctx, ctx.InvocationID())
				step.Author = "feishu_slow_agent"
				step.LLMResponse = model.LLMResponse{Content: genai.NewContentFromText("正在操作浏览器", genai.RoleModel)}
				if !yield(step, nil) {
					return
				}
				<-releaseAgent
				final := session.NewEvent(ctx, ctx.InvocationID())
				final.Author = "feishu_slow_agent"
				final.LLMResponse = model.LLMResponse{Content: genai.NewContentFromText("任务完成", genai.RoleModel), TurnComplete: true}
				yield(final, nil)
			}
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	slowRunner, err := runner.New(runner.Config{
		AppName: "tuka", Agent: slowAgent, SessionService: service, AutoCreateSession: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	generator := &fixedTitleGenerator{title: "飞书长程任务标题"}
	plugin.cfg.Runtimes["grok"] = ModelRuntime{
		Runner: slowRunner, ModelSystem: "grok", TitleGenerator: generator,
	}

	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_long", UserID: "ou_bound",
	}
	scope := plugin.resolveScope(context.Background(), message)
	runErrCh := make(chan error, 1)
	go func() {
		runErrCh <- plugin.runAgent(context.Background(), scope, message, "请打开浏览器帮我排查今天的所有订单异常情况", nil, newRecordingResponses())
	}()

	select {
	case gotTitle := <-titleUpdated:
		if gotTitle != "飞书长程任务标题" {
			t.Fatalf("OnTitleUpdated title = %q, want %q", gotTitle, "飞书长程任务标题")
		}
	case <-time.After(3 * time.Second):
		t.Fatal("timed out waiting for Feishu mid-run title update before agent completes")
	}

	close(releaseAgent)
	if err := <-runErrCh; err != nil {
		t.Fatalf("runAgent err = %v", err)
	}
	current, err := plugin.currentSession(t.Context(), scope)
	if err != nil || current == nil {
		t.Fatalf("current session: %v", err)
	}
	got, err := service.Get(t.Context(), &session.GetRequest{AppName: plugin.cfg.AppName, UserID: scope.userID, SessionID: current.ID()})
	if err != nil {
		t.Fatal(err)
	}
	if sessionTitle(got.Session) != "飞书长程任务标题" {
		t.Fatal("title was lost")
	}
	for ev := range got.Session.Events().All() {
		if ev.Actions.StateDelta["title"] != nil {
			t.Fatal("title appended to chat history")
		}
	}
}

func TestUnboundPrivateChatKeepsChannelIdentity(t *testing.T) {
	plugin, service := newBoundTestPlugin(t, &fakeBinder{})
	message := &channeltypes.NormalizedMessage{
		ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_free",
	}
	scope := plugin.resolveScope(context.Background(), message)
	if scope.bound || scope.userID != "feishu:private:ou_free" {
		t.Fatalf("resolved scope = %#v", scope)
	}
	if err := plugin.runAgent(context.Background(), scope, message, "你好", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	isolated, err := service.List(context.Background(), &session.ListRequest{AppName: "tuka", UserID: "feishu:private:ou_free"})
	if err != nil || len(isolated.Sessions) != 1 {
		t.Fatalf("channel-identity sessions = %d err=%v", len(isolated.Sessions), err)
	}
}

func TestUserFacingError(t *testing.T) {
	tests := []struct {
		name string
		err  error
		want string
	}{
		{
			name: "rate limited",
			err:  &contracts.Error{Code: contracts.ErrRateLimited, Message: "Grok status 429", Retryable: true},
			want: "\n\n模型上游请求过多，请稍后重试。",
		},
		{
			name: "unavailable",
			err:  &contracts.Error{Code: contracts.ErrUnavailable, Message: "503", Retryable: true},
			want: "\n\n模型上游服务暂时不可用或连接中断，请稍后重试。",
		},
		{
			name: "upstream timeout",
			err:  contracts.E(contracts.ErrTimeout, "upstream timed out", nil),
			want: "\n\n模型上游响应超时，请稍后重试。",
		},
		{
			name: "context deadline exceeded",
			err:  fmt.Errorf("run failed: %w", context.DeadlineExceeded),
			want: "\n\n响应超时，请稍后重试。",
		},
		{
			name: "context canceled",
			err:  fmt.Errorf("run failed: %w", context.Canceled),
			want: "\n\n请求已取消。",
		},
		{
			name: "contract cancelled",
			err:  contracts.E(contracts.ErrCancelled, "cancelled", nil),
			want: "\n\n请求已取消。",
		},
		{
			name: "auth required",
			err:  contracts.E(contracts.ErrAuthRequired, "401", nil),
			want: "\n\n模型服务鉴权失败，请联系管理员检查上游凭据。",
		},
		{
			name: "permission denied",
			err:  contracts.E(contracts.ErrPermissionDenied, "403", nil),
			want: "\n\n模型服务拒绝了当前请求，请联系管理员检查上游权限。",
		},
		{
			name: "output limit",
			err:  contracts.E(contracts.ErrOutputLimit, "max tokens", nil),
			want: "\n\n回答达到模型输出上限，请缩小问题范围后重试。",
		},
		{
			name: "retryable protocol error",
			err:  &contracts.Error{Code: contracts.ErrProviderProtocol, Message: "eof", Retryable: true},
			want: "\n\n模型上游响应流意外中断，请稍后重试。",
		},
		{
			name: "non-retryable protocol error",
			err:  contracts.E(contracts.ErrProviderProtocol, "malformed", nil),
			want: "\n\n模型上游返回了无法识别的响应。",
		},
		{
			name: "unsupported capability",
			err:  contracts.E(contracts.ErrUnsupportedCapability, "no vision", nil),
			want: "\n\n当前模型不支持这项请求能力。",
		},
		{
			name: "budget exceeded",
			err:  contracts.E(contracts.ErrBudgetExceeded, "budget", nil),
			want: "\n\n本次请求超出模型资源预算，请缩小问题范围后重试。",
		},
		{
			name: "invalid argument preserves message",
			err:  contracts.E(contracts.ErrInvalidArgument, "图片格式不受支持。", nil),
			want: "\n\n图片格式不受支持。",
		},
		{
			name: "invalid argument empty message falls back",
			err:  contracts.E(contracts.ErrInvalidArgument, "   ", nil),
			want: "\n\n模型服务未接受当前请求，请调整内容后重试。",
		},
		{
			name: "internal fallback",
			err:  fmt.Errorf("unexpected failure"),
			want: "\n\n处理消息失败，请稍后重试。",
		},
	}

	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			if got := userFacingError(tc.err); got != tc.want {
				t.Fatalf("userFacingError(%v) = %q, want %q", tc.err, got, tc.want)
			}
		})
	}
}

func TestFeishuBusyPlaceholderRejectsFirstMessageAndModelChanges(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	p, _ := newBoundTestPlugin(t, &fakeBinder{userID: "owner"})
	p.cfg.Sessions, p.cfg.SessionSelections = services.Sessions, services.FeishuSelections
	out := &recordingOutbound{}
	p.outboundChannel = out
	var calls int
	p.cfg.DefaultModel = "deepseek"
	p.cfg.Runtimes = map[string]ModelRuntime{
		"grok":     {Runner: newAnswerRunner(t, services.Sessions, "grok", "answer", &calls)},
		"deepseek": {Runner: newAnswerRunner(t, services.Sessions, "deepseek", "answer", &calls)},
	}
	p.cfg.SetDefaultModel = func(context.Context, string) error {
		t.Fatal("busy card action changed the default model")
		return nil
	}
	msg := &channeltypes.NormalizedMessage{ChatID: "oc_private", ChatType: "p2p", MessageID: "om_first", UserID: "ou_bound"}
	scope := p.resolveScope(ctx, msg)
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{
		AppName: "tuka", UserID: scope.userID, SessionID: "shared",
		State: map[string]any{"title": "before", "source": "feishu", "feishuEmpty": true, "modelProvider": "grok"},
	})
	if err != nil {
		t.Fatal(err)
	}
	if err := p.selectSession(ctx, scope, "shared"); err != nil {
		t.Fatal(err)
	}
	other, err := tukaruntime.BeginChannelRun(ctx, services.Sessions, "tuka", scope.userID, created.Session)
	if err != nil {
		t.Fatal(err)
	}
	defer other.Close()
	if err := p.runAgent(ctx, scope, msg, "rejected", nil, newRecordingResponses()); !errors.Is(err, tukaruntime.ErrSessionBusy) {
		t.Fatalf("first message: %v", err)
	}
	if err := p.createNewSession(ctx, msg); err != nil {
		t.Fatal(err)
	}
	if err := p.handleModelCardAction(ctx, &channeltypes.CardActionEvent{
		MessageID: "om_model_card", ChatID: msg.ChatID,
		Operator: channeltypes.CardActionOperator{OpenID: msg.UserID},
		Action: channeltypes.CardActionPayload{Value: map[string]any{
			"action": modelActionUse, "scope_kind": string(conversationPrivate), "provider": "deepseek",
		}},
	}); err != nil {
		t.Fatal(err)
	}
	if len(out.sent) != 2 || !strings.Contains(out.sent[0].Text, "会话正在处理") || !strings.Contains(out.sent[1].Text, "会话正在处理") {
		t.Fatalf("expected busy replies for /new and model card: %+v", out.sent)
	}
	current, err := p.currentSession(ctx, scope)
	if err != nil {
		t.Fatal(err)
	}
	if calls != 0 || current.ID() != "shared" || current.Events().Len() != 0 || !sessioncatalog.IsEmptyChannel(current) ||
		sessionTitle(current) != "before" || sessionModel(current) != "grok" || !current.LastUpdateTime().Equal(created.Session.LastUpdateTime()) {
		t.Fatalf("busy requests changed placeholder: calls=%d events=%d title=%q model=%q", calls, current.Events().Len(), sessionTitle(current), sessionModel(current))
	}
	ev := session.NewEvent(other.Context, "other")
	ev.Author = "system"
	ev.Actions.StateDelta["modelProvider"] = "deepseek"
	if err := services.Sessions.AppendEvent(other.Context, created.Session, ev); err != nil {
		t.Fatal(err)
	}
	other.Close()
	if err := p.runAgent(ctx, scope, msg, "accepted", nil, newRecordingResponses()); err != nil {
		t.Fatal(err)
	}
	current, err = p.currentSession(ctx, scope)
	if err != nil || calls != 1 || sessioncatalog.IsEmptyChannel(current) || sessionTitle(current) != "accepted" || sessionModel(current) != "deepseek" {
		t.Fatalf("retry did not initialize once: calls=%d session=%v err=%v", calls, current, err)
	}
}

func TestScheduledSessionReservedDuringFeishuCardSetup(t *testing.T) {
	ctx := t.Context()
	services, err := tukaruntime.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer services.Close()
	p, _ := newBoundTestPlugin(t, &fakeBinder{userID: "owner"})
	p.cfg.Sessions = services.Sessions
	guard := services.Sessions.(interface {
		RunActive(string, string, string) bool
	})
	p.startCard = func(ctx context.Context, _ cardMessageTarget) (responseStream, error) {
		list, err := services.Sessions.List(ctx, &session.ListRequest{AppName: "tuka", UserID: "owner"})
		if err != nil || len(list.Sessions) != 1 {
			t.Fatalf("scheduled session: %v %v", list, err)
		}
		if !guard.RunActive("tuka", "owner", list.Sessions[0].ID()) {
			t.Fatal("scheduled session could be deleted before streaming")
		}
		return nil, io.ErrClosedPipe
	}
	id, err := p.RunScheduled(ctx, "owner", "ou_user", "task", "title", "run")
	if !errors.Is(err, io.ErrClosedPipe) || id == "" || guard.RunActive("tuka", "owner", id) {
		t.Fatalf("failed card setup did not release the reservation: id=%q err=%v", id, err)
	}
}

func TestLiveAccessRevokesExistingScopes(t *testing.T) {
	active, unbound := true, true
	groups := []string{"one"}
	p := &Plugin{cfg: Config{StrictAccess: true, LiveAccess: func() (bool, bool, []string) { return active, unbound, groups }}}
	dm, group := conversationScope{kind: conversationPrivate}, conversationScope{kind: conversationGroup}
	if !p.allowed(dm, "dm") || !p.allowed(group, "one") || p.allowed(group, "two") {
		t.Fatal("initial access policy")
	}
	unbound, groups = false, []string{"two"}
	if p.allowed(dm, "dm") || p.allowed(group, "one") || !p.allowed(group, "two") {
		t.Fatal("stale policy after ACL change")
	}
	dm.bound = true
	if !p.allowed(dm, "dm") {
		t.Fatal("bound DM should remain available")
	}
	active = false
	if p.allowed(dm, "dm") || p.allowed(group, "two") {
		t.Fatal("retired bot still has access")
	}
}

func TestQuestionDeliveryRestoresOriginalThread(t *testing.T) {
	out := &recordingOutbound{}
	p := &Plugin{cfg: Config{AppID: "fixture", StrictAccess: true}, allowedGroups: map[string]struct{}{"chat": {}}, outboundChannel: out}
	r := hitl.Record{PendingQuestion: hitl.PendingQuestion{UserID: "feishu:topic:chat:thread"}, Origin: hitl.Origin{Channel: "feishu", Account: "fixture", Chat: "chat", Thread: "thread", Message: "root-message", ChatType: "group", Peer: "sender"}}
	text := "result"
	if err := p.QuestionDelivery(t.Context(), r, &text); err != nil {
		t.Fatal(err)
	}
	if len(out.sent) != 1 || out.sent[0].ChatID != "chat" || out.sent[0].ReplyMessageID != "root-message" {
		t.Fatal("lost original destination")
	}
	delete(p.allowedGroups, "chat")
	if err := p.QuestionDelivery(t.Context(), r, &text); err == nil || len(out.sent) != 1 {
		t.Fatal("delivered after authorization revoked")
	}
}
