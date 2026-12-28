// Installed only in the two disposable test trees by harness-parity.py.
package api

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"iter"
	"os"
	"path/filepath"
	"strconv"
	"testing"

	"github.com/arloor/tuka/daemon/internal/agentapp"
	"github.com/arloor/tuka/daemon/internal/hitl"
	"github.com/arloor/tuka/daemon/internal/localdb"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	tukaruntime "github.com/arloor/tuka/daemon/internal/runtime"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/adk/v2/session"
	"google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tuka/compactionbridge/runner"
	"google.golang.org/genai"
)

func openDrillDB(t *testing.T, ctx context.Context, dir string) (tukaruntime.Services, error) {
	t.Helper()
	if dir == "" || dir != os.Getenv("TUKA_DRILL_ROOT") {
		t.Fatal("expected private fixture root")
	}
	marker, err := os.ReadFile(filepath.Join(dir, ".synthetic"))
	if err != nil || string(marker) != "harness-v1" {
		t.Fatal("invalid fixture root")
	}
	path := filepath.Join(dir, "test.db")
	lock, err := localdb.Lock(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { lock.Close() })
	if other, err := localdb.Lock(path); err == nil {
		other.Close()
		t.Fatal("second writer admitted")
	}
	keyPath := os.Getenv("TUKA_DRILL_KEY_FILE")
	create := os.Getenv("TUKA_DRILL_WRITE") == "1"
	if keyPath != "" && create {
		if err := localdb.GenerateKey(keyPath); err != nil {
			t.Fatal(err)
		}
	}
	creds, err := localdb.ReadKeyFile(keyPath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { clear(creds.Key) })
	if err := localdb.Prepare(ctx, path, creds, create, true); err != nil {
		t.Fatal("storage preflight denied")
	}
	return tukaruntime.OpenPersistentServices(ctx, path, creds.Key, true)
}

type durableModel struct {
	tag  string
	step int
}

func (*durableModel) Name() string                     { return "recorded" }
func (*durableModel) Capabilities() model.Capabilities { return model.Capabilities{} }
func (m *durableModel) GenerateContent(_ context.Context, req *model.LLMRequest, _ bool) iter.Seq2[*model.LLMResponse, error] {
	return func(yield func(*model.LLMResponse, error) bool) {
		m.step++
		last := req.Contents[len(req.Contents)-1]
		var c *genai.Content
		switch m.step {
		case 1:
			if last.Parts[0].Text != "input-"+m.tag {
				yield(nil, errors.New("missing user input"))
				return
			}
			c = &genai.Content{Role: genai.RoleModel, Parts: []*genai.Part{{FunctionCall: &genai.FunctionCall{ID: "tool-" + m.tag, Name: "mock_effect", Args: map[string]any{}}, ThoughtSignature: []byte("signature-" + m.tag)}}}
		case 2:
			if fr := last.Parts[0].FunctionResponse; fr == nil || fr.ID != "tool-"+m.tag || fr.Response["receipt"] != m.tag {
				yield(nil, errors.New("missing tool receipt"))
				return
			}
			c = genai.NewContentFromText("answer-"+m.tag, genai.RoleModel)
		default:
			yield(nil, errors.New("unexpected generation"))
			return
		}
		yield(&model.LLMResponse{Content: c, TurnComplete: true}, nil)
	}
}

func recordOnce(path, tag string) error {
	f, err := os.OpenFile(path, os.O_APPEND|os.O_WRONLY|os.O_CREATE, 0600)
	if err != nil {
		return err
	}
	defer f.Close()
	if _, err = f.WriteString(tag); err != nil {
		return err
	}
	return f.Sync()
}

// Each process writes at most one turn. The next process first accounts
// for all prior turns, queues, receipts and blobs before taking any action.
func TestHarnessStorageFacts(t *testing.T) {
	ctx := t.Context()
	dir := os.Getenv("TUKA_DRILL_ROOT")
	write, err := strconv.Atoi(os.Getenv("TUKA_DRILL_WRITE"))
	if err != nil || write < 1 || write > 4 {
		t.Fatal("invalid drill step")
	}
	sv, err := openDrillDB(t, ctx, dir)
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	media, err := localmedia.NewWithReader(ctx, filepath.Join(dir, "media"), sv.DB(), sv.ReadDB())
	if err != nil {
		t.Fatal(err)
	}
	k := sessionrun.Key{App: "drill", User: "owner", Session: "active"}
	queue := sessionrun.Key{App: "drill", User: "owner", Session: "queued"}
	controller := sessionrun.New(sv.DB(), sv.ReadDB(), "boot-"+strconv.Itoa(write))
	effects, delivered := filepath.Join(dir, "effects"), filepath.Join(dir, "outbox")
	snap, err := controller.Snapshot(ctx, queue)
	if err != nil || len(snap.Queue) != write-1 {
		t.Fatal("drill_queue_loss")
	}
	for _, path := range []string{effects, delivered} {
		b, err := os.ReadFile(path)
		if (err != nil && (write != 1 || !os.IsNotExist(err))) || string(b) != "123"[:write-1] {
			t.Fatal("drill_duplicate_effect")
		}
	}
	var count int
	if err := sv.ReadDB().QueryRowContext(ctx, "SELECT COUNT(*) FROM tuka_run_deliveries WHERE app=? AND user=?", k.App, k.User).Scan(&count); err != nil || count != write-1 {
		t.Fatal("drill_delivery_loss")
	}
	if write > 1 {
		got, err := sv.Sessions.Get(ctx, &session.GetRequest{AppName: k.App, UserID: k.User, SessionID: k.Session})
		if err != nil || got.Session.Events().Len() != 4*(write-1) {
			t.Fatal("drill_history_loss")
		}
		events := got.Session.Events()
		ids := map[string]bool{}
		for n := 1; n < write; n++ {
			offset := 4 * (n - 1)
			tag := strconv.Itoa(n)
			input, call, result, done := events.At(offset), events.At(offset+1), events.At(offset+2), events.At(offset+3)
			for _, ev := range []*session.Event{input, call, result, done} {
				if ev.InvocationID != input.InvocationID || ev.InvocationID == "" || ev.ID == "" || ids[ev.ID] || ev.Branch != "" || ev.Partial {
					t.Fatal("drill_event_identity")
				}
				ids[ev.ID] = true
			}
			fc, fr := call.Content.Parts[0].FunctionCall, result.Content.Parts[0].FunctionResponse
			if input.Content.Parts[0].Text != "input-"+tag || string(call.Content.Parts[0].ThoughtSignature) != "signature-"+tag ||
				fc == nil || fc.ID != "tool-"+tag || fr == nil || fr.ID != fc.ID || fr.Response["receipt"] != tag || done.Content.Parts[0].Text != "answer-"+tag {
				t.Fatal("drill_content_loss")
			}
			var in sessionrun.ChannelInput
			item := snap.Queue[n-1]
			if item.Origin != "feishu" || json.Unmarshal(item.Payload, &in) != nil || in.SourceID != "source-"+tag || in.Account != "account" || in.Chat != "room" || len(in.Images) != 1 {
				t.Fatal("drill_wrong_destination")
			}
			data, _, e := media.ReadBytes(ctx, in.Images[0].File.FileURI)
			if e != nil || !bytes.Equal(data, []byte("blob-"+tag)) || in.Images[0].File.FileURI != localmedia.URI(fmt.Sprintf("%x", sha256.Sum256(data))) {
				t.Fatal("drill_media_loss")
			}
			receipt, err := controller.EnqueueChannel(ctx, queue, "feishu", in)
			if err != nil || !receipt.Deduplicated || receipt.SessionID != queue.Session {
				t.Fatal("drill_queue_replayed")
			}
			var dest, state, ref string
			err = sv.ReadDB().QueryRowContext(ctx, "SELECT destination,state,receipt FROM tuka_run_deliveries WHERE app=? AND user=? AND run=? AND part=0", k.App, k.User, input.InvocationID).Scan(&dest, &state, &ref)
			if err != nil || state != "sent" || dest != "local-sink" || ref != "receipt-"+tag {
				t.Fatal("drill_delivery_loss")
			}
			if err := controller.Delivery(ctx, sessionrun.Attempt{Key: k, ID: input.InvocationID}, dest, 0, ""); err == nil {
				t.Fatal("drill_duplicate_delivery")
			}
		}
	}
	if write == 4 {
		return
	}
	tag := strconv.Itoa(write)
	m := &durableModel{tag: tag}
	effect, err := functiontool.New(functiontool.Config{Name: "mock_effect", Description: "fixture"}, func(agent.Context, struct{}) (map[string]any, error) {
		return map[string]any{"receipt": tag}, recordOnce(effects, tag)
	})
	if err != nil {
		t.Fatal(err)
	}
	a, err := agentapp.New(agentapp.Config{Model: m, Tools: []tool.Tool{effect}})
	if err != nil {
		t.Fatal(err)
	}
	r, err := runner.New(runner.Config{AppName: k.App, Agent: a, SessionService: sv.Sessions, AutoCreateSession: true})
	if err != nil {
		t.Fatal(err)
	}
	var inv string
	for e, err := range r.Run(ctx, k.User, k.Session, genai.NewContentFromText("input-"+tag, genai.RoleUser), agent.RunConfig{MaxLLMCalls: 2}) {
		if err != nil {
			t.Fatal(err)
		}
		inv = e.InvocationID
	}
	if inv == "" || m.step != 2 {
		t.Fatal("missing complete turn")
	}
	blob, err := media.Save(ctx, []byte("blob-"+tag), "application/octet-stream", "fixture.bin")
	if err != nil {
		t.Fatal(err)
	}
	in := sessionrun.ChannelInput{Message: "pending-" + tag, SourceID: "source-" + tag, Account: "account", Peer: "peer", Chat: "room", Images: []sessionrun.ChannelImage{{File: &genai.FileData{FileURI: blob.URI, MIMEType: blob.MIMEType}}}}
	if r, err := controller.EnqueueChannel(ctx, queue, "feishu", in); err != nil || r.Deduplicated || r.QueueDepth != write {
		t.Fatal("missing queued record")
	}
	attempt := sessionrun.Attempt{Key: k, ID: inv}
	if err := controller.Delivery(ctx, attempt, "local-sink", 0, ""); err != nil {
		t.Fatal(err)
	}
	if err := recordOnce(delivered, tag); err != nil {
		t.Fatal(err)
	}
	if err := controller.Delivery(ctx, attempt, "local-sink", 0, "receipt-"+tag); err != nil {
		t.Fatal(err)
	}
}

// These paths are only installed in the throwaway package by the drill.
// The parent has stopped both services and taken a full directory copy.
func TestHarnessStorageFault(t *testing.T) {
	root := os.Getenv("TUKA_DRILL_ROOT")
	marker, err := os.ReadFile(filepath.Join(root, ".synthetic"))
	if root == "" || err != nil || string(marker) != "harness-v1" {
		t.Fatal("invalid fixture root")
	}
	db := filepath.Join(root, "test.db")
	lock, err := localdb.Lock(db)
	if err != nil {
		t.Fatal(err)
	}
	defer lock.Close()
	key := os.Getenv("TUKA_DRILL_KEY_FILE")
	mode := os.Getenv("TUKA_DRILL_FAULT")
	if mode != "destination" && os.Getenv("TUKA_DRILL_ENCRYPT") == "yes" {
		if err := localdb.GenerateKey(key); err != nil {
			t.Fatal(err)
		}
	}
	creds, err := localdb.ReadKeyFile(key)
	if err != nil {
		t.Fatal(err)
	}
	defer clear(creds.Key)
	if mode == "destination" {
		conn, err := localdb.Open(t.Context(), localdb.Options{Path: db, Key: creds.Key, Existing: true})
		if err != nil {
			t.Fatal(err)
		}
		defer conn.Close()
		res, err := conn.Exec("UPDATE tuka_run_deliveries SET destination='different-recipient'")
		if err != nil {
			t.Fatal(err)
		}
		if n, err := res.RowsAffected(); err != nil || n != 3 {
			t.Fatal("no destination changed")
		}
		return
	}
	err = localdb.Convert(t.Context(), db, creds, os.Getenv("TUKA_DRILL_ENCRYPT") == "yes")
	if err == nil || (mode != "disk" && mode != "corrupt") {
		t.Fatal("unexpected migration result")
	}
	if _, err = os.Stat(filepath.Join(root, "fault.injected")); err != nil {
		t.Fatal("failure before injection")
	}
}

// The user event and model call are durable on both sides of Create. Only
// the committed question may be found, and neither side has a confirmation.
func TestHarnessQuestionCommit(t *testing.T) {
	ctx := t.Context()
	root := os.Getenv("TUKA_DRILL_ROOT")
	sv, err := openDrillDB(t, ctx, root)
	if err != nil {
		t.Fatal(err)
	}
	defer sv.Close()
	var asks, confirmations, receipts int
	err = sv.DB().QueryRowContext(ctx, `SELECT
	 count(*) FILTER(WHERE json_extract(item.value,'$.functionCall.name')='ask_user'),
	 count(*) FILTER(WHERE json_extract(item.value,'$.functionCall.name')='adk_request_confirmation'),
	 count(*) FILTER(WHERE json_extract(item.value,'$.functionResponse') IS NOT NULL)
	 FROM events e, json_each(e.content,'$.parts') item WHERE e.app_name='fixture' AND e.user_id='local'`).Scan(&asks, &confirmations, &receipts)
	if err != nil || asks != 1 || confirmations != 0 || receipts != 0 {
		t.Fatalf("wrong persisted prefix %d/%d/%d: %v", asks, confirmations, receipts, err)
	}
	if _, err := os.Stat(filepath.Join(root, "effect.count")); !os.IsNotExist(err) {
		t.Fatal("unexpected effect")
	}
	var n int
	var id, sid string
	err = sv.DB().QueryRowContext(ctx, `SELECT count(*),coalesce(max(id),''),coalesce(max(sid),'') FROM tuka_hitl_questions WHERE app='fixture' AND user='local'`).Scan(&n, &id, &sid)
	if err != nil {
		t.Fatal(err)
	}
	if os.Getenv("TUKA_DRILL_VERIFY") == "before" {
		if n != 0 {
			t.Fatal("uncommitted question survived")
		}
		return
	}
	if n != 1 {
		t.Fatal("committed question lost")
	}
	b := hitl.NewBroker()
	b.Store = hitl.NewStore(sv.DB(), sv.ReadDB(), "fixture", sv.Sessions)
	r, err := b.Store.Lookup(ctx, "local", sid, id)
	if err != nil {
		t.Fatal(err)
	}
	if r.Phase == hitl.Collecting {
		s, err := NewServer(Config{AppName: "fixture", Sessions: sv.Sessions, InternalAPIKey: testInternalAPIKey, Questions: b, WorkspaceDir: root})
		if err != nil {
			t.Fatal(err)
		}
		if again, err := s.continueQuestion(ctx, r); err != nil || again {
			t.Fatal("an incomplete checkpoint cannot resume", err)
		}
		r, err = b.Store.Lookup(ctx, "local", sid, id)
		if err != nil {
			t.Fatal(err)
		}
	}
	if r.Phase != hitl.NeedsReview || r.Ready || r.Resolution.Status != "" {
		t.Fatal("question was not preserved for review")
	}
}
