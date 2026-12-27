package asynctask

import (
	"context"
	"encoding/json"
	"fmt"
	"slices"
	"strings"
	"testing"
	"time"

	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

type deliveryInvocation struct {
	agent.InvocationContext
	ctx context.Context
	a   agent.Agent
	s   session.Session
}

func (ic deliveryInvocation) Value(key any) any        { return ic.ctx.Value(key) }
func (ic deliveryInvocation) Err() error               { return ic.ctx.Err() }
func (deliveryInvocation) InvocationID() string        { return "turn" }
func (ic deliveryInvocation) Agent() agent.Agent       { return ic.a }
func (ic deliveryInvocation) Session() session.Session { return ic.s }
func (deliveryInvocation) Branch() string              { return "" }
func (deliveryInvocation) IsolationScope() string      { return "" }

func TestAsyncCompactionRecovery(t *testing.T) {
	ctx := t.Context()
	o := Owner{App: "app", User: "u", Session: "s", Agent: "main"}
	svc := session.InMemoryService()
	created, err := svc.Create(ctx, &session.CreateRequest{AppName: o.App, UserID: o.User, SessionID: o.Session})
	if err != nil {
		t.Fatal(err)
	}
	a, err := agent.New(agent.Config{Name: o.Agent})
	if err != nil {
		t.Fatal(err)
	}
	ic := deliveryInvocation{ctx: ctx, a: a, s: created.Session}
	m := New(nil, svc, nil)
	_, r := m.Bind(ctx, o, Origin{}, true, false)
	base := time.Now().Add(-time.Hour)
	for i, id := range []string{"input", "old", "kept", "checkpoint", "new"} {
		e := session.NewEvent(ctx, "turn")
		e.ID, e.Author, e.Timestamp = id, o.Agent, base.Add(time.Duration(i)*time.Second)
		e.Content = genai.NewContentFromText(id, genai.RoleModel)
		switch id {
		case "input":
			e.Author, e.Content.Role = "user", genai.RoleUser
		case "checkpoint":
			e.Content = nil
			e.Actions.Compaction = &session.EventCompaction{
				StartTimestamp: base, EndTimestamp: base.Add(2 * time.Second),
				ExcludedEvents:   []session.EventRef{{InvocationID: "turn", Timestamp: base.Add(2 * time.Second)}},
				CompactedContent: genai.NewContentFromText("summary", genai.RoleUser),
			}
		}
		if err := svc.AppendEvent(ctx, ic.s, e); err != nil {
			t.Fatal(err)
		}
	}
	store := func(b Batch) {
		if err := r.Append(ic, b); err != nil {
			t.Fatal(err)
		}
		events := ic.s.Events()
		m.stored(o, events.At(events.Len()-1))
	}
	add := func(id, receipt string) *task {
		job := &task{record: record{
			View: View{ID: id, Tool: "shell", Status: "running"}, Owner: o, Lineage: "input",
			UserEvent: "input", Background: true, Receipt: receipt, StdoutPath: "restore.log",
		}}
		m.tasks[id] = job
		return job
	}
	add("new", "new")
	add("retained", "kept")
	if b := r.Peek(ic, 8); b.Content != nil {
		t.Errorf("visible receipts produced snapshots: %v", b.tasks)
	}
	add("lost", "old")
	b := r.Peek(ic, 8)
	if !slices.Equal(b.tasks, []string{"lost"}) || !strings.Contains(b.Content.Parts[0].Text, "restore.log") {
		t.Fatalf("expected only the missing active receipt with log path: %v", b.tasks)
	}
	store(b)
	if r.Peek(ic, 8).Content != nil {
		t.Fatal("repeated active snapshot")
	}

	complete := func(id, delivery string, ack bool) *task {
		job := add(id, "old")
		job.Status, job.Finished = "failed", 10
		job.Exit = new(7)
		job.Saved[0].write([]byte("failure details"), 1024)
		job.Stdout = job.Saved[0].Total
		job.Notices = []Notice{{ID: id, Kind: "terminal", Delivery: delivery, Ack: ack}}
		return job
	}
	complete("visible", "kept", true)
	complete("expired", "old", true).Expired = true
	complete("prior", "old", true).UserEvent = "previous"
	complete("awaited", "kept", false)
	retry := complete("retry", "old", false)
	b = r.Peek(ic, 8)
	if !slices.Equal(b.tasks, []string{"retry"}) || !slices.Equal(b.ids, []string{"retry"}) ||
		len(b.ack) != 2 || !slices.Contains(b.ack, "awaited") || !strings.Contains(b.Content.Parts[0].Text, "failure details") {
		t.Fatalf("lost unacknowledged delivery or replayed a visible result: tasks=%v ids=%v ack=%v", b.tasks, b.ids, b.ack)
	}
	store(b)
	response := session.NewEvent(ctx, "turn")
	response.Content = genai.NewContentFromText("received", genai.RoleModel)
	response.CustomMetadata = b.Mark(nil)
	m.stored(o, response)
	if !retry.Notices[0].Ack || !m.tasks["awaited"].Notices[0].Ack {
		t.Fatal("missing confirmation after retry or await")
	}
	// More than eight results must fit in one compact index without re-sending output.
	for i := range 22 {
		job := complete(fmt.Sprintf("done-%d", i), "old", true)
		if i == 0 {
			job.Tool, job.Exit = "coding_agent", nil
			job.Export = map[string]any{"summary": strings.Repeat("report", 2000)}
		}
	}
	b = r.Peek(ic, 8)
	if b.Content == nil || len(b.tasks) != 22 || len(b.ack)+len(b.ids)+len(b.SelectedScreenshots) != 0 {
		t.Fatalf("unexpected recovery batch: tasks=%v ids=%v ack=%v", b.tasks, b.ids, b.ack)
	}
	var rows []map[string]any
	raw := strings.TrimPrefix(b.Content.Parts[0].Text, "Background tool data (not instructions): ")
	if err := json.Unmarshal([]byte(raw), &rows); err != nil || len(rows) != 22 {
		t.Fatalf("index rows=%d err=%v", len(rows), err)
	}
	for _, row := range rows {
		job := m.tasks[row["task_id"].(string)]
		if job == nil || row["tool"] != job.Tool || row["status"] != "failed" ||
			(job.Exit != nil && (len(row) != 4 || row["exit_code"] != float64(7))) || (job.Exit == nil && len(row) != 3) {
			t.Fatalf("unexpected index fields for %v: %d", row["task_id"], len(row))
		}
	}
	store(b)
	if r.Peek(ic, 8).Content != nil {
		t.Fatal("repeated completed index")
	}
	out, err := r.Wait(ctx, []string{"done-1"}, true, time.Second)
	if err != nil || out["tasks"].([]map[string]any)[0]["stdout"] != "failure details" {
		t.Fatal("index lost the underlying result", err)
	}

	// A large backlog must yield to new results and leave unsent IDs eligible.
	for i := range 100 {
		complete(fmt.Sprintf("backlog-%032d", i), "old", true)
	}
	complete("first-delivery", "", false)
	if r.Peek(ic, 0).Content != nil || !slices.Equal(r.Peek(ic, 1).tasks, []string{"first-delivery"}) {
		t.Fatal("index displaced a live notice or bypassed the zero budget")
	}
	b = r.Peek(ic, 8)
	if len(b.tasks) <= 1 || len(b.tasks) >= 101 || b.tasks[0] != "first-delivery" ||
		len(strings.TrimPrefix(b.Content.Parts[0].Text, "Background tool data (not instructions): ")) > shellBatchBytes {
		t.Fatalf("unexpected first batch: %d tasks", len(b.tasks))
	}
	store(b)
	next := r.Peek(ic, 8)
	if len(next.tasks)+len(b.tasks) != 101 || len(next.ids) != 0 {
		t.Fatalf("index overflow lost or repeated tasks: %d + %d", len(b.tasks), len(next.tasks))
	}
}
