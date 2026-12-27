package sessionrun

import (
	"encoding/json"
	"path/filepath"
	"slices"
	"strings"
	"testing"
)

func TestSessionRunPrecommitOutcomes(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	for _, code := range strings.Fields("model_switch_context_exceeded forbidden origin_unavailable media_missing reply_unavailable invalid_argument unsupported_capability model_unavailable no_models_configured model_locked project_locked rate_limited upstream_error timeout channel_failed delivery_unknown schedule_failed") {
		t.Run(code, func(t *testing.T) {
			k := Key{"app", "user", code}
			in := input(code)
			if code == "schedule_failed" {
				in.Origin = "schedule"
			}
			_, e := c.Submit(ctx, k, in)
			must(t, e)
			a, e := c.Claim(ctx, k, "message")
			must(t, e)
			must(t, c.Start(ctx, a))
			must(t, c.Finish(ctx, a, "error", code))
			s, e := c.Snapshot(ctx, k)
			must(t, e)
			if s.Active != nil || s.LastError == nil || s.LastError.Code != code {
				t.Fatal(s)
			}
			switch code {
			case "schedule_failed":
				r, e := c.Lookup(ctx, k, in.Namespace, in.ID)
				must(t, e)
				if r.State != "failed" || s.Gate != "ready" || s.Pause != "" || len(s.Queue) != 0 {
					t.Fatal(s, r)
				}
			case "channel_failed", "delivery_unknown":
				if s.Gate != "needs_review" || s.Pause != "needs_review" || len(s.Queue) != 1 || s.Queue[0].State != "needs_review" {
					t.Fatal(s)
				}
			default:
				if s.Gate != "ready" || s.Pause != "error" || len(s.Queue) != 1 || s.Queue[0].State != "blocked" || s.Queue[0].Error != code {
					t.Fatal(s)
				}
			}
		})
	}
}

func TestSessionRunItemActions(t *testing.T) {
	s := Snapshot{Gate: "ready", Queue: []Item{
		{State: "queued", Origin: "client", Authority: "local", Payload: json.RawMessage(`{"message":"go"}`)},
		{State: "queued", Origin: "feishu"},
		{State: "editing", Origin: "client", Authority: "local"},
		{State: "queued", Origin: "client", Authority: "remote:b"},
		{State: "blocked", Error: "lease_expired", Origin: "client", Authority: "remote:a"},
		{State: "blocked", Error: "model_switch_context_exceeded", Origin: "client", Authority: "local"},
		{State: "blocked", Error: "timeout", Origin: "weixin"},
		{State: "needs_review"}, {State: "converting"},
	}}
	s.SetItemActions("local", true)
	for i, want := range []string{"remove edit send_now", "remove send_now", "save_edit abort_edit", "remove", "remove", "remove retry_previous_model edit", "remove retry_blocked", "resolve_review", ""} {
		if !slices.Equal(s.Queue[i].Allowed, strings.Fields(want)) {
			t.Fatalf("item %d: %v", i, s.Queue[i].Allowed)
		}
	}
	s.SetItemActions("remote:b", true)
	for i, want := range []string{"remove send_now", "remove send_now", "", "remove edit", "remove take_over", "remove", "remove retry_blocked", "resolve_review", ""} {
		if !slices.Equal(s.Queue[i].Allowed, strings.Fields(want)) {
			t.Fatalf("remote item %d: %v", i, s.Queue[i].Allowed)
		}
	}
	s.Priority = "assigned"
	s.SetItemActions("local", true)
	if slices.Contains(s.Queue[0].Allowed, "send_now") {
		t.Fatal("second priority")
	}
	s.Active = &Attempt{CanSteer: true}
	if s.Active.CanSteerFrom("remote:b") || !s.Active.CanSteerFrom("local") {
		t.Fatal("legacy authority")
	}
	for _, raw := range []string{`{"message":"go","mode":"plan"}`, `{"message":"go","images":[{}]}`, `{"message":"go","files":[{}]}`, `{"message":" /plan x"}`, `{"message":"/approve"}`, `{"message":"/keep x"}`, `{}`} {
		s.Queue[0].Payload = json.RawMessage(raw)
		s.SetItemActions("local", true)
		if slices.Contains(s.Queue[0].Allowed, "convert_to_steer") {
			t.Fatal(raw)
		}
	}
	s.Question = "q"
	s.Queue[0].Payload = json.RawMessage(`{"message":"ok"}`)
	s.SetItemActions("local", true)
	if slices.Contains(s.Queue[0].Allowed, "convert_to_steer") {
		t.Fatal("pending question")
	}
}

func TestSessionRunChannelRouteAndRecovery(t *testing.T) {
	ctx := t.Context()
	c := openController(t, filepath.Join(t.TempDir(), "wal"))
	in := ChannelInput{Account: "bot", Peer: "peer", Chat: "group", Thread: "one", SourceID: "first", Message: "first"}
	other := in
	other.Thread = "two"
	other.SourceID = "foreign"
	other.Message = "private"
	if result, e := c.StopChannel(ctx, key, "feishu", in); e != nil || result != StopResultNone {
		t.Fatal(result, e)
	}
	r, e := c.EnqueueChannel(ctx, key, "feishu", in)
	must(t, e)
	if r.QueueDepth != 1 || r.Deduplicated || r.Running || r.Paused || r.SessionID != key.Session {
		t.Fatal(r)
	}
	r, e = c.EnqueueChannel(ctx, Key{key.App, key.User, "new"}, "feishu", in)
	must(t, e)
	if !r.Deduplicated || r.SessionID != key.Session {
		t.Fatal(r)
	}
	a, e := c.Claim(ctx, key, "message")
	must(t, e)
	must(t, c.Start(ctx, a))
	in.SourceID = "second"
	r, e = c.EnqueueChannel(ctx, key, "feishu", in)
	must(t, e)
	if !r.Running || r.QueueDepth != 1 {
		t.Fatal(r)
	}
	if got, e := c.StopChannel(ctx, key, "feishu", other); e != nil || got != StopResultOtherOrigin {
		t.Fatal(got, e)
	}
	if got, e := c.StopChannel(ctx, key, "feishu", in); e != nil || got != StopResultStopped {
		t.Fatal(got, e)
	}
	must(t, c.Finish(ctx, a, "cancelled", ""))
	in.SourceID = "third"
	r, e = c.EnqueueChannel(ctx, key, "feishu", in)
	must(t, e)
	if !r.Paused || r.PauseReason != "stopped" || r.QueueDepth != 2 {
		t.Fatal(r)
	}
	if ok, reason, e := c.ResumeChannel(ctx, key, "feishu", other); ok || reason != "other_origin" || e != nil {
		t.Fatal(reason, e)
	}
	if ok, reason, e := c.ResumeChannel(ctx, key, "feishu", in); !ok || e != nil {
		t.Fatal(reason, e)
	}
	a, e = c.Claim(ctx, key, "message")
	must(t, e)
	must(t, c.Start(ctx, a))
	must(t, c.Finish(ctx, a, "error", "channel_failed"))
	if ok, reason, e := c.ResumeChannel(ctx, key, "feishu", in); ok || reason != "needs_review" || e != nil {
		t.Fatal(reason, e)
	}
	r, e = c.EnqueueChannel(ctx, key, "feishu", other)
	must(t, e)
	if !r.Paused || r.Gate != "needs_review" {
		t.Fatal(r)
	}
	summary, e := c.ChannelQueueSummary(ctx, key, "feishu", in)
	must(t, e)
	if len(summary.Queue) != 2 || strings.Contains(string(summary.Queue[0].Payload), "group") {
		t.Fatal(summary)
	}
	if n, e := c.ClearChannelQueue(ctx, key, "weixin", in); n != 0 || e != nil {
		t.Fatal(n, e)
	}
	for len(c.Changes) > 0 {
		<-c.Changes
	}
	<-c.Wake
	if n, e := c.ClearChannelQueue(ctx, key, "feishu", in); n != 2 || e != nil {
		t.Fatal(n, e)
	}
	if len(c.Changes) != 1 || <-c.Changes != key || len(c.Wake) != 1 {
		t.Fatal("missing invalidation")
	}
	s, e := c.Snapshot(ctx, key)
	must(t, e)
	if s.Gate != "ready" || s.Pause == "" || len(s.Queue) != 1 || s.Queue[0].Authority != other.route("feishu") {
		t.Fatal(s)
	}
	if ok, reason, e := c.ResumeChannel(ctx, key, "feishu", other); !ok || e != nil {
		t.Fatal(reason, e)
	}
	a, e = c.Claim(ctx, key, "message")
	must(t, e)
	must(t, c.Start(ctx, a))
	must(t, c.Finish(ctx, a, "error", "invalid_argument"))
	if ok, reason, e := c.ResumeChannel(ctx, key, "feishu", other); ok || reason != "blocked" || e != nil {
		t.Fatal(reason, e)
	}
	if n, e := c.ClearChannelQueue(ctx, key, "feishu", other); n != 1 || e != nil {
		t.Fatal(n, e)
	}
	s, e = c.Snapshot(ctx, key)
	must(t, e)
	if s.Pause != "" || s.Gate != "ready" || len(s.Queue) != 0 {
		t.Fatal(s)
	}
}
