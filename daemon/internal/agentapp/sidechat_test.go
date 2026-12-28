package agentapp

import (
	"context"
	"iter"
	"slices"
	"sync"
	"testing"
	"time"

	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"github.com/arloor/tuka/daemon/internal/turncontext"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

type sideChatRecordingModel struct {
	mu           sync.Mutex
	instructions []string
	contents     [][]*genai.Content
}

func (*sideChatRecordingModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (*sideChatRecordingModel) Name() string                     { return "sidechat-fixture" }

func (m *sideChatRecordingModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.mu.Lock()
	var instruction string
	if req.Config != nil && req.Config.SystemInstruction != nil {
		for _, p := range req.Config.SystemInstruction.Parts {
			if p != nil {
				instruction += p.Text
			}
		}
	}
	m.instructions = append(m.instructions, instruction)
	ordered := turncontext.ForModel(req.Contents)
	snapshot := make([]*genai.Content, len(ordered))
	copy(snapshot, ordered)
	m.contents = append(m.contents, snapshot)
	m.mu.Unlock()

	return func(yield func(*model.LLMResponse, error) bool) {
		yield(&model.LLMResponse{
			Content:      genai.NewContentFromText("ok", genai.RoleModel),
			FinishReason: genai.FinishReasonStop,
		}, nil)
	}
}

func contentTexts(contents []*genai.Content) []string {
	out := make([]string, 0, len(contents))
	for _, c := range contents {
		if c == nil {
			continue
		}
		var text string
		for _, p := range c.Parts {
			if p != nil && p.Text != "" {
				text += p.Text
			}
		}
		out = append(out, text)
	}
	return out
}

func TestSideChatPluginInjectsBoundaryOnceAndKeepsPrefixStable(t *testing.T) {
	ctx := context.Background()
	svc := session.InMemoryService()
	rec := &sideChatRecordingModel{}
	clock := func() time.Time { return time.Date(2026, 12, 27, 12, 0, 0, 0, time.UTC) }

	ag, err := New(Config{
		Model:       rec,
		Instruction: "stable-system-instruction",
		Now:         clock,
	})
	if err != nil {
		t.Fatalf("agentapp.New: %v", err)
	}
	markPlugin, err := plugin.New(plugin.Config{
		Name:                  "mark_input",
		OnUserMessageCallback: turncontext.MarkInput,
	})
	if err != nil {
		t.Fatalf("markPlugin: %v", err)
	}
	sidePlugin, err := SideChatPlugin(svc)
	if err != nil {
		t.Fatalf("SideChatPlugin: %v", err)
	}
	r, err := runner.New(runner.Config{
		AppName:           "tuka",
		Agent:             ag,
		SessionService:    svc,
		AutoCreateSession: true,
		PluginConfig:      runner.PluginConfig{Plugins: []*plugin.Plugin{markPlugin, sidePlugin}},
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	// 1. Main session must not receive any side-chat boundary notice.
	for _, runErr := range r.Run(ctx, "u1", "main-1", genai.NewContentFromText("主任务提问", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("main run: %v", runErr)
		}
	}
	mainTexts := contentTexts(rec.contents[0])
	if slices.Contains(mainTexts, SideChatForkBoundaryNotice) || slices.Contains(mainTexts, SideChatReminderNotice) {
		t.Fatalf("main session unexpectedly received side-chat notice: %v", mainTexts)
	}

	// 2. Side chat with inherited history (including an inherited parent compaction event before forkAfterEventId).
	created, err := svc.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "u1",
		SessionID: "side-1",
		State: map[string]any{
			sessioncatalog.SideChatStateKey: map[string]any{
				"parentSessionId":  "main-1",
				"forkAfterEventId": "p-2",
				"forkTurnCount":    1,
			},
		},
	})
	if err != nil {
		t.Fatalf("Create side-1: %v", err)
	}
	parentCompact := &session.Event{
		ID:           "p-0",
		InvocationID: "compaction-parent",
		Author:       "user",
		Timestamp:    clock().Add(-3 * time.Minute),
	}
	parentCompact.Actions.Compaction = &session.EventCompaction{
		CompactedContent: genai.NewContentFromText("父会话早先压缩摘要", genai.RoleUser),
	}
	p1 := &session.Event{
		ID:           "p-1",
		InvocationID: "inv-p1",
		Author:       "user",
		Timestamp:    clock().Add(-2 * time.Minute),
	}
	p1.Content = genai.NewContentFromText("主任务进行中诉求", genai.RoleUser)
	p2 := &session.Event{
		ID:           "p-2",
		InvocationID: "inv-p1",
		Author:       ag.Name(),
		Timestamp:    clock().Add(-time.Minute),
	}
	p2.Content = genai.NewContentFromText("主任务阶段回复", genai.RoleModel)
	for _, ev := range []*session.Event{parentCompact, p1, p2} {
		if err := svc.AppendEvent(ctx, created.Session, ev); err != nil {
			t.Fatalf("AppendEvent %s: %v", ev.ID, err)
		}
	}

	// Turn 1 in side chat: boundary must appear right after inherited history and before side turn 1 input.
	for _, runErr := range r.Run(ctx, "u1", "side-1", genai.NewContentFromText("侧边问题 1", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side turn 1: %v", runErr)
		}
	}
	if rec.instructions[0] != rec.instructions[1] {
		t.Fatalf("SystemInstruction diverged between main and side chat:\nmain=%q\nside=%q", rec.instructions[0], rec.instructions[1])
	}
	turn1Texts := contentTexts(rec.contents[1])
	boundaryIdx := slices.Index(turn1Texts, SideChatForkBoundaryNotice)
	sideInput1Idx := slices.Index(turn1Texts, "侧边问题 1")
	parentReplyIdx := slices.Index(turn1Texts, "主任务阶段回复")
	if boundaryIdx < 0 || parentReplyIdx < 0 || sideInput1Idx < 0 {
		t.Fatalf("missing expected messages in turn 1: %v", turn1Texts)
	}
	if !(parentReplyIdx < boundaryIdx && boundaryIdx == sideInput1Idx-1) {
		t.Fatalf("boundary must sit after inherited history and immediately before side input 1: %v", turn1Texts)
	}

	// Turn 2 in side chat: no second boundary injected, and prefix matches turn 1 identically.
	for _, runErr := range r.Run(ctx, "u1", "side-1", genai.NewContentFromText("侧边问题 2", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side turn 2: %v", runErr)
		}
	}
	turn2Texts := contentTexts(rec.contents[2])
	if !slices.Equal(turn2Texts[:len(turn1Texts)], turn1Texts) {
		t.Fatalf("turn 2 broke turn 1 prefix:\nturn1=%v\nturn2=%v", turn1Texts, turn2Texts)
	}
	boundaryCount := 0
	for _, txt := range turn2Texts {
		if txt == SideChatForkBoundaryNotice || txt == SideChatReminderNotice {
			boundaryCount++
		}
	}
	if boundaryCount != 1 {
		t.Fatalf("expected exactly 1 boundary notice across 2 turns, got %d (%v)", boundaryCount, turn2Texts)
	}

	// Simulate post-fork compaction inside side chat; next turn must re-inject reminder once.
	got, err := svc.Get(ctx, &session.GetRequest{AppName: "tuka", UserID: "u1", SessionID: "side-1"})
	if err != nil {
		t.Fatalf("Get side-1: %v", err)
	}
	sideCompact := &session.Event{
		ID:           "s-compact",
		InvocationID: "compaction-side",
		Author:       "user",
		Timestamp:    clock().Add(time.Minute),
	}
	sideCompact.Actions.Compaction = &session.EventCompaction{
		StartTimestamp:   clock().Add(-3 * time.Minute),
		EndTimestamp:     clock().Add(30 * time.Second),
		CompactedContent: genai.NewContentFromText("侧边会话压缩摘要", genai.RoleUser),
	}
	if err := svc.AppendEvent(ctx, got.Session, sideCompact); err != nil {
		t.Fatalf("AppendEvent compaction: %v", err)
	}

	// Control/tool-response input after compaction must not inject a stray notice.
	for _, runErr := range r.Run(ctx, "u1", "side-1", &genai.Content{
		Role:  genai.RoleUser,
		Parts: []*genai.Part{{FunctionResponse: &genai.FunctionResponse{ID: "c1", Name: "ask_user", Response: map[string]any{"ok": true}}}},
	}, agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side tool response: %v", runErr)
		}
	}
	toolTexts := contentTexts(rec.contents[3])
	if slices.Contains(toolTexts, SideChatReminderNotice) {
		t.Fatalf("reminder must not be injected on tool/control response: %v", toolTexts)
	}

	// Next real user turn after compaction must receive the post-compaction reminder immediately before user input.
	for _, runErr := range r.Run(ctx, "u1", "side-1", genai.NewContentFromText("压缩后侧边问题 3", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side turn 3: %v", runErr)
		}
	}
	turn3Texts := contentTexts(rec.contents[4])
	remIdx := slices.Index(turn3Texts, SideChatReminderNotice)
	sideInput3Idx := slices.Index(turn3Texts, "压缩后侧边问题 3")
	if remIdx < 0 || remIdx != sideInput3Idx-1 {
		t.Fatalf("expected post-compaction reminder right before turn 3 input, got %v", turn3Texts)
	}

	// Turn 4 after reminder must not inject again.
	for _, runErr := range r.Run(ctx, "u1", "side-1", genai.NewContentFromText("压缩后侧边问题 4", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("side turn 4: %v", runErr)
		}
	}
	turn4Texts := contentTexts(rec.contents[5])
	remCount := 0
	for _, txt := range turn4Texts {
		if txt == SideChatReminderNotice {
			remCount++
		}
	}
	if remCount != 1 {
		t.Fatalf("expected exactly 1 post-compaction reminder, got %d (%v)", remCount, turn4Texts)
	}
}

func TestSideChatPluginEmptyParentUsesReminder(t *testing.T) {
	ctx := context.Background()
	svc := session.InMemoryService()
	rec := &sideChatRecordingModel{}

	ag, err := New(Config{
		Model:       rec,
		Instruction: "stable",
	})
	if err != nil {
		t.Fatalf("agentapp.New: %v", err)
	}
	markPlugin, err := plugin.New(plugin.Config{
		Name:                  "mark_input",
		OnUserMessageCallback: turncontext.MarkInput,
	})
	if err != nil {
		t.Fatalf("markPlugin: %v", err)
	}
	sidePlugin, err := SideChatPlugin(svc)
	if err != nil {
		t.Fatalf("SideChatPlugin: %v", err)
	}
	r, err := runner.New(runner.Config{
		AppName:        "tuka",
		Agent:          ag,
		SessionService: svc,
		PluginConfig:   runner.PluginConfig{Plugins: []*plugin.Plugin{markPlugin, sidePlugin}},
	})
	if err != nil {
		t.Fatalf("runner.New: %v", err)
	}

	if _, err := svc.Create(ctx, &session.CreateRequest{
		AppName:   "tuka",
		UserID:    "u1",
		SessionID: "side-empty",
		State: map[string]any{
			sessioncatalog.SideChatStateKey: map[string]any{
				"parentSessionId":  "main-empty",
				"forkAfterEventId": "",
				"forkTurnCount":    0,
			},
		},
	}); err != nil {
		t.Fatalf("Create: %v", err)
	}

	for _, runErr := range r.Run(ctx, "u1", "side-empty", genai.NewContentFromText("空父会话侧边提问", genai.RoleUser), agent.RunConfig{}) {
		if runErr != nil {
			t.Fatalf("run: %v", runErr)
		}
	}
	texts := contentTexts(rec.contents[0])
	if !slices.Equal(texts, []string{SideChatReminderNotice, "空父会话侧边提问"}) {
		t.Fatalf("unexpected texts for empty-parent side chat: %v", texts)
	}
}
