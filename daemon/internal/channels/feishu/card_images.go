package feishu

import (
	"bytes"
	"context"
	"fmt"
	"log/slog"
	"regexp"
	"strings"
	"sync"
	"time"

	lark "github.com/larksuite/oapi-sdk-go/v3"
	larkim "github.com/larksuite/oapi-sdk-go/v3/service/im/v1"
)

const (
	cardImageUploadTimeout = 30 * time.Second
	cardImageCloseWait     = 15 * time.Second
	cardImageCacheEntries  = 512
)

// cardImageRe matches complete Markdown images with an HTTP(S) or local media
// destination and an optional title. Feishu card Markdown only renders
// image_key destinations, so these are rewritten before every card update.
var cardImageRe = regexp.MustCompile(`!\[([^\]\n]*)\]\(((?:https?://|tuka-media://|/api/chat/media/)[^)\s]+)(?:\s+"[^"\n]*")?\)`)

var completeImageRe = regexp.MustCompile(`!\[[^\]\n]*\]\([^)\n]*\)`)

// ImageFetcher downloads one public raster image under the process SSRF
// policy. The harness shares the product API's image proxy fetcher.
type ImageFetcher interface {
	FetchImage(ctx context.Context, rawURL string) ([]byte, string, error)
}

type imageUploader interface {
	UploadImage(ctx context.Context, data []byte) (string, error)
}

type larkImageUploader struct {
	client *lark.Client
}

func (u larkImageUploader) UploadImage(ctx context.Context, data []byte) (string, error) {
	resp, err := u.client.Im.V1.Image.Create(ctx,
		larkim.NewCreateImageReqBuilder().
			Body(larkim.NewCreateImageReqBodyBuilder().
				ImageType(larkim.CreateImageImageTypeMessage).
				Image(bytes.NewReader(data)).
				Build()).
			Build(),
	)
	if err != nil {
		return "", err
	}
	if resp == nil || !resp.Success() {
		if resp == nil {
			return "", fmt.Errorf("upload image: empty response")
		}
		return "", fmt.Errorf("upload image API error: %d - %s", resp.Code, resp.Msg)
	}
	if resp.Data == nil || resp.Data.ImageKey == nil || *resp.Data.ImageKey == "" {
		return "", fmt.Errorf("upload image: response omitted image_key")
	}
	return *resp.Data.ImageKey, nil
}

type cardImage struct {
	done chan struct{}
	key  string
	err  error
}

func (c *cardImage) result() (key string, ready bool) {
	select {
	case <-c.done:
		return c.key, c.err == nil
	default:
		return "", false
	}
}

// cardImageResolver turns external image URLs into Feishu image keys. Uploads
// run in the background so a slow origin never stalls the text stream.
// Successful keys are cached process-wide; failures are dropped from the
// cache once settled so a later message retries.
type cardImageResolver struct {
	fetcher  ImageFetcher
	uploader imageUploader
	logger   *slog.Logger

	mu      sync.Mutex
	entries map[string]*cardImage
	order   []string
}

func newCardImageResolver(fetcher ImageFetcher, uploader imageUploader, logger *slog.Logger) *cardImageResolver {
	if fetcher == nil || uploader == nil {
		return nil
	}
	if logger == nil {
		logger = slog.Default()
	}
	return &cardImageResolver{
		fetcher: fetcher, uploader: uploader, logger: logger,
		entries: make(map[string]*cardImage),
	}
}

func (r *cardImageResolver) resolve(ctx context.Context, rawURL string) *cardImage {
	r.mu.Lock()
	defer r.mu.Unlock()
	if entry := r.entries[rawURL]; entry != nil {
		return entry
	}
	entry := &cardImage{done: make(chan struct{})}
	r.entries[rawURL] = entry
	r.order = append(r.order, rawURL)
	for len(r.order) > cardImageCacheEntries {
		delete(r.entries, r.order[0])
		r.order = r.order[1:]
	}
	go r.upload(context.WithoutCancel(ctx), rawURL, entry)
	return entry
}

func (r *cardImageResolver) upload(ctx context.Context, rawURL string, entry *cardImage) {
	ctx, cancel := context.WithTimeout(ctx, cardImageUploadTimeout)
	defer cancel()
	data, _, err := r.fetcher.FetchImage(ctx, rawURL)
	if err == nil {
		entry.key, err = r.uploader.UploadImage(ctx, data)
	}
	entry.err = err
	if err != nil {
		r.logger.Warn("resolve Feishu card image", "url", rawURL, "error", err)
		r.mu.Lock()
		if r.entries[rawURL] == entry {
			delete(r.entries, rawURL)
		}
		r.mu.Unlock()
	}
	close(entry.done)
}

// cardImages is one card's view of the resolver. It pins every entry it has
// seen so a settled failure stays a link for this card instead of retrying
// on each update.
type cardImages struct {
	resolver *cardImageResolver
	seen     map[string]*cardImage
}

func (c *cardImages) entry(ctx context.Context, rawURL string) *cardImage {
	if entry := c.seen[rawURL]; entry != nil {
		return entry
	}
	if c.seen == nil {
		c.seen = make(map[string]*cardImage)
	}
	entry := c.resolver.resolve(ctx, rawURL)
	c.seen[rawURL] = entry
	return entry
}

// wait blocks until every image this card references has settled or ctx ends.
func (c *cardImages) wait(ctx context.Context) {
	for _, entry := range c.seen {
		select {
		case <-entry.done:
		case <-ctx.Done():
			return
		}
	}
}

// renderCardMarkdown rewrites external Markdown images for Feishu. Resolved
// images use their image_key; pending or failed ones degrade to a link. While
// streaming, a trailing image whose syntax is still incomplete is held back so
// raw "![..." never flashes in the card.
func renderCardMarkdown(ctx context.Context, content string, images *cardImages, final bool) string {
	if !final {
		if start := strings.LastIndex(content, "!["); start >= 0 {
			if tail := content[start:]; !strings.Contains(tail, "\n") && !completeImageRe.MatchString(tail) {
				content = content[:start]
			}
		}
	}
	if images == nil || images.resolver == nil {
		return content
	}
	return cardImageRe.ReplaceAllStringFunc(content, func(match string) string {
		groups := cardImageRe.FindStringSubmatch(match)
		alt, rawURL := groups[1], groups[2]
		if key, ok := images.entry(ctx, rawURL).result(); ok {
			return "![" + alt + "](" + key + ")"
		}
		label := strings.TrimSpace(alt)
		if label == "" {
			label = "图片"
		}
		return "[" + label + "](" + rawURL + ")"
	})
}
