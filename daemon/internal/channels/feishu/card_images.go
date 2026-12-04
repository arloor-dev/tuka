package feishu

import (
	"bytes"
	"context"
	"fmt"
	"log/slog"
	"net/url"
	"path/filepath"
	"regexp"
	"slices"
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

// The card accepts Feishu image keys in Markdown. Match image destinations
// including angle-wrapped paths, spaces and one level of balanced parentheses.
// Skip code blocks, inline code and escaped image syntax.
const cardImagePattern = `!\[([^\]\n]*)\]\((<[^>\n]+>|(?:\\[()]|\([^()\n]*\)|[^()\n])*?)\s*(?:\s+"[^"\n]*")?\)`

var (
	cardImageRe    = regexp.MustCompile(cardImagePattern)
	cardMarkdownRe = regexp.MustCompile(
		"(?ms:^[ \\t]{0,3}`{3,}[^\\n]*\\n.*?(?:^[ \\t]{0,3}`{3,}[ \\t]*$|\\z))|" +
			`(?ms:^[ \t]{0,3}~{3,}[^\n]*\n.*?(?:^[ \t]{0,3}~{3,}[ \t]*$|\z))|` +
			"`+[^`\\n]*`+|" + `\\[\\!]|` + cardImagePattern,
	)
	feishuImageKeyRe = regexp.MustCompile(`^img_[A-Za-z0-9_-]+$`)
)

// ImageFetcher retrieves a raster image for upload to Feishu.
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
}

func (c *cardImage) result() (key string, settled bool) {
	select {
	case <-c.done:
		return c.key, true
	default:
		return "", false
	}
}

// cardImageResolver uploads images in the background so a slow upload never
// stalls text streaming. Local paths are mutable and only cached by one card.
// Successful keys for other sources are cached across cards.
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

func (r *cardImageResolver) resolve(ctx context.Context, source string, localFile bool) *cardImage {
	if localFile {
		entry := &cardImage{done: make(chan struct{})}
		go r.upload(context.WithoutCancel(ctx), source, entry, false)
		return entry
	}
	r.mu.Lock()
	defer r.mu.Unlock()
	if entry := r.entries[source]; entry != nil {
		return entry
	}
	entry := &cardImage{done: make(chan struct{})}
	r.entries[source] = entry
	r.order = append(r.order, source)
	for len(r.order) > cardImageCacheEntries {
		delete(r.entries, r.order[0])
		r.order = r.order[1:]
	}
	go r.upload(context.WithoutCancel(ctx), source, entry, true)
	return entry
}

func (r *cardImageResolver) upload(ctx context.Context, source string, entry *cardImage, cached bool) {
	ctx, cancel := context.WithTimeout(ctx, cardImageUploadTimeout)
	defer cancel()
	defer close(entry.done)
	data, _, err := r.fetcher.FetchImage(ctx, source)
	if err == nil {
		var key string
		key, err = r.uploader.UploadImage(ctx, data)
		if err == nil {
			entry.key = key
			return
		}
	}
	r.logger.Warn("resolve Feishu card image", "source", source, "error", err)
	if cached {
		r.mu.Lock()
		if r.entries[source] == entry {
			delete(r.entries, source)
			r.order = slices.DeleteFunc(r.order, func(key string) bool { return key == source })
		}
		r.mu.Unlock()
	}
}

// cardImages is one card's view of the resolver. It pins every entry it has
// seen so a settled failure stays visible on this card instead of retrying
// on each update.
type cardImages struct {
	resolver *cardImageResolver
	seen     map[string]*cardImage
}

func (c *cardImages) entry(ctx context.Context, source string, localFile bool) *cardImage {
	if entry := c.seen[source]; entry != nil {
		return entry
	}
	if c.seen == nil {
		c.seen = make(map[string]*cardImage)
	}
	entry := c.resolver.resolve(ctx, source, localFile)
	c.seen[source] = entry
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

// renderCardMarkdown holds back partial image syntax while streaming. Pending
// uploads use safe placeholders, so adjacent text can still reach the card.
func renderCardMarkdown(ctx context.Context, content string, images *cardImages, final bool) string {
	if !final {
		if start := strings.LastIndex(content, "!["); start >= 0 {
			if tail := content[start:]; !strings.Contains(tail, "\n") && !cardImageRe.MatchString(tail) {
				content = content[:start]
			}
		}
	}
	return cardMarkdownRe.ReplaceAllStringFunc(content, func(match string) string {
		groups := cardImageRe.FindStringSubmatch(match)
		if groups == nil || groups[0] != match {
			return match
		}
		alt := groups[1]
		source := strings.TrimSpace(groups[2])
		source = strings.TrimSuffix(strings.TrimPrefix(source, "<"), ">")
		if feishuImageKeyRe.MatchString(source) {
			return match
		}

		label := strings.TrimSpace(alt)
		if label == "" {
			label = "图片"
		}
		lower := strings.ToLower(source)
		remote := strings.HasPrefix(lower, "https://") || strings.HasPrefix(lower, "http://")
		stored := strings.HasPrefix(source, "tuka-media://") || strings.HasPrefix(source, "/api/chat/media/")
		localFile := false
		if !remote && !stored {
			source = localCardImagePath(source)
			localFile = source != ""
		}

		fallback := label
		if remote {
			fallback = "[" + label + "](" + groups[2] + ")"
		}
		if images != nil && images.resolver != nil && (remote || stored || localFile) {
			key, settled := images.entry(ctx, source, localFile).result()
			if key != "" {
				return "![" + alt + "](" + key + ")"
			}
			if !settled && !final {
				if remote {
					return fallback
				}
				return fallback + "（图片上传中）"
			}
		}
		return fallback + "（图片上传失败）"
	})
}

func localCardImagePath(source string) string {
	if strings.HasPrefix(strings.ToLower(source), "file://") {
		u, err := url.Parse(source)
		if err != nil || u.User != nil || (u.Host != "" && !strings.EqualFold(u.Host, "localhost")) {
			return ""
		}
		source = u.Path
		if filepath.VolumeName(strings.TrimPrefix(source, "/")) != "" {
			source = strings.TrimPrefix(source, "/")
		}
	}
	if !filepath.IsAbs(source) {
		return ""
	}
	source = filepath.Clean(source)
	if filepath.Separator == '\\' {
		// Reject UNC shares, device paths and alternate data streams.
		volume := filepath.VolumeName(source)
		relative := strings.TrimPrefix(strings.TrimPrefix(source, volume), "\\")
		if len(volume) != 2 || !filepath.IsLocal(relative) {
			return ""
		}
	}
	return source
}
