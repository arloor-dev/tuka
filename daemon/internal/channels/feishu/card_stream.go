package feishu

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"strings"
	"time"
	"unicode/utf8"

	lark "github.com/larksuite/oapi-sdk-go/v3"
	larkcardkit "github.com/larksuite/oapi-sdk-go/v3/service/cardkit/v1"
	larkim "github.com/larksuite/oapi-sdk-go/v3/service/im/v1"
	"google.golang.org/adk/v2/platform"
)

const (
	streamElementID   = "stream_md"
	streamMinChars    = 50
	streamMinInterval = 100 * time.Millisecond
	// statusThinking is a stable placeholder until formal answer text arrives.
	// Runtime progress is intentionally not rendered because adding and removing
	// a status line makes the Feishu card repeatedly change height.
	statusThinking = "*思考中…*"
)

type responseStream interface {
	Append(context.Context, string) error
	Close(context.Context) error
}

// responseCardSet keeps at most one response-ID card open. A new response ID
// rotates the card, while completed IDs make replayed events idempotent.
type responseCardSet struct {
	current           responseStream
	footer            string // Delivery only; never included in the model response.
	currentResponseID string
	currentHasContent bool
	finishedResponses map[string]struct{}
	start             func(context.Context) (responseStream, error)
}

func (s *responseCardSet) Append(ctx context.Context, text string) error {
	return s.AppendResponse(ctx, "", text)
}

func (s *responseCardSet) AppendResponse(ctx context.Context, responseID, text string) error {
	if text == "" {
		return nil
	}
	responseID = strings.TrimSpace(responseID)
	if responseID != "" {
		if _, finished := s.finishedResponses[responseID]; finished {
			return nil
		}
	}
	if s.current != nil && responseID != "" && s.currentResponseID != "" && s.currentResponseID != responseID {
		if err := s.FinishResponse(ctx); err != nil {
			return err
		}
	}
	if s.current == nil {
		stream, err := s.start(ctx)
		if err != nil {
			return err
		}
		s.current = stream
	}
	if s.currentResponseID == "" && responseID != "" {
		s.currentResponseID = responseID
	}
	if err := s.current.Append(ctx, text); err != nil {
		return err
	}
	s.currentHasContent = true
	return nil
}

func (s *responseCardSet) FinishResponseID(ctx context.Context, responseID string) error {
	responseID = strings.TrimSpace(responseID)
	if responseID != "" && s.currentResponseID != "" && s.currentResponseID != responseID {
		return nil
	}
	return s.FinishResponse(ctx)
}

func (s *responseCardSet) FinishFinalResponseID(ctx context.Context, responseID string) error {
	if !s.currentHasContent {
		return nil
	}
	if id := strings.TrimSpace(responseID); id != "" && s.currentResponseID != "" && s.currentResponseID != id {
		return nil
	}
	return s.Close(ctx)
}

func (s *responseCardSet) FinishResponse(ctx context.Context) error {
	if s.current == nil {
		return nil
	}
	current := s.current
	responseID := s.currentResponseID
	s.current = nil
	s.currentResponseID = ""
	s.currentHasContent = false
	if responseID != "" {
		if s.finishedResponses == nil {
			s.finishedResponses = make(map[string]struct{})
		}
		s.finishedResponses[responseID] = struct{}{}
	}
	return current.Close(ctx)
}

func (s *responseCardSet) Close(ctx context.Context) error {
	if s.footer != "" && s.current != nil && s.currentHasContent {
		err := s.current.Append(ctx, s.footer)
		s.footer = ""
		return errors.Join(err, s.FinishResponse(ctx))
	}
	return s.FinishResponse(ctx)
}

// cardKitStream mirrors lark-channel-sdk's Markdown stream protocol: create a
// CardKit 2.0 entity in streaming mode, send a reference to that entity, update
// one Markdown element with strictly increasing sequence numbers, and finally
// turn streaming mode off. CardKit element updates do not consume the IM
// message-edit quota.
type cardKitStream struct {
	client       *lark.Client
	cardID       string
	elementID    string
	sequence     int
	content      string
	sent         string
	images       *cardImages
	pendingChars int
	lastFlush    time.Time
	closed       bool
}

type cardMessageTarget struct {
	chatID         string
	replyMessageID string
	openID         string
	title          string
}

func startCardKitStream(ctx context.Context, client *lark.Client, target cardMessageTarget, images *cardImageResolver) (*cardKitStream, error) {
	if client == nil {
		return nil, fmt.Errorf("feishu API client is required")
	}
	if target.replyMessageID == "" && target.chatID == "" && target.openID == "" {
		return nil, fmt.Errorf("feishu message target is required")
	}
	elements := make([]map[string]any, 0, 2)
	if title := strings.TrimSpace(target.title); title != "" {
		elements = append(elements, map[string]any{
			"tag":        "markdown",
			"element_id": "stream_title",
			"content":    markdownBoldLine(title),
		})
	}
	elements = append(elements, map[string]any{
		"tag":        "markdown",
		"element_id": streamElementID,
		"content":    statusThinking,
	})
	cardJSON, err := json.Marshal(map[string]any{
		"schema": "2.0",
		"config": map[string]any{
			"streaming_mode": true,
			"summary":        map[string]string{"content": strings.TrimSpace(target.title)},
		},
		"body": map[string]any{"elements": elements},
	})
	if err != nil {
		return nil, fmt.Errorf("encode streaming card: %w", err)
	}
	createResp, err := client.Cardkit.V1.Card.Create(ctx,
		larkcardkit.NewCreateCardReqBuilder().Body(
			larkcardkit.NewCreateCardReqBodyBuilder().
				Type("card_json").
				Data(string(cardJSON)).
				Build(),
		).Build(),
	)
	if err != nil {
		return nil, fmt.Errorf("create streaming card: %w", err)
	}
	if createResp == nil || !createResp.Success() {
		if createResp == nil {
			return nil, fmt.Errorf("create streaming card: empty response")
		}
		return nil, fmt.Errorf("create streaming card: %w", createResp.CodeError)
	}
	if createResp.Data == nil || createResp.Data.CardId == nil || *createResp.Data.CardId == "" {
		return nil, fmt.Errorf("create streaming card: response omitted card_id")
	}
	cardID := *createResp.Data.CardId
	cardReference, err := json.Marshal(map[string]any{
		"type": "card",
		"data": map[string]string{"card_id": cardID},
	})
	if err != nil {
		return nil, fmt.Errorf("encode streaming card reference: %w", err)
	}
	if target.replyMessageID != "" {
		replyResp, err := client.Im.Message.Reply(ctx,
			larkim.NewReplyMessageReqBuilder().
				MessageId(target.replyMessageID).
				Body(larkim.NewReplyMessageReqBodyBuilder().
					MsgType("interactive").
					Content(string(cardReference)).
					Uuid(platform.NewUUID(ctx)).
					Build()).
				Build(),
		)
		if err != nil {
			return nil, fmt.Errorf("reply with streaming card: %w", err)
		}
		if replyResp == nil || !replyResp.Success() {
			if replyResp == nil {
				return nil, fmt.Errorf("reply with streaming card: empty response")
			}
			return nil, fmt.Errorf("reply with streaming card: %w", replyResp.CodeError)
		}
	} else {
		receiveIDType := larkim.CreateMessageV1ReceiveIDTypeChatId
		receiveID := target.chatID
		if target.openID != "" {
			receiveIDType = larkim.CreateMessageV1ReceiveIDTypeOpenId
			receiveID = target.openID
		}
		createMessageResp, err := client.Im.Message.Create(ctx,
			larkim.NewCreateMessageReqBuilder().
				ReceiveIdType(receiveIDType).
				Body(larkim.NewCreateMessageReqBodyBuilder().
					ReceiveId(receiveID).
					MsgType("interactive").
					Content(string(cardReference)).
					Uuid(platform.NewUUID(ctx)).
					Build()).
				Build(),
		)
		if err != nil {
			return nil, fmt.Errorf("send streaming card: %w", err)
		}
		if createMessageResp == nil || !createMessageResp.Success() {
			if createMessageResp == nil {
				return nil, fmt.Errorf("send streaming card: empty response")
			}
			return nil, fmt.Errorf("send streaming card: %w", createMessageResp.CodeError)
		}
	}
	return &cardKitStream{
		client: client, cardID: cardID, elementID: streamElementID,
		images:    &cardImages{resolver: images},
		lastFlush: time.Now(),
	}, nil
}

func (s *cardKitStream) Append(ctx context.Context, chunk string) error {
	if chunk == "" {
		return nil
	}
	if s.closed {
		return fmt.Errorf("append to closed Feishu stream")
	}
	// ADK SSE partial events are deltas. Do not try to remove overlaps between
	// adjacent chunks: repeated boundary characters are legitimate output
	// (for example "200" + "0" must produce "2000").
	s.content += chunk
	s.pendingChars += max(1, utf8.RuneCountInString(chunk))
	if s.pendingChars < streamMinChars && time.Since(s.lastFlush) < streamMinInterval {
		return nil
	}
	return s.flush(ctx, false)
}

func (s *cardKitStream) Close(ctx context.Context) error {
	if s.closed {
		return nil
	}
	s.closed = true
	if s.images != nil {
		// Register every final image first, then give background uploads a
		// bounded chance to land before the card leaves streaming mode.
		renderCardMarkdown(ctx, s.content, s.images, true)
		waitCtx, cancel := context.WithTimeout(ctx, cardImageCloseWait)
		s.images.wait(waitCtx)
		cancel()
	}
	flushErr := s.flush(ctx, true)
	s.sequence++
	settings, err := json.Marshal(map[string]any{
		"config": map[string]bool{"streaming_mode": false},
	})
	if err != nil {
		return errors.Join(flushErr, fmt.Errorf("encode final card settings: %w", err))
	}
	resp, err := s.client.Cardkit.V1.Card.Settings(ctx,
		larkcardkit.NewSettingsCardReqBuilder().
			CardId(s.cardID).
			Body(larkcardkit.NewSettingsCardReqBodyBuilder().
				Settings(string(settings)).
				Uuid(platform.NewUUID(ctx)).
				Sequence(s.sequence).
				Build()).
			Build(),
	)
	if err != nil {
		return errors.Join(flushErr, fmt.Errorf("finish streaming card: %w", err))
	}
	if resp == nil || !resp.Success() {
		if resp == nil {
			return errors.Join(flushErr, fmt.Errorf("finish streaming card: empty response"))
		}
		return errors.Join(flushErr, fmt.Errorf("finish streaming card: %w", resp.CodeError))
	}
	return flushErr
}

func (s *cardKitStream) flush(ctx context.Context, final bool) error {
	if s.content == "" {
		return nil
	}
	rendered := renderCardMarkdown(ctx, s.content, s.images, final)
	if rendered == "" || rendered == s.sent {
		s.pendingChars = 0
		return nil
	}
	s.sequence++
	resp, err := s.client.Cardkit.V1.CardElement.Content(ctx,
		larkcardkit.NewContentCardElementReqBuilder().
			CardId(s.cardID).
			ElementId(s.elementID).
			Body(larkcardkit.NewContentCardElementReqBodyBuilder().
				Content(rendered).
				Uuid(platform.NewUUID(ctx)).
				Sequence(s.sequence).
				Build()).
			Build(),
	)
	if err != nil {
		return fmt.Errorf("update streaming card: %w", err)
	}
	if resp == nil || !resp.Success() {
		if resp == nil {
			return fmt.Errorf("update streaming card: empty response")
		}
		return fmt.Errorf("update streaming card: %w", resp.CodeError)
	}
	s.sent = rendered
	s.pendingChars = 0
	s.lastFlush = time.Now()
	return nil
}

func markdownBoldLine(title string) string {
	title = strings.ReplaceAll(title, "\n", " ")
	title = strings.ReplaceAll(title, "*", "")
	return "**" + title + "**"
}
