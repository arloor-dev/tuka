package usermemory

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"reflect"
	"runtime"
	"strings"
	"sync"
	"testing"
	"time"

	tukeruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessioncatalog"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/agent/llmagent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/plugin"
	"google.golang.org/adk/v2/runner"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

const coffeeNote = "---\nname: 咖啡偏好\nsummary: 喜欢不加糖的咖啡\ncategory: preference\nscope: global\n---\n\n用户喝咖啡不加糖。\n"

// This model returns proposals derived from actual supplied event IDs, and can
// block the network step to exercise concurrent corrections and cancellation.
type extractionModel struct {
	mu       sync.Mutex
	requests []*model.LLMRequest
	fail     bool
	entered  chan struct{}
	release  chan struct{}
}

func (*extractionModel) Name() string { return "memory-fixture" }
func (m *extractionModel) GenerateContent(ctx context.Context, req *model.LLMRequest, stream bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.mu.Lock()
		m.requests = append(m.requests, req)
		fail := m.fail
		m.mu.Unlock()
		if stream {
			yield(nil, errors.New("extraction must be non-streaming"))
			return
		}
		if m.entered != nil {
			m.entered <- struct{}{}
			select {
			case <-m.release:
			case <-ctx.Done():
				yield(nil, ctx.Err())
				return
			}
		}
		if fail {
			yield(nil, errors.New("fixture failure"))
			return
		}
		var input struct {
			Events   []extractionEvent `json:"events"`
			Existing []File            `json:"existing"`
		}
		if err := json.Unmarshal([]byte(plainText(req.Contents[0])), &input); err != nil {
			yield(nil, err)
			return
		}
		var sources []Source
		for _, e := range input.Events {
			if e.Role == "user" {
				sources = append(sources, e.Source)
			}
		}
		revision := ""
		for _, f := range input.Existing {
			if f.Path == "notes/coffee.md" {
				revision = f.Revision
			}
		}
		out, _ := json.Marshal(map[string]any{"changes": []proposal{{Path: "notes/coffee.md", Content: coffeeNote, Expected: revision, Sources: sources}}})
		yield(&model.LLMResponse{Content: genai.NewContentFromText(string(out), genai.RoleModel)}, nil)
	}
}

func newFixture(t *testing.T, m model.LLM) (*Service, *tukeruntime.Services) {
	t.Helper()
	dir := t.TempDir()
	services, err := tukeruntime.NewPersistentServices(context.Background(), filepath.Join(dir, "sessions.db"))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = services.Close() })
	s, err := New(Config{Directory: filepath.Join(dir, "memory"), AppName: "tuke", AgentName: "assistant", Sessions: services.Sessions, Model: m})
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = s.Close() })
	return s, &services
}

func TestFilesPersistenceIsolationAndRecovery(t *testing.T) {
	ctx := context.Background()
	s, _ := newFixture(t, &extractionModel{})
	n, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := New(s.cfg); err == nil {
		t.Fatal("second process obtained directory ownership")
	}
	if _, err := s.Write(ctx, "alice", n.Path, coffeeNote, "wrong", nil); !errors.Is(err, ErrConflict) {
		t.Fatalf("stale write: %v", err)
	}
	if _, err := s.Read(ctx, "bob", n.Path, 0, 0); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("cross-user read: %v", err)
	}
	for _, p := range []string{"../notes/coffee.md", "/etc/passwd", "notes/../MEMORY.md", ".state/state.json", "notes/a/b.md", "notes\\a.md", "notes/.hidden.md"} {
		if _, err := s.Read(ctx, "alice", p, 0, 0); !errors.Is(err, ErrPath) {
			t.Errorf("read %q: %v", p, err)
		}
		if _, err := s.Write(ctx, "alice", p, coffeeNote, "", nil); !errors.Is(err, ErrPath) {
			t.Errorf("write %q: %v", p, err)
		}
	}
	if _, err := s.Write(ctx, "alice", "MEMORY.md", coffeeNote, "", nil); !errors.Is(err, ErrPath) {
		t.Fatal(err)
	}
	if _, err := s.List(ctx, "feishu:private:x"); !errors.Is(err, ErrIdentity) {
		t.Fatal(err)
	}
	if _, err := s.Write(ctx, "alice", "notes/large.md", coffeeNote+strings.Repeat("a", MaxFileBytes), "", nil); !errors.Is(err, ErrLimit) {
		t.Fatal(err)
	}
	if _, err := s.Write(ctx, "alice", "notes/project.md", strings.Replace(coffeeNote, "category: preference", "category: project", 1), "", nil); !errors.Is(err, ErrInvalid) {
		t.Fatal(err)
	}
	matches, err := s.Search(ctx, "alice", "请给我推荐咖啡")
	if err != nil || len(matches) != 1 || matches[0].Revision != n.Revision {
		t.Fatalf("Chinese recall: %+v %v", matches, err)
	}
	snapshot, err := s.Snapshot(ctx, "alice")
	if err != nil || !strings.Contains(snapshot, "不加糖") || len(snapshot) > SnapshotBytes {
		t.Fatalf("snapshot: %s %v", snapshot, err)
	}
	// Simulate process death after journaling, before changing the note/index.
	u, _ := s.user("alice")
	updated := n
	updated.Body = "改喝茶。"
	updated.Revision = "recovered-revision"
	content := updated.markdown()
	state := u.cloneState()
	state.Generation++
	data, _ := json.Marshal(transaction{State: state, Files: map[string]*string{n.Path: &content}})
	if err := atomicWrite(u.root, ".state/transaction.json", data); err != nil {
		t.Fatal(err)
	}
	enabled := s.enabledAt
	cfg := s.cfg
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
	s, err = New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	if !s.enabledAt.Equal(enabled) {
		t.Fatal("activation time changed after restart")
	}
	file, err := s.Read(ctx, "alice", n.Path, 0, 0)
	if err != nil || file.Revision != updated.Revision || !strings.Contains(file.Content, "改喝茶") {
		t.Fatalf("recover: %+v %v", file, err)
	}
	if err := s.Delete(ctx, "alice", n.Path, file.Revision); err != nil {
		t.Fatal(err)
	}
	if _, err := s.Read(ctx, "alice", n.Path, 0, 0); !errors.Is(err, os.ErrNotExist) {
		t.Fatal(err)
	}
	u, _ = s.user("alice")
	if u.state.Deleted[n.Path].IsZero() {
		t.Fatal("no durable tombstone")
	}
}

func TestSymlinksAndConcurrentRevisions(t *testing.T) {
	s, _ := newFixture(t, &extractionModel{})
	ctx := context.Background()
	n, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
	if err != nil {
		t.Fatal(err)
	}
	u, _ := s.user("alice")
	if err := u.root.Symlink("coffee.md", "notes/link.md"); err != nil {
		if runtime.GOOS == "windows" {
			t.Logf("skipping symlink sub-check on Windows without symlink privilege: %v", err)
		} else {
			t.Fatal(err)
		}
	} else {
		if _, err := s.Read(ctx, "alice", "notes/link.md", 0, 0); !errors.Is(err, ErrPath) {
			t.Fatalf("symlink read: %v", err)
		}
		if _, err := s.Write(ctx, "alice", "notes/link.md", coffeeNote, "", nil); !errors.Is(err, ErrPath) {
			t.Fatal(err)
		}
		if err := u.root.Remove("notes/link.md"); err != nil {
			t.Fatal(err)
		}
	}
	var wg sync.WaitGroup
	errorsCh := make(chan error, 20)
	for range 20 {
		wg.Add(1)
		go func() {
			defer wg.Done()
			_, err := s.Write(ctx, "alice", n.Path, coffeeNote, n.Revision, nil)
			errorsCh <- err
		}()
	}
	wg.Wait()
	close(errorsCh)
	success, conflicts := 0, 0
	for err := range errorsCh {
		if err == nil {
			success++
		} else if errors.Is(err, ErrConflict) {
			conflicts++
		} else {
			t.Fatal(err)
		}
	}
	if success != 1 || conflicts != 19 {
		t.Fatalf("success=%d conflicts=%d", success, conflicts)
	}
}

type chatModel struct {
	requests []*model.LLMRequest
	call     string
	args     map[string]any
}

func (*chatModel) Name() string { return "chat-fixture" }
func (m *chatModel) GenerateContent(_ context.Context, r *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	m.requests = append(m.requests, r)
	return func(yield func(*model.LLMResponse, error) bool) {
		if len(m.requests)%2 == 1 {
			name := m.call
			if name == "" {
				name = "memory_list"
			}
			args := m.args
			if args == nil {
				args = map[string]any{}
			}
			yield(&model.LLMResponse{Content: &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: fmt.Sprintf("call-%d", len(m.requests)), Name: name, Args: args}}}}}, nil)
		} else {
			yield(&model.LLMResponse{Content: genai.NewContentFromText("好的", genai.RoleModel), TurnComplete: true}, nil)
		}
	}
}

func memoryRunner(t *testing.T, s *Service, chat *chatModel) *runner.Runner {
	t.Helper()
	tools, err := s.Tools()
	if err != nil {
		t.Fatal(err)
	}
	a, err := llmagent.New(llmagent.Config{Name: "assistant", Model: chat, Instruction: "Stable system." + Instruction, Tools: tools})
	if err != nil {
		t.Fatal(err)
	}
	p, err := s.Plugin()
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: "tuke", Agent: a, SessionService: s.cfg.Sessions, MemoryService: s, AutoCreateSession: true, PluginConfig: runner.PluginConfig{Plugins: []*plugin.Plugin{p}}})
	if err != nil {
		t.Fatal(err)
	}
	return r
}

func TestMemoryMutationToolsThroughRunner(t *testing.T) {
	for _, streaming := range []agent.StreamingMode{agent.StreamingModeNone, agent.StreamingModeSSE} {
		t.Run(string(streaming), func(t *testing.T) {
			ctx := context.Background()
			s, _ := newFixture(t, &extractionModel{})
			chat := &chatModel{call: "memory_write", args: map[string]any{"path": "notes/coffee.md", "content": coffeeNote, "expected_revision": ""}}
			r := memoryRunner(t, s, chat)
			for event, err := range r.Run(ctx, "alice", "write", genai.NewContentFromText("记住我的咖啡偏好", genai.RoleUser), agent.RunConfig{StreamingMode: streaming}) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Content != nil {
					for _, p := range event.Content.Parts {
						if p.FunctionResponse != nil && p.FunctionResponse.Response["error"] != nil {
							t.Fatalf("write tool failed: %v", p.FunctionResponse.Response["error"])
						}
					}
				}
			}
			notes, err := s.List(ctx, "alice")
			if err != nil || len(notes) != 1 {
				t.Fatalf("write tool did not persist note: %+v %v", notes, err)
			}
			if len(notes[0].Sources) != 1 || notes[0].Sources[0].SessionID != "write" || notes[0].Sources[0].EventID == "" {
				t.Fatalf("missing persisted source: %+v", notes[0].Sources)
			}
			chat.call = "memory_delete"
			chat.args = map[string]any{"path": "notes/coffee.md", "expected_revision": notes[0].Revision}
			for event, err := range r.Run(ctx, "alice", "delete", genai.NewContentFromText("忘记我的咖啡偏好", genai.RoleUser), agent.RunConfig{StreamingMode: streaming}) {
				if err != nil {
					t.Fatal(err)
				}
				if event.Content != nil {
					for _, p := range event.Content.Parts {
						if p.FunctionResponse != nil && p.FunctionResponse.Response["error"] != nil {
							t.Fatalf("delete tool failed: %v", p.FunctionResponse.Response["error"])
						}
					}
				}
			}
			notes, err = s.List(ctx, "alice")
			if err != nil || len(notes) != 0 {
				t.Fatalf("delete tool did not remove note: %+v %v", notes, err)
			}
		})
	}
}

func TestRunnerSnapshotCachingAndReadOnlyIdentities(t *testing.T) {
	ctx := context.Background()
	s, services := newFixture(t, &extractionModel{})
	if _, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	chat := &chatModel{}
	r := memoryRunner(t, s, chat)
	for _, sessionID := range []string{"web", "feishu-bound"} {
		for _, err := range r.Run(ctx, "alice", sessionID, genai.NewContentFromText("今天怎么安排", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		response, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "alice", SessionID: sessionID})
		if err != nil {
			t.Fatal(err)
		}
		count := 0
		var userTime time.Time
		for e := range response.Session.Events().All() {
			if IsSnapshot(e) {
				count++
				if e.Author != "assistant" || !strings.Contains(plainText(e.Content), "不加糖") {
					t.Fatalf("snapshot event %+v", e)
				}
			}
			if e.Author == "user" {
				userTime = e.Timestamp
			}
		}
		if count != 1 {
			t.Fatalf("snapshots=%d", count)
		}
		// A later metadata snapshot must preserve the last real event activity.
		before, _ := response.Session.State().Get(sessioncatalog.ActivityTimeStateKey)
		e := session.NewEvent(ctx, "metadata-memory-test")
		e.Author = "assistant"
		e.Timestamp = userTime.Add(time.Hour)
		e.Content = genai.NewContentFromText("hidden", genai.RoleUser)
		if err := services.Sessions.AppendEvent(ctx, response.Session, e); err != nil {
			t.Fatal(err)
		}
		after, _ := response.Session.State().Get(sessioncatalog.ActivityTimeStateKey)
		if !reflect.DeepEqual(before, after) {
			t.Fatalf("snapshot advanced activity: %v -> %v", before, after)
		}
	}
	for i := 0; i < len(chat.requests); i += 2 {
		first, second := chat.requests[i], chat.requests[i+1]
		if !reflect.DeepEqual(first.Config.SystemInstruction, second.Config.SystemInstruction) || !reflect.DeepEqual(first.Config.Tools, second.Config.Tools) {
			t.Fatal("unstable system or tools within invocation")
		}
		if strings.Contains(plainText(first.Config.SystemInstruction), "不加糖") {
			t.Fatal("dynamic memory entered system prefix")
		}
		var a, b []string
		for _, c := range first.Contents {
			if strings.Contains(plainText(c), "Tuke memory snapshot") {
				a = append(a, plainText(c))
			}
		}
		for _, c := range second.Contents {
			if strings.Contains(plainText(c), "Tuke memory snapshot") {
				b = append(b, plainText(c))
			}
		}
		if len(a) != 1 || !reflect.DeepEqual(a, b) {
			t.Fatalf("snapshot changed in tool loop: %v %v", a, b)
		}
	}
	// Unbound Feishu must not get a snapshot or a learning queue.
	for _, err := range r.Run(ctx, "feishu:private:someone", "unbound", genai.NewContentFromText("hello", genai.RoleUser), agent.RunConfig{}) {
		if err == nil {
			continue
		} /* memory_list legitimately refuses this identity */
	}
	if _, ok := s.users["feishu:private:someone"]; ok {
		t.Fatal("unbound identity created memory")
	}
	// Scheduled sessions can read the shared notes but tools cannot write them.
	_, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "alice", SessionID: "scheduled", State: map[string]any{"source": "schedule"}})
	if err != nil {
		t.Fatal(err)
	}
	writer := &chatModel{call: "memory_write", args: map[string]any{"path": "notes/scheduled.md", "content": coffeeNote, "expected_revision": ""}}
	r = memoryRunner(t, s, writer)
	readOnlyError := false
	for event, err := range r.Run(ctx, "alice", "scheduled", genai.NewContentFromText("remember", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
		if event.Content != nil {
			for _, p := range event.Content.Parts {
				if p.FunctionResponse != nil {
					if message, ok := p.FunctionResponse.Response["error"].(string); ok {
						if !strings.Contains(message, ErrReadOnly.Error()) {
							t.Fatalf("unexpected schedule tool error: %s", message)
						}
						readOnlyError = true
					}
				}
			}
		}
	}
	if !readOnlyError {
		t.Fatal("scheduled tool did not report read-only policy")
	}
	if _, err := s.Read(ctx, "alice", "notes/scheduled.md", 0, 0); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("scheduled write: %v", err)
	}
	u, _ := s.user("alice")
	for _, j := range u.state.Jobs {
		if j.SessionID == "scheduled" {
			t.Fatal("scheduled learning job")
		}
	}
}

func TestSnapshotOncePerSessionAndAfterCompaction(t *testing.T) {
	ctx := context.Background()
	s, services := newFixture(t, &extractionModel{})
	if _, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	chat := &chatModel{}
	r := memoryRunner(t, s, chat)
	turn := func(message string) []string {
		t.Helper()
		for _, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText(message, genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		response, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "alice", SessionID: "chat"})
		if err != nil {
			t.Fatal(err)
		}
		var snapshots []string
		for e := range response.Session.Events().All() {
			if IsSnapshot(e) {
				snapshots = append(snapshots, plainText(e.Content))
			}
		}
		return snapshots
	}
	if got := turn("第一轮"); len(got) != 1 || !strings.Contains(got[0], "不加糖") {
		t.Fatalf("first turn snapshots: %q", got)
	}
	tea := strings.NewReplacer("咖啡偏好", "茶偏好", "咖啡", "茶").Replace(coffeeNote)
	if _, err := s.Write(ctx, "alice", "notes/tea.md", tea, "", nil); err != nil {
		t.Fatal(err)
	}
	if got := turn("第二轮"); len(got) != 1 || strings.Contains(got[0], "notes/tea.md") {
		t.Fatalf("memory change re-injected a snapshot: %q", got)
	}
	last := chat.requests[len(chat.requests)-1]
	injected := 0
	for _, c := range last.Contents {
		if strings.Contains(plainText(c), "Tuke memory snapshot") {
			injected++
		}
	}
	if injected != 1 {
		t.Fatalf("second turn request carries %d snapshots", injected)
	}

	response, err := services.Sessions.Get(ctx, &session.GetRequest{AppName: "tuke", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	var start, end time.Time
	for e := range response.Session.Events().All() {
		if start.IsZero() {
			start = e.Timestamp
		}
		end = e.Timestamp
	}
	compacted := session.NewEvent(ctx, "compaction")
	compacted.Author = "user"
	compacted.Actions.Compaction = &session.EventCompaction{StartTimestamp: start, EndTimestamp: end, CompactedContent: genai.NewContentFromText("summary", genai.RoleModel)}
	if err := services.Sessions.AppendEvent(ctx, response.Session, compacted); err != nil {
		t.Fatal(err)
	}
	if got := turn("第三轮"); len(got) != 2 || !strings.Contains(got[1], "notes/tea.md") {
		t.Fatalf("compaction did not reload memory: %q", got)
	}
}

func TestAutomaticLearningRetryAndNoBackfill(t *testing.T) {
	ctx := context.Background()
	model := &extractionModel{fail: true}
	s, services := newFixture(t, model)
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	old := session.NewEvent(ctx, "historical")
	old.Author = "user"
	old.Timestamp = s.enabledAt.Add(-time.Hour)
	old.Content = genai.NewContentFromText("OLD PRIVATE DATA", genai.RoleUser)
	if err := services.Sessions.AppendEvent(ctx, created.Session, old); err != nil {
		t.Fatal(err)
	}
	r := memoryRunner(t, s, &chatModel{})
	for _, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText("我喝咖啡不加糖", genai.RoleUser), agent.RunConfig{}) {
		if err != nil {
			t.Fatal(err)
		}
	}
	u, _ := s.user("alice")
	if len(u.state.Jobs) != 1 {
		t.Fatalf("jobs=%d", len(u.state.Jobs))
	}
	s.process(ctx, u)
	for _, j := range u.state.Jobs {
		if j.Attempts != 1 || j.NextAttempt.IsZero() {
			t.Fatalf("retry=%+v", j)
		}
	}
	model.mu.Lock()
	model.fail = false
	model.mu.Unlock()
	for id, j := range u.state.Jobs {
		j.NextAttempt = time.Time{}
		u.state.Jobs[id] = j
	}
	if err := u.save(); err != nil {
		t.Fatal(err)
	}
	cfg := s.cfg
	enabled := s.enabledAt
	_ = s.Close()
	s, err = New(cfg)
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = s.Close() }()
	u, _ = s.user("alice")
	s.process(ctx, u)
	if len(u.state.Jobs) != 0 {
		t.Fatalf("jobs were not acknowledged: %+v", u.state.Jobs)
	}
	notes, err := s.List(ctx, "alice")
	if err != nil || len(notes) != 1 || len(notes[0].Sources) != 1 {
		t.Fatalf("learned=%+v %v", notes, err)
	}
	revision := notes[0].Revision
	s.process(ctx, u)
	notes, _ = s.List(ctx, "alice")
	if notes[0].Revision != revision {
		t.Fatal("retry repeated completed write")
	}
	if !enabled.Equal(s.enabledAt) {
		t.Fatal("activation reset")
	}
	for _, req := range model.requests {
		if strings.Contains(plainText(req.Contents[0]), "OLD PRIVATE DATA") {
			t.Fatal("backfilled history")
		}
	}
	if err := s.DeleteSession(ctx, "alice", "chat"); err != nil {
		t.Fatal(err)
	}
	if _, exists := u.state.SessionLastActivity["chat"]; exists {
		t.Fatal("deleted chat activity remains")
	}
	notes, _ = s.List(ctx, "alice")
	if len(notes) != 1 {
		t.Fatal("deleting chat removed learned note")
	}
}

func TestExtractionCannotOverwriteCorrectionOrDeletedChat(t *testing.T) {
	for _, action := range []string{"correct", "forget", "delete-chat", "rollback"} {
		t.Run(action, func(t *testing.T) {
			ctx := context.Background()
			m := &extractionModel{entered: make(chan struct{}, 1), release: make(chan struct{})}
			s, _ := newFixture(t, m)
			n, err := s.Write(ctx, "alice", "notes/coffee.md", coffeeNote, "", nil)
			if err != nil {
				t.Fatal(err)
			}
			r := memoryRunner(t, s, &chatModel{})
			for _, err := range r.Run(ctx, "alice", "chat", genai.NewContentFromText("我喝咖啡不加糖", genai.RoleUser), agent.RunConfig{}) {
				if err != nil {
					t.Fatal(err)
				}
			}
			u, _ := s.user("alice")
			done := make(chan struct{})
			go func() { defer close(done); s.process(ctx, u) }()
			select {
			case <-m.entered:
			case <-time.After(5 * time.Second):
				t.Fatal("model not called")
			}
			switch action {
			case "correct":
				_, err = s.Write(ctx, "alice", n.Path, strings.ReplaceAll(coffeeNote, "不加糖", "加糖"), n.Revision, nil)
			case "forget":
				err = s.Delete(ctx, "alice", n.Path, n.Revision)
			case "rollback":
				err = s.CancelSessionLearning(ctx, "alice", "chat")
			case "delete-chat":
				err = s.DeleteSession(ctx, "alice", "chat")
			}
			if err != nil {
				t.Fatal(err)
			}
			close(m.release)
			<-done
			file, err := s.Read(ctx, "alice", n.Path, 0, 0)
			if action == "forget" {
				if !errors.Is(err, os.ErrNotExist) {
					t.Fatalf("forgotten note restored: %v", err)
				}
			} else if err != nil || (action == "correct" && strings.Contains(file.Content, "不加糖")) || ((action == "delete-chat" || action == "rollback") && file.Revision != n.Revision) {
				t.Fatalf("stale proposal applied: %+v %v", file, err)
			}
			if action == "delete-chat" && len(u.state.Jobs) != 0 {
				t.Fatal("deleted chat jobs remain")
			}
			if action != "delete-chat" {
				for id, j := range u.state.Jobs {
					j.NextAttempt = time.Time{}
					u.state.Jobs[id] = j
				}
				s.process(ctx, u)
				if len(u.state.Jobs) != 0 {
					t.Fatal("old user evidence should be skipped after explicit correction")
				}
			}
		})
	}
}

func TestProposalSourcesAndLimits(t *testing.T) {
	now := time.Now()
	source := Source{SessionID: "s", EventID: "e"}
	state := userState{Deleted: map[string]time.Time{}, DeletedSessions: map[string]bool{}}
	change := proposal{Path: "notes/coffee.md", Content: coffeeNote, Sources: []Source{source}}
	if _, err := validateProposals(nil, []proposal{change}, map[Source]time.Time{}, state); !errors.Is(err, ErrConflict) {
		t.Fatalf("invented citation accepted: %v", err)
	}
	state.Deleted[change.Path] = now
	if _, err := validateProposals(nil, []proposal{change}, map[Source]time.Time{source: now.Add(-time.Second)}, state); !errors.Is(err, ErrConflict) {
		t.Fatal(err)
	}
	if _, err := validateProposals(nil, []proposal{change}, map[Source]time.Time{source: now.Add(time.Second)}, state); err != nil {
		t.Fatalf("new statement after forgetting rejected: %v", err)
	}
}

func TestFileQuotaSnapshotBudgetAndScopedTopics(t *testing.T) {
	s, _ := newFixture(t, &extractionModel{})
	ctx := context.Background()
	u, _ := s.user("alice")
	// Populate a full library without making 200 model calls. Note writes are
	// fixture setup; quota enforcement is exercised through the public service.
	for i := range MaxFiles {
		n, err := parseNote(fmt.Sprintf("notes/topic-%03d.md", i), coffeeNote)
		if err != nil {
			t.Fatal(err)
		}
		n.Revision = fmt.Sprint(i)
		n.Body = strings.Repeat("长期核心偏好。", 150)
		if err := u.root.WriteFile(n.Path, []byte(n.markdown()), 0o600); err != nil {
			t.Fatal(err)
		}
	}
	if _, err := s.Write(ctx, "alice", "notes/extra.md", coffeeNote, "", nil); !errors.Is(err, ErrLimit) {
		t.Fatalf("quota: %v", err)
	}
	snapshot, err := s.Snapshot(ctx, "alice")
	if err != nil || len(snapshot) > SnapshotBytes {
		t.Fatalf("snapshot budget: %d %v", len(snapshot), err)
	}
	matches, err := s.Search(ctx, "alice", "咖啡")
	if err != nil || len(matches) > 10 {
		t.Fatalf("search limit: %d %v", len(matches), err)
	}
	data, _ := json.Marshal(matches)
	if len(data) > SearchBytes {
		t.Fatalf("search bytes: %d", len(data))
	}
	project := strings.ReplaceAll(strings.ReplaceAll(coffeeNote, "category: preference", "category: project"), "scope: global", "scope: tuke")
	project = strings.ReplaceAll(project, "咖啡", "项目数据库")
	if _, err := s.Write(ctx, "bob", "notes/project.md", project, "", nil); err != nil {
		t.Fatal(err)
	}
	snapshot, err = s.Snapshot(ctx, "bob")
	if err != nil || strings.Contains(snapshot, "Core preferences") || strings.Contains(snapshot, "用户喝项目数据库不加糖。") {
		t.Fatalf("project promoted to global: %s %v", snapshot, err)
	}
	if !strings.Contains(snapshot, "[project; tuke]") || !strings.Contains(snapshot, "项目数据库") {
		t.Fatalf("project scope missing: %s %v", snapshot, err)
	}
	unicodeNote := strings.Replace(coffeeNote, "用户喝咖啡不加糖。", strings.Repeat("Ⱥ", 1000)+"尾部证据", 1)
	if _, err := s.Write(ctx, "charlie", "notes/unicode.md", unicodeNote, "", nil); err != nil {
		t.Fatal(err)
	}
	matches, err = s.Search(ctx, "charlie", "尾部证据")
	if err != nil || len(matches) != 1 || !strings.Contains(matches[0].Snippet, "尾部证据") {
		t.Fatalf("Unicode search snippet: %+v %v", matches, err)
	}
}

func TestWorkerDebounceAndGlobalConcurrency(t *testing.T) {
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	m := &extractionModel{entered: make(chan struct{}, 8), release: make(chan struct{})}
	s, _ := newFixture(t, m)
	r := memoryRunner(t, s, &chatModel{})
	for _, id := range []string{"busy", "recent", "idle-a", "idle-b", "waiting"} {
		for _, err := range r.Run(ctx, id, "chat", genai.NewContentFromText("咖啡不加糖", genai.RoleUser), agent.RunConfig{}) {
			if err != nil {
				t.Fatal(err)
			}
		}
		u, _ := s.user(id)
		if id != "recent" {
			u.state.SessionLastActivity["chat"] = time.Now().Add(-2 * time.Minute)
		}
		if id == "busy" {
			u.active["running"] = "chat"
		}
	}
	s.Start(ctx)
	for range 2 {
		select {
		case <-m.entered:
		case <-time.After(8 * time.Second):
			t.Fatal("idle users not processed")
		}
	}
	// Another poll happens while both calls are blocked. A third model call
	// must not begin, even with another eligible user queued.
	select {
	case <-m.entered:
		t.Fatal("more than two extraction calls running")
	case <-time.After(5500 * time.Millisecond):
	}
	for _, id := range []string{"busy", "recent"} {
		u, _ := s.user(id)
		u.mu.Lock()
		working := u.working
		pending := len(u.state.Jobs)
		u.mu.Unlock()
		if working || pending != 1 {
			t.Fatalf("debounce ignored for %s", id)
		}
	}
	close(m.release)
	select {
	case <-m.entered:
	case <-time.After(8 * time.Second):
		t.Fatal("queued user never scheduled")
	}
	cancel()
	if err := s.Close(); err != nil {
		t.Fatal(err)
	}
}

func TestRetryDoesNotReorderNewerEvidence(t *testing.T) {
	for _, blocker := range []string{"backoff", "unready"} {
		t.Run(blocker, func(t *testing.T) {
			m := &extractionModel{}
			s, _ := newFixture(t, m)
			u, source := queueEvidence(t, s, "other", "other", "我喝咖啡不加糖")
			now := time.Now().UTC()
			u.state.SessionLastActivity["other"] = now.Add(-2 * time.Minute)
			u.state.SessionLastActivity["blocked"] = now.Add(-2 * time.Minute)
			old := job{InvocationID: "old", SessionID: "blocked", CreatedAt: now.Add(-time.Minute)}
			if blocker == "backoff" {
				old.Ready, old.Attempts, old.NextAttempt = true, 1, now.Add(time.Hour)
			}
			newer := job{InvocationID: "new", SessionID: "blocked", CreatedAt: now, Ready: true}
			u.state.Jobs["old"], u.state.Jobs["new"] = old, newer
			if !s.processDue(t.Context(), u, s.IdleAfter()) || !u.state.Completed["other"] || len(m.requests) != 1 {
				t.Fatal("blocked job prevented extracting the unrelated session")
			}
			if events := promptFromRequest(t, m.requests[0]).Events; len(events) != 1 || events[0].Source != source {
				t.Fatalf("unexpected evidence: %+v", events)
			}
			if len(u.state.Jobs) != 2 || u.state.Jobs["old"] != old || u.state.Jobs["new"] != newer {
				t.Fatalf("jobs in blocked session changed: %+v", u.state.Jobs)
			}
		})
	}
}

func TestExtractionFiltersUntrustedEventKinds(t *testing.T) {
	ctx := context.Background()
	m := &extractionModel{}
	s, services := newFixture(t, m)
	created, err := services.Sessions.Create(ctx, &session.CreateRequest{AppName: "tuke", UserID: "alice", SessionID: "chat"})
	if err != nil {
		t.Fatal(err)
	}
	for _, kind := range []string{"user", "assistant", "thinking", "signature", "tool", "metadata", "snapshot", "compaction"} {
		e := session.NewEvent(ctx, "batch")
		e.Author = "assistant"
		e.Content = genai.NewContentFromText("CANARY_"+kind, genai.RoleModel)
		switch kind {
		case "user":
			e.Author = "user"
			e.Content.Role = genai.RoleUser
		case "thinking":
			e.Content.Parts[0].Thought = true
		case "signature":
			e.Content.Parts[0].ThoughtSignature = []byte("opaque")
		case "tool":
			e.Content.Role = genai.RoleUser
			e.Content.Parts[0] = &genai.Part{FunctionResponse: &genai.FunctionResponse{Name: "tool", Response: map[string]any{"text": "CANARY_tool"}}}
		case "metadata":
			e.InvocationID = "metadata-any"
		case "snapshot":
			e.CustomMetadata = map[string]any{snapshotKey: "batch"}
		case "compaction":
			e.Actions.Compaction = &session.EventCompaction{}
		}
		if err := services.Sessions.AppendEvent(ctx, created.Session, e); err != nil {
			t.Fatal(err)
		}
	}
	state := userState{UserID: "alice", Deleted: map[string]time.Time{}, DeletedSessions: map[string]bool{}}
	_, evidence, err := s.extract(ctx, state, nil, []job{{SessionID: "chat", InvocationID: "batch"}})
	sources := evidence.sourceTimes
	if err != nil {
		t.Fatal(err)
	}
	if len(sources) != 1 {
		t.Fatalf("evidence should only include the user event: %+v", sources)
	}
	data := plainText(m.requests[0].Contents[0])
	if !strings.Contains(data, "CANARY_user") || !strings.Contains(data, "CANARY_assistant") {
		t.Fatalf("missing valid context: %s", data)
	}
	for _, kind := range []string{"thinking", "signature", "tool", "metadata", "snapshot", "compaction"} {
		if strings.Contains(data, "CANARY_"+kind) {
			t.Fatalf("included %s", kind)
		}
	}
}
