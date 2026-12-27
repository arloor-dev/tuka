package feishu

import (
	"context"
	"encoding/json"
	"fmt"
	"time"

	"github.com/arloor/tuka/daemon/internal/channels"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	channeltypes "github.com/larksuite/oapi-sdk-go/v3/channel/types"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

func (p *Plugin) enqueue(ctx context.Context, scope conversationScope, m *channeltypes.NormalizedMessage, text string, keys []string) error {
	c := p.cfg.SessionRuns
	k := sessionrun.Key{App: p.cfg.AppName, User: scope.userID}
	if seen, e := c.Seen(ctx, k, "feishu", p.cfg.AppID, m.MessageID); e != nil || seen {
		return e
	}
	in := sessionrun.ChannelInput{Account: p.cfg.AppID, Peer: m.UserID, Chat: m.ChatID, ChatType: m.ChatType, Thread: scope.threadID, SourceID: m.MessageID, Message: text}
	if len(keys) > 0 {
		parts, failed := p.downloadImages(ctx, m.MessageID, keys)
		if len(failed) > 0 || len(parts) != len(keys) {
			return p.sendNotice(ctx, m, "图片下载失败，未发送本条消息。")
		}
		for _, part := range parts {
			if part.FileData == nil {
				return fmt.Errorf("media not persisted")
			}
			in.Images = append(in.Images, sessionrun.ChannelImage{File: part.FileData})
		}
	}
	res, err := p.enqueueSelected(ctx, scope, k, in)
	if err != nil {
		return err
	}
	if notice := channels.EnqueueNotice(res); notice != "" {
		return p.sendNotice(ctx, m, notice)
	}
	return nil
}

func (p *Plugin) enqueueSelected(ctx context.Context, scope conversationScope, k sessionrun.Key, in sessionrun.ChannelInput) (sessionrun.ChannelEnqueueResult, error) {
	p.selectionMu.Lock()
	defer p.selectionMu.Unlock()
	current, e := p.currentSession(ctx, scope)
	if e != nil {
		return sessionrun.ChannelEnqueueResult{}, e
	}
	if current == nil {
		k.Session = platform.NewUUID(ctx)
		state := p.newSessionState(ctx, scope.kind, "", p.defaultModelForScope(ctx, scope))
		state[sessionStateFeishuEmpty] = true
		if _, e = p.cfg.Sessions.Create(ctx, &session.CreateRequest{AppName: k.App, UserID: k.User, SessionID: k.Session, State: state}); e != nil {
			return sessionrun.ChannelEnqueueResult{}, e
		}
		if e = p.selectSession(ctx, scope, k.Session); e != nil {
			return sessionrun.ChannelEnqueueResult{}, e
		}
	} else {
		k.Session = current.ID()
	}
	return p.cfg.SessionRuns.EnqueueChannel(ctx, k, "feishu", in)
}
func (p *Plugin) ExecuteQueued(ctx context.Context, a sessionrun.Attempt) error {
	if p.slots != nil {
		select {
		case p.slots <- struct{}{}:
			defer func() { <-p.slots }()
		default:
			return sessionrun.Conflict("session_busy")
		}
	}
	var in sessionrun.ChannelInput
	if json.Unmarshal(a.Item.Payload, &in) != nil || p.cfg.AppID != in.Account {
		return sessionrun.Conflict("forbidden")
	}
	m := &channeltypes.NormalizedMessage{MessageID: in.SourceID, ChatID: in.Chat, ChatType: in.ChatType, UserID: in.Peer, RawEvent: cardActionThreadContext{threadID: in.Thread}}
	scope := p.resolveScope(ctx, m)
	if scope.userID != a.User || p.cfg.StrictAccess && !p.allowed(scope, m.ChatID) {
		return sessionrun.Conflict("forbidden")
	}
	var parts []*genai.Part
	for _, img := range in.Images {
		parts = append(parts, &genai.Part{FileData: img.File})
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	run := &activeRun{owner: a.User, cancel: cancel, sessionID: a.Session, message: m}
	if !p.tryStartRun(a.Session, run) {
		return sessionrun.Conflict("session_busy")
	}
	defer p.finishRun(a.Session, run)
	first, next := responseCardTargets(m)
	if in.Thread != "" {
		next = first
	}
	start := p.trackedCards(ctx)
	card, e := start(ctx, first)
	if e != nil {
		return e
	}
	responses := &responseCardSet{current: card, start: func(ctx context.Context) (responseStream, error) { return start(ctx, next) }}
	e = p.runAgent(ctx, scope, m, in.Message, parts, responses)
	finish, stop := context.WithTimeout(context.WithoutCancel(ctx), 30*time.Second)
	defer stop()
	if e != nil {
		_ = responses.Append(finish, userFacingError(e))
	}
	if err := responses.Close(finish); err != nil && e == nil {
		return sessionrun.Conflict("delivery_unknown")
	}
	return e
}

// A CardKit creation receipt is not proof that the response was delivered.
// Keep the part uncertain until Close has flushed the final update.
type deliveryCard struct {
	responseStream
	controller *sessionrun.Controller
	attempt    sessionrun.Attempt
	part       int
	failed     bool
}

func (s *deliveryCard) Append(ctx context.Context, text string) error {
	e := s.responseStream.Append(ctx, text)
	s.failed = s.failed || e != nil
	return e
}
func (s *deliveryCard) Close(ctx context.Context) error {
	if err := s.responseStream.Close(ctx); err != nil || s.failed {
		return sessionrun.Conflict("delivery_unknown")
	}
	return s.controller.Delivery(ctx, s.attempt, "feishu", s.part, "closed")
}
func (p *Plugin) trackedCards(ctx context.Context) func(context.Context, cardMessageTarget) (responseStream, error) {
	a, ok := sessionrun.Current(ctx)
	c := p.cfg.SessionRuns
	if !ok || c == nil {
		return p.startResponseCard
	}
	part := 0
	return func(ctx context.Context, t cardMessageTarget) (responseStream, error) {
		part++
		if e := c.Delivery(ctx, a, "feishu", part, ""); e != nil {
			return nil, e
		}
		stream, e := p.startResponseCard(ctx, t)
		if e != nil {
			return nil, sessionrun.Conflict("delivery_unknown")
		}
		return &deliveryCard{responseStream: stream, controller: c, attempt: a, part: part}, nil
	}
}
