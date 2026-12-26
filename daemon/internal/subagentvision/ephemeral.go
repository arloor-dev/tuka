package subagentvision

import (
	"bytes"
	"context"
	"crypto/sha256"
	"fmt"
	"sync"
	"time"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/tools"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	"google.golang.org/genai"
)

const (
	maxBatchBytes   = 6 << 20
	maxPendingBytes = 64 << 20
	maxInvocations  = 64
	imageTTL        = 15 * time.Minute
)

type scope struct{ user, agent, session, invocation string }
type modelKey struct{ user, agent, session, model string }
type batch struct {
	images   []PreparedImage
	receipts []tools.ImageReceipt
}
type entry struct {
	calls      map[string]batch
	bytes      int
	expires    *time.Timer
	stopCancel func() bool
	// Only retain a text marker, never the request or its conversation history.
	marker *genai.Part
	model  modelKey
}

// ImageBroker is scoped to one provider. A worker's tool and model RPCs both
// run on the host, with the worker session and invocation (not the parent's).
type ImageBroker struct {
	RunDirs   []string
	mu        sync.Mutex
	pending   map[scope]*entry
	disabled  map[modelKey]time.Time
	ModelName func(agent.Context, string) string
	Fits      func(agent.Context, *model.LLMRequest) bool
}

func NewImageBroker() *ImageBroker {
	return &ImageBroker{pending: make(map[scope]*entry), disabled: make(map[modelKey]time.Time)}
}

func scopeOf(ctx agent.Context) scope {
	return scope{ctx.UserID(), ctx.AgentName(), ctx.SessionID(), ctx.InvocationID()}
}

func (b *ImageBroker) modelKey(ctx agent.Context, name string) modelKey {
	if b.ModelName != nil {
		name = b.ModelName(ctx, name)
	}
	return modelKey{ctx.UserID(), ctx.AgentName(), ctx.SessionID(), name}
}

func imageError(code tools.ErrorCode, detail string) error {
	return &tools.ToolError{Code: code, Operation: "inspect_image", Detail: detail}
}

func (b *ImageBroker) Enqueue(ctx agent.Context, sources []tools.ImageSourceData, question string) ([]tools.ImageReceipt, error) {
	k, id := scopeOf(ctx), ctx.FunctionCallID()
	if k.user == "" || k.session == "" || k.agent == "" || k.invocation == "" || id == "" {
		return nil, imageError(tools.ErrorUnavailable, "missing image call identity")
	}
	mk := b.modelKey(ctx, "")
	b.mu.Lock()
	_, disabled := b.disabled[mk]
	b.mu.Unlock()
	if disabled {
		return nil, imageError(tools.ErrorUnsupportedMedia, "current model cannot view images")
	}
	var next batch
	for i, src := range sources {
		if ctx.Err() != nil {
			return nil, imageError(tools.ErrorCancelled, "image loading cancelled")
		}
		img, err := prepareBytes(src.Source, src.Data, PrepareOptions{Label: src.Label})
		if err == nil && len(img.Data) > maxBatchBytes/2 {
			img, err = prepareBytes(src.Source, src.Data, PrepareOptions{Label: src.Label, MaxDim: 1024})
		}
		if err != nil {
			return nil, imageError(tools.ErrorUnsupportedMedia, fmt.Sprintf("image %d: invalid image or over 32 megapixels; try cropping it", i+1))
		}
		img.explicit = true
		img.focus = fmt.Sprintf("source=%q label=%q", src.Source, src.Label)
		if question != "" {
			img.focus += fmt.Sprintf(" focus=%q", question)
		}
		next.images = append(next.images, img)
		next.receipts = append(next.receipts, tools.ImageReceipt{
			Index: i + 1, Source: src.Source, Label: src.Label, MIMEType: src.MIMEType,
			Width: img.OrigWidth, Height: img.OrigHeight, SentWidth: img.SentWidth, SentHeight: img.SentHeight,
			FirstFrameOnly: src.MIMEType == "image/gif",
		})
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	if ctx.Err() != nil {
		return nil, imageError(tools.ErrorCancelled, "image loading cancelled")
	}
	e := b.pending[k]
	if e == nil {
		e = &entry{calls: make(map[string]batch)}
	}
	if prev, ok := e.calls[id]; ok {
		return prev.receipts, nil
	}
	// Validate the complete batch before publishing anything, including when
	// parallel calls race for the last slot. Share identical encoded buffers.
	unique := make(map[[32]byte][]byte)
	for _, call := range e.calls {
		for _, img := range call.images {
			unique[sha256.Sum256(img.Data)] = img.Data
		}
	}
	size := e.bytes
	for i, img := range next.images {
		hash := sha256.Sum256(img.Data)
		if data, ok := unique[hash]; ok {
			next.images[i].Data = data
			continue
		}
		unique[hash] = img.Data
		size += len(img.Data)
	}
	if len(unique) > maxPendingImages || size > maxBatchBytes {
		return nil, imageError(tools.ErrorOutputLimit, "temporary image budget full; view remaining images on a later turn")
	}
	total := size - e.bytes
	for _, p := range b.pending {
		total += p.bytes
	}
	if total > maxPendingBytes || (b.pending[k] == nil && len(b.pending) >= maxInvocations) {
		return nil, imageError(tools.ErrorUnavailable, "temporary image queue is full")
	}
	if e.expires == nil {
		b.track(ctx, k, e)
	}
	e.calls[id] = next
	e.bytes = size
	return next.receipts, nil
}

// Called under mu. The identity check prevents an old cancellation or timer
// from releasing a later tool batch in the same invocation.
func (b *ImageBroker) track(ctx agent.Context, k scope, e *entry) {
	release := func() {
		b.mu.Lock()
		defer b.mu.Unlock()
		if b.pending[k] == e {
			b.remove(k)
		}
	}
	b.pending[k] = e
	e.expires = time.AfterFunc(imageTTL, release)
	if ctx.Done() != nil {
		e.stopCancel = context.AfterFunc(ctx, release)
	}
}

func (b *ImageBroker) remove(k scope) {
	if e := b.pending[k]; e != nil {
		e.expires.Stop()
		if e.stopCancel != nil {
			e.stopCancel()
		}
		delete(b.pending, k)
	}
}

func (b *ImageBroker) AfterAgent(ctx agent.Context) (*genai.Content, error) {
	b.mu.Lock()
	defer b.mu.Unlock()
	b.remove(scopeOf(ctx))
	return nil, nil
}

func (b *ImageBroker) EndRun(agentName, user, session string) {
	if b == nil {
		return
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	for k := range b.pending {
		if k.agent == agentName && k.user == user && k.session == session {
			b.remove(k)
		}
	}
	for k := range b.disabled {
		if k.agent == agentName && k.user == user && k.session == session {
			delete(b.disabled, k)
		}
	}
}

func (b *ImageBroker) BeforeModel(ctx agent.Context, req *model.LLMRequest) (*model.LLMResponse, error) {
	if req == nil {
		return nil, nil
	}
	// Synchronous delegations arrive as ordinary tool results. Never rescan history.
	var paths []string
	for i := len(req.Contents) - 1; i >= 0; i-- {
		c := req.Contents[i]
		if c == nil || c.Role == genai.RoleModel {
			break
		}
		hasResult := false
		for _, p := range c.Parts {
			if p == nil || p.FunctionResponse == nil {
				continue
			}
			hasResult = true
			if fr := p.FunctionResponse; asynctask.IsSubagentTool(fr.Name) {
				paths = append(paths, asynctask.SelectedScreenshots(fr.Response)...)
			}
		}
		if !hasResult {
			break
		}
	}
	if len(paths) == 0 {
		b.Inject(ctx, req, nil)
	} else {
		b.AttachScreenshots(ctx, req, paths)
	}
	return nil, nil
}

// Match only the current tool results, in response order. A historical queued
// receipt by itself can never cause another read or injection.
func currentImages(req *model.LLMRequest, e *entry) []PreparedImage {
	var out []PreparedImage
	if e == nil {
		return nil
	}
	start := len(req.Contents)
	for start > 0 {
		c := req.Contents[start-1]
		if c == nil || c.Role == genai.RoleModel {
			break
		}
		start--
	}
	for _, c := range req.Contents[start:] {
		for _, p := range c.Parts {
			if p == nil || p.FunctionResponse == nil || p.FunctionResponse.Name != "inspect_image" {
				continue
			}
			response := p.FunctionResponse
			if response.Response["status"] != "queued" {
				continue
			}
			id := response.ID
			if id == "" {
				id, _ = response.Response["queue_id"].(string)
			}
			for _, img := range e.calls[id].images {
				matched := false
				for i := range out {
					if bytes.Equal(img.Data, out[i].Data) {
						out[i].focus += "; " + img.focus
						matched = true
						break
					}
				}
				if !matched {
					out = append(out, img)
				}
			}
		}
	}
	return out
}

func (b *ImageBroker) Inject(ctx agent.Context, req *model.LLMRequest, automatic []PreparedImage) []PreparedImage {
	if req == nil || requestHasEphemeralVision(req) {
		return nil
	}
	if b == nil {
		InjectIntoRequest(req, automatic)
		return automatic
	}
	k := scopeOf(ctx)
	b.mu.Lock()
	e := b.pending[k]
	images := currentImages(req, e)
	b.mu.Unlock()
	if len(images) == 0 && len(automatic) == 0 {
		return nil
	}
	mk := b.modelKey(ctx, req.Model)
	// Prefer explicit comparisons, then the most recent distinct screenshots.
	omitted := false
	for i := len(automatic) - 1; i >= 0; i-- {
		img := automatic[i]
		dup := false
		for _, existing := range images {
			if bytes.Equal(existing.Data, img.Data) {
				dup = true
				break
			}
		}
		if dup {
			continue
		}
		if len(images) == maxPendingImages {
			omitted = true
			continue
		}
		images = append(images, img)
	}
	if len(images) == 2 && !images[0].explicit {
		images[0], images[1] = images[1], images[0]
	}
	candidate := *req
	InjectIntoRequest(&candidate, images)
	if omitted {
		appendUserParts(&candidate, []*genai.Part{genai.NewPartFromText("Some automatic screenshots were omitted; paths remain available.")})
	}
	size := 0
	for _, img := range images {
		size += len(img.Data)
	}
	b.mu.Lock()
	_, disabled := b.disabled[mk]
	b.mu.Unlock()
	if disabled || size > maxBatchBytes || (b.Fits != nil && !b.Fits(ctx, &candidate)) {
		notice := "Temporary images omitted: insufficient context or image budget."
		if disabled {
			notice = "Current model does not support visual input. Images were not viewed."
		}
		appendUserParts(req, []*genai.Part{genai.NewPartFromText(notice)})
		b.mu.Lock()
		b.remove(k)
		b.mu.Unlock()
		return nil
	}
	req.Contents = candidate.Contents
	// Bind the lease to the ephemeral header. Compaction preserves the appended
	// suffix, and the model wrapper releases it only after the logical call.
	b.mu.Lock()
	defer b.mu.Unlock()
	if e == nil {
		e = &entry{calls: make(map[string]batch)}
		b.track(ctx, k, e)
	}
	e.model = mk
	e.marker = header(req)
	return images
}

func header(req *model.LLMRequest) *genai.Part {
	if req == nil {
		return nil
	}
	// Later background notifications can append another image in a separate
	// content. The first header still owns the original lease.
	for _, c := range req.Contents {
		if c != nil {
			for _, p := range c.Parts {
				if isEphemeralVisionPart(p) && p.Text != "" {
					return p
				}
			}
		}
	}
	return nil
}

func (b *ImageBroker) finish(req *model.LLMRequest, unsupported bool) {
	marker := header(req)
	if marker == nil {
		return
	}
	b.mu.Lock()
	defer b.mu.Unlock()
	for k, e := range b.pending {
		if e.marker == marker {
			if unsupported {
				if len(b.disabled) >= 128 {
					var oldest modelKey
					var first time.Time
					for key, t := range b.disabled {
						if first.IsZero() || t.Before(first) {
							oldest, first = key, t
						}
					}
					delete(b.disabled, oldest)
				}
				b.disabled[e.model] = time.Now()
			}
			b.remove(k)
			return
		}
	}
}
