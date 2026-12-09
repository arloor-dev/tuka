package api

import (
	"context"
	"net/http"
	"regexp"
	"strconv"
	"strings"

	"github.com/arloor/tuka/daemon/internal/localmedia"
)

const maxProxiedImageURLBytes = 4096

// ImageFetcher downloads one public raster image for display. Implementations
// own the SSRF, size and media-type policy; the returned MIME type must be a
// sniffed raster type safe to serve inline.
type ImageFetcher interface {
	FetchImage(ctx context.Context, rawURL string) ([]byte, string, error)
}

type VariantImageFetcher interface {
	FetchImageVariant(ctx context.Context, rawURL string, requestedWidth int) (localmedia.CachedRemoteImage, error)
}

type ImageDimensionLookup interface {
	LookupDimensions(ctx context.Context, urls []string) map[string]localmedia.ImageDimension
}

// proxyImage serves an external Markdown image referenced by an agent answer,
// so clients never contact arbitrary origins directly.
func (s *Server) proxyImage(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Images == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "图片代理未启用")
		return
	}
	target := strings.TrimSpace(request.URL.Query().Get("url"))
	if target == "" || len(target) > maxProxiedImageURLBytes {
		writeError(w, http.StatusBadRequest, "invalid_argument", "图片 URL 无效")
		return
	}
	width, err := strconv.Atoi(request.URL.Query().Get("w"))
	if err != nil || width < 0 {
		width = 0
	}
	var result localmedia.CachedRemoteImage
	if fetcher, ok := s.cfg.Images.(VariantImageFetcher); ok {
		result, err = fetcher.FetchImageVariant(request.Context(), target, width)
	} else {
		var data []byte
		var mimeType string
		data, mimeType, err = s.cfg.Images.FetchImage(request.Context(), target)
		if err == nil {
			result = localmedia.RemoteImageVariant(data, mimeType, width)
		}
	}
	if err != nil {
		if request.Context().Err() == nil {
			s.cfg.Logger.Warn("proxy image", "url", target, "error", err)
		}
		writeError(w, http.StatusBadGateway, "unavailable", "图片加载失败")
		return
	}
	header := w.Header()
	header.Set("Cache-Control", "private, max-age=604800")
	header.Set("ETag", result.ETag)
	header.Set("Content-Security-Policy", "default-src 'none'; sandbox")
	if result.Width > 0 && result.Height > 0 {
		header.Set("X-Image-Width", strconv.Itoa(result.Width))
		header.Set("X-Image-Height", strconv.Itoa(result.Height))
	}
	for tag := range strings.SplitSeq(request.Header.Get("If-None-Match"), ",") {
		tag = strings.TrimSpace(tag)
		if tag == "*" || strings.TrimPrefix(tag, "W/") == result.ETag {
			w.WriteHeader(http.StatusNotModified)
			return
		}
	}
	header.Set("Content-Type", result.MIMEType)
	header.Set("Content-Length", strconv.Itoa(len(result.Data)))
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(result.Data)
}

var markdownImageStart = regexp.MustCompile(`!\[(?:\\.|[^\[\]\\]|\[[^\[\]]*\])*\]\(\s*`)
var markdownImageEnd = regexp.MustCompile(`^(?:\s+(?:"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|\([^()]*\)))?\s*\)`)

func extractMarkdownRemoteImageURLs(events []EventView) []string {
	const limit = 256
	var urls []string
	seen := make(map[string]bool)
	for _, event := range events {
		for _, part := range event.Parts {
			if part.Type != "text" && part.Type != "thinking" {
				continue
			}
			for text := part.Text; ; {
				match := markdownImageStart.FindStringIndex(text)
				if match == nil {
					break
				}
				backslashes := 0
				for i := match[0] - 1; i >= 0 && text[i] == '\\'; i-- {
					backslashes++
				}
				text = text[match[1]:]
				if backslashes%2 != 0 {
					continue
				}
				url, consumed := markdownImageDestination(text)
				text = text[consumed:]
				if seen[url] || len(url) > maxProxiedImageURLBytes ||
					(!strings.HasPrefix(strings.ToLower(url), "https://") && !strings.HasPrefix(strings.ToLower(url), "http://")) {
					continue
				}
				seen[url] = true
				urls = append(urls, url)
				if len(urls) == limit {
					return urls
				}
			}
		}
	}
	return urls
}

func markdownImageDestination(text string) (string, int) {
	start, end, suffix := 0, 0, 0
	if strings.HasPrefix(text, "<") {
		start, end = 1, strings.IndexByte(text, '>')
		if end < 1 || strings.ContainsAny(text[start:end], "\r\n<") {
			return "", 0
		}
		suffix = end + 1
	} else {
		depth := 0
		for end < len(text) {
			ch := text[end]
			if (ch == ')' && depth == 0) || strings.ContainsRune(" \t\r\n", rune(ch)) {
				break
			}
			if ch == '(' {
				depth++
			} else if ch == ')' {
				depth--
			} else if ch == '\\' && end+1 < len(text) {
				end++
			}
			end++
		}
		if depth != 0 {
			return "", 0
		}
		suffix = end
	}
	if match := markdownImageEnd.FindStringIndex(text[suffix:]); match != nil {
		return text[start:end], suffix + match[1]
	}
	return "", 0
}
