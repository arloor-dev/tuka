package api

import (
	"context"
	"database/sql"
	"errors"
	"path/filepath"
	"strings"
	"testing"

	"github.com/arloor/tuka/daemon/internal/hitl"
	rt "github.com/arloor/tuka/daemon/internal/runtime"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func TestQuestionRecoveryIncompleteBatchAndHistoryMutations(t *testing.T) {
	ctx := t.Context()
	sv, err := rt.NewPersistentServices(ctx, filepath.Join(t.TempDir(), "lifecycle.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	b := hitl.NewBroker()
	b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "app", sv.Sessions)
	s, err := NewServer(Config{AppName: "app", Sessions: sv.Sessions, Questions: b, InternalAPIKey: testInternalAPIKey})
	if err != nil {
		t.Fatal(err)
	}
	created, err := sv.Sessions.Create(ctx, &session.CreateRequest{AppName: "app", UserID: "owner", SessionID: "s"})
	if err != nil {
		t.Fatal(err)
	}
	sess := created.Session
	e := session.NewEvent(ctx, "turn")
	e.Author = "user"
	e.Content = genai.NewContentFromText("work", genai.RoleUser)
	if err = sv.Sessions.AppendEvent(ctx, sess, e); err != nil {
		t.Fatal(err)
	}
	ask := session.NewEvent(ctx, "turn")
	ask.Author = "agent"
	ask.Content = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "q", Name: "ask_user"}}, {FunctionCall: &genai.FunctionCall{ID: "op", Name: "outbound_job"}}}}
	if err = sv.Sessions.AppendEvent(ctx, sess, ask); err != nil {
		t.Fatal(err)
	}
	origin := hitl.Origin{Channel: "feishu", Account: "a", Peer: "sender", Chat: "chat", Thread: "thread"}
	q := hitl.PendingQuestion{UserID: "owner", SessionID: "s", CallID: "q", InvocationID: "turn", Questions: []hitl.QuestionItem{{ID: "q1", Question: "Which?"}}}
	r, err := b.Store.Create(ctx, q, origin, ask.ID, true)
	if err != nil {
		t.Fatal(err)
	}
	if _, err = b.Store.Create(ctx, q, origin, ask.ID, true); !errors.Is(err, hitl.ErrAlreadyPending) {
		t.Fatal("two open questions", err)
	}
	if _, err = b.Store.Lookup(ctx, "other", "s", r.RequestID); !errors.Is(err, sql.ErrNoRows) {
		t.Fatal("cross-owner question visible")
	}
	wrong := origin
	wrong.Thread = "other"
	if _, _, err = b.AnswerMessage(ctx, "owner", "s", "choice", "feishu:a", "msg", wrong); !errors.Is(err, hitl.ErrInvalidAnswer) {
		t.Fatal("cross-thread answer accepted")
	}
	if _, _, err = b.AnswerMessage(ctx, "owner", "s", "跳过", "feishu:a", "msg", origin); err != nil {
		t.Fatal(err)
	}
	r, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID)
	if err != nil || r.Resolution.Status != hitl.StatusDismissed {
		t.Fatal("lost dismissal", err)
	}
	if ok, e := b.Store.SeenMessage(ctx, "feishu:a", "msg"); !ok || e != nil {
		t.Fatal("missing transport receipt")
	}
	if _, err = s.continueQuestion(ctx, r); err != nil {
		t.Fatal(err)
	}
	r, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID)
	if err != nil || r.Phase != hitl.NeedsReview || !strings.Contains(r.Reason, "outbound_job") {
		t.Fatal("incomplete batch not flagged", r.Phase, r.Reason, err)
	}
	if _, err = rt.ForkSession(ctx, sv.Sessions, "app", "owner", "s", "child", "side", "fixture"); err != nil {
		t.Fatal(err)
	}
	if rows, e := b.Store.Records(ctx, "owner", "child"); e != nil || len(rows) != 0 {
		t.Fatal("fork inherited parent question")
	}
	manual := session.NewEvent(ctx, "new")
	manual.Author = "user"
	manual.Content = genai.NewContentFromText("verified, continue", genai.RoleUser)
	if err = sv.Sessions.AppendEvent(ctx, sess, manual); err != nil {
		t.Fatal(err)
	}
	r, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID)
	if r.Phase != hitl.Closed || err != nil {
		t.Fatal("stale review banner", r.Phase, err)
	}
	rollback := sv.Sessions.(interface {
		Rollback(context.Context, string, string, string, string, string) error
	})
	if err = rollback.Rollback(ctx, "app", "owner", "s", e.ID, "fixture"); err != nil {
		t.Fatal(err)
	}
	if _, err = b.Store.Lookup(ctx, "owner", "s", r.RequestID); !errors.Is(err, sql.ErrNoRows) {
		t.Fatal("rolled back receipt survived", err)
	}
	if seen, e := b.Store.SeenMessage(ctx, "feishu:a", "msg"); seen || e != nil {
		t.Fatal("orphan message receipt")
	}
}
