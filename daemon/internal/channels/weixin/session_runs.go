package weixin

import (
	"context"
	"crypto/sha256"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/arloor/tuka/daemon/internal/sessionrun"
	"github.com/arloor/tuka/daemon/internal/weixinstate"
	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/platform"
	"google.golang.org/adk/v2/session"
	"google.golang.org/genai"
)

var errImageNotPersisted = errors.New("image not persisted")

func (p *Plugin) enqueue(ctx context.Context, acct weixinstate.Account, peer, id, text string, images []inboundImage, file sessionrun.ChannelInput) (sessionrun.ChannelEnqueueResult, error) {
	in := sessionrun.ChannelInput{Account: acct.AccountID, Peer: peer, SourceID: id, Message: text, WorkspaceFile: file.WorkspaceFile, FileDigest: file.FileDigest}
	for _, img := range images {
		if img.part == nil || img.part.FileData == nil {
			return sessionrun.ChannelEnqueueResult{}, errImageNotPersisted
		}
		in.Images = append(in.Images, sessionrun.ChannelImage{File: img.part.FileData, Width: img.width, Height: img.height})
	}
	k := sessionrun.Key{App: p.cfg.AppName, User: acct.OwnerUserID}
	current, e := p.currentSession(ctx, acct)
	if e != nil {
		return sessionrun.ChannelEnqueueResult{}, e
	}
	if current == nil {
		k.Session = platform.NewUUID(ctx)
		state := p.newSessionState(ctx, "", p.defaultModelForUser(ctx, k.User))
		state[sessionStateWeixinEmpty] = true
		if _, e = p.cfg.Sessions.Create(ctx, &session.CreateRequest{AppName: k.App, UserID: k.User, SessionID: k.Session, State: state}); e != nil {
			return sessionrun.ChannelEnqueueResult{}, e
		}
		if e = p.selectSession(ctx, acct, k.Session); e != nil {
			return sessionrun.ChannelEnqueueResult{}, e
		}
	} else {
		k.Session = current.ID()
	}
	return p.cfg.SessionRuns.EnqueueChannel(ctx, k, "weixin", in)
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
	acct, e := p.cfg.State.ActiveAccount(ctx)
	if e != nil || json.Unmarshal(a.Item.Payload, &in) != nil || acct.AccountID != in.Account || a.User != acct.OwnerUserID || acct.ILinkUserID != "" && acct.ILinkUserID != in.Peer {
		return sessionrun.Conflict("forbidden")
	}
	tok, ok, e := p.cfg.State.GetContextToken(ctx, acct.AccountID, in.Peer)
	if e != nil || !ok {
		return sessionrun.Conflict("reply_unavailable")
	}
	if in.WorkspaceFile != "" {
		stored, err := p.cfg.Sessions.Get(ctx, &session.GetRequest{AppName: a.App, UserID: a.User, SessionID: a.Session, NumRecentEvents: 1})
		if err != nil {
			return err
		}
		roots := workspace.SessionRoots(stored.Session.State(), p.runtime().WorkspaceDir)
		if len(roots) == 0 {
			return sessionrun.Conflict("media_missing")
		}
		fs, err := os.OpenRoot(roots[0])
		if err != nil {
			return sessionrun.Conflict("media_missing")
		}
		defer fs.Close()
		f, err := fs.Open(in.WorkspaceFile)
		if err != nil {
			return sessionrun.Conflict("media_missing")
		}
		defer f.Close()
		info, err := f.Stat()
		if err != nil || !info.Mode().IsRegular() || info.Size() > maxCDNDownloadBytes {
			return sessionrun.Conflict("media_missing")
		}
		h := sha256.New()
		if _, err = io.Copy(h, f); err != nil || fmt.Sprintf("%x", h.Sum(nil)) != in.FileDigest {
			return sessionrun.Conflict("media_missing")
		}
	}
	var images []inboundImage
	for _, im := range in.Images {
		images = append(images, inboundImage{part: &genai.Part{FileData: im.File}, width: im.Width, height: im.Height})
	}
	ctx, cancel := context.WithCancel(ctx)
	defer cancel()
	run := &activeRun{sessionID: a.Session, cancel: cancel, account: acct, peerUserID: in.Peer, contextTok: tok}
	if started, _ := p.tryStartRun(a.Session, in.Account, run); !started {
		return sessionrun.Conflict("session_busy")
	}
	defer p.finishRun(a.Session, run)
	stop := p.startTypingKeepalive(ctx, acct, in.Peer, tok, run)
	defer stop()
	answer, e := p.runAgent(ctx, acct, in.Message, images, run)
	if e == sessionrun.Conflict("session_busy") {
		return e
	}
	if errors.Is(e, errQuestionPaused) {
		return nil
	}
	if ctx.Err() != nil {
		return ctx.Err()
	}
	if !p.isAccountActive(ctx, in.Account) {
		return sessionrun.Conflict("delivery_unknown")
	}
	if e != nil {
		answer = userFacingError(e)
	} else if answer == "" {
		answer = "Agent 已完成处理，但没有生成文本回复。"
	}
	send, end := context.WithTimeout(ctx, 45*time.Second)
	defer end()
	if err := p.deliverMarkdownAndImages(send, acct, in.Peer, tok, answer, ""); err != nil {
		return sessionrun.Conflict("delivery_unknown")
	}
	if e != nil {
		// Finish checks committed input in the writer transaction. Unknown errors
		// must still require review even if the error notice was delivered.
		code := string(contracts.CodeOf(e))
		switch {
		case errors.Is(e, context.DeadlineExceeded):
			code = "timeout"
		case code == "unavailable":
			code = "upstream_error"
		case code == "auth_required" || code == "permission_denied":
			code = "forbidden"
		}
		if sessionrun.PrecommitRejection(code) {
			return sessionrun.Conflict(code)
		}
	}
	return e
}
