package api

import (
	"errors"
	"io"
	"mime"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/localmedia"
)

const maxMediaUploadRequestBytes = 52 << 20

type localPathImportRequest struct {
	Path string `json:"path"`
	Name string `json:"name,omitempty"`
}

func (s *Server) uploadMedia(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Media == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地媒体存储未启用")
		return
	}

	if rc := http.NewResponseController(w); rc != nil {
		_ = rc.SetReadDeadline(time.Now().Add(5 * time.Minute))
	}

	contentType, _, _ := mime.ParseMediaType(request.Header.Get("Content-Type"))
	var (
		data     []byte
		filename string
		declared string
	)
	if contentType == "application/json" {
		var body localPathImportRequest
		if err := decodeJSON(request.Body, 16<<10, &body); err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请求必须是包含 path 的 JSON")
			return
		}
		targetPath := strings.TrimSpace(body.Path)
		if targetPath == "" {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请提供本地文件路径")
			return
		}
		info, err := os.Stat(targetPath)
		if err != nil || !info.Mode().IsRegular() {
			writeError(w, http.StatusBadRequest, "invalid_argument", "本地文件不存在或不可读取")
			return
		}
		if info.Size() <= 0 || info.Size() > localmedia.MaxMediaBytes {
			writeError(w, http.StatusBadRequest, "invalid_argument", "文件为空或超过 50 MiB 上限")
			return
		}
		raw, err := os.ReadFile(targetPath)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "读取本地文件失败")
			return
		}
		data = raw
		filename = strings.TrimSpace(body.Name)
		if filename == "" {
			filename = filepath.Base(targetPath)
		}
	} else {
		request.Body = http.MaxBytesReader(w, request.Body, maxMediaUploadRequestBytes)
		if err := request.ParseMultipartForm(16 << 20); err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "请使用 multipart/form-data 上传文件")
			return
		}
		file, header, err := request.FormFile("file")
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "缺少 file 字段")
			return
		}
		defer func() { _ = file.Close() }()
		raw, err := io.ReadAll(io.LimitReader(file, localmedia.MaxMediaBytes+1))
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "读取上传文件失败")
			return
		}
		if len(raw) == 0 || len(raw) > localmedia.MaxMediaBytes {
			writeError(w, http.StatusBadRequest, "invalid_argument", "文件为空或超过 50 MiB 上限")
			return
		}
		data = raw
		if header != nil {
			filename = strings.TrimSpace(header.Filename)
			declared = strings.TrimSpace(header.Header.Get("Content-Type"))
		}
	}

	mimeType := detectUploadedMIME(data, filename, declared)
	if strings.HasPrefix(mimeType, "image/") {
		switch mimeType {
		case "image/jpeg", "image/png", "image/webp", "image/gif":
		case "image/bmp", "image/tiff":
			converted, err := transcodeImageToPNG(data, mimeType)
			if err != nil {
				writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
				return
			}
			data = converted
			mimeType = "image/png"
			filename = replaceImageExtensionWithPNG(filename)
		default:
			writeError(w, http.StatusBadRequest, "invalid_argument", "仅支持 JPEG、PNG、WebP、GIF、BMP 或 TIFF 图片")
			return
		}
		if _, err := validateImageBytes(data, mimeType, 0); err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
			return
		}
	} else if !supportedDocument(filename, mimeType) {
		writeError(w, http.StatusBadRequest, "invalid_argument", "仅支持常见图片、PDF、Markdown/文本与代码文件")
		return
	}

	obj, err := s.cfg.Media.Save(request.Context(), data, mimeType, filename)
	if err != nil {
		s.internalError(w, "save local media", err)
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"media": obj})
}

// A width request can still return the original (small images, animation,
// memory limits). Clients must not promote a downscaled response to an original.
func setImageVariant(header http.Header, thumbnail bool, width, height int) {
	if thumbnail {
		header.Set("X-Image-Variant", "thumbnail")
	} else {
		header.Set("X-Image-Variant", "original")
	}
	if width > 0 && height > 0 {
		header.Set("X-Image-Width", strconv.Itoa(width))
		header.Set("X-Image-Height", strconv.Itoa(height))
	}
}

func (s *Server) serveMedia(w http.ResponseWriter, request *http.Request) {
	if _, ok := s.userID(w, request); !ok {
		return
	}
	if s.cfg.Media == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "本地媒体存储未启用")
		return
	}
	id := strings.TrimSpace(request.PathValue("id"))
	requestedWidth := 0
	if rawW := strings.TrimSpace(request.URL.Query().Get("w")); rawW != "" {
		if parsed, parseErr := strconv.Atoi(rawW); parseErr == nil && parsed > 0 {
			requestedWidth = parsed
		}
	}
	rc, obj, err := s.cfg.Media.OpenThumbnail(request.Context(), id, requestedWidth)
	if err != nil {
		if request.Context().Err() != nil {
			return
		}
		if errors.Is(err, localmedia.ErrNotFound) || errors.Is(err, localmedia.ErrInvalidID) {
			writeError(w, http.StatusNotFound, "not_found", "媒体文件不存在")
			return
		}
		s.internalError(w, "open local media", err)
		return
	}
	defer func() { _ = rc.Close() }()

	etag := `"` + obj.ETagKey + `"`
	if request.Header.Get("If-None-Match") == etag {
		w.Header().Set("ETag", etag)
		w.WriteHeader(http.StatusNotModified)
		return
	}

	header := w.Header()
	if requestedWidth > 0 {
		// Old, unresized JPEG rows can predate EXIF-aware indexing. Clients
		// have the actual original in this case and can read its orientation.
		if !obj.Thumbnail && obj.MIMEType == "image/jpeg" {
			setImageVariant(header, false, 0, 0)
		} else {
			setImageVariant(header, obj.Thumbnail, obj.Width, obj.Height)
		}
	}
	header.Set("Content-Type", obj.MIMEType)
	header.Set("Content-Length", strconv.FormatInt(obj.Size, 10))
	header.Set("ETag", etag)
	header.Set("Cache-Control", "private, max-age=31536000, immutable")
	header.Set("Content-Security-Policy", "default-src 'none'; sandbox")
	w.WriteHeader(http.StatusOK)
	if request.Method == http.MethodHead {
		return
	}
	_, _ = io.Copy(w, rc)
}

func replaceImageExtensionWithPNG(filename string) string {
	trimmed := strings.TrimSpace(filename)
	if trimmed == "" {
		return "pasted-image.png"
	}
	ext := strings.ToLower(filepath.Ext(trimmed))
	switch ext {
	case ".bmp", ".dib", ".tif", ".tiff":
		base := strings.TrimSuffix(trimmed, filepath.Ext(trimmed))
		if base == "" {
			return "pasted-image.png"
		}
		return base + ".png"
	case "":
		return trimmed + ".png"
	default:
		return trimmed
	}
}

func detectUploadedMIME(data []byte, filename, declared string) string {
	if isTIFFMagic(data) {
		return "image/tiff"
	}
	sample := data
	if len(sample) > 512 {
		sample = sample[:512]
	}
	sniffed := strings.ToLower(strings.TrimSpace(strings.Split(http.DetectContentType(sample), ";")[0]))
	switch sniffed {
	case "image/jpeg", "image/png", "image/webp", "image/gif", "image/bmp", "application/pdf":
		return sniffed
	}
	ext := strings.ToLower(filepath.Ext(filename))
	switch ext {
	case ".pdf":
		return "application/pdf"
	case ".md", ".markdown":
		return "text/markdown"
	case ".txt", ".log":
		return "text/plain"
	case ".json":
		return "application/json"
	case ".csv":
		return "text/csv"
	case ".tsv":
		return "text/tab-separated-values"
	case ".yaml", ".yml":
		return "application/yaml"
	case ".xml":
		return "application/xml"
	case ".html", ".htm":
		return "text/html"
	case ".go", ".rs", ".py", ".ts", ".tsx", ".js", ".jsx", ".sh", ".sql", ".toml", ".c", ".h", ".cpp", ".java":
		return "text/plain"
	}
	if declared != "" && !strings.EqualFold(declared, "application/octet-stream") {
		return strings.ToLower(strings.TrimSpace(strings.Split(declared, ";")[0]))
	}
	return sniffed
}
