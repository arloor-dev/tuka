package api

import (
	"context"
	"net/http"
	"strconv"
	"strings"
)

const maxProxiedImageURLBytes = 4096

// ImageFetcher downloads one public raster image for display. Implementations
// own the SSRF, size and media-type policy; the returned MIME type must be a
// sniffed raster type safe to serve inline.
type ImageFetcher interface {
	FetchImage(ctx context.Context, rawURL string) ([]byte, string, error)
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
	data, mimeType, err := s.cfg.Images.FetchImage(request.Context(), target)
	if err != nil {
		if request.Context().Err() == nil {
			s.cfg.Logger.Warn("proxy image", "url", target, "error", err)
		}
		writeError(w, http.StatusBadGateway, "unavailable", "图片加载失败")
		return
	}
	header := w.Header()
	header.Set("Content-Type", mimeType)
	header.Set("Content-Length", strconv.Itoa(len(data)))
	header.Set("Cache-Control", "private, max-age=86400")
	header.Set("Content-Security-Policy", "default-src 'none'; sandbox")
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write(data)
}
