package api

import (
	"bytes"
	"fmt"
	"io"
	"mime"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"github.com/arloor/tuka/daemon/internal/workspace"
)

func (s *Server) serveWorkspaceFile(w http.ResponseWriter, r *http.Request) {
	user, ok := s.userID(w, r)
	if !ok {
		return
	}
	rawPath := strings.TrimSpace(r.URL.Query().Get("path"))
	if rawPath == "" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "缺少 path 参数")
		return
	}
	if strings.HasPrefix(strings.ToLower(rawPath), "file://") {
		parsed, err := url.Parse(rawPath)
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "文件路径格式无效")
			return
		}
		rawPath = parsed.Path
		// Handle Windows file:///C:/... URIs cleanly.
		if len(rawPath) >= 3 && rawPath[0] == '/' && rawPath[2] == ':' {
			rawPath = rawPath[1:]
		}
		rawPath = filepath.FromSlash(rawPath)
	}

	var (
		file         *os.File
		resolvedName string
	)

	evidence := strings.HasPrefix(rawPath, asynctask.EvidencePrefix)
	if evidence {
		sid, _, _ := strings.Cut(strings.TrimPrefix(rawPath, asynctask.EvidencePrefix), "/")
		requested := r.URL.Query().Get("sessionId")
		if s.cfg.Async == nil || !safeIdentity.MatchString(sid) || requested != "" && requested != sid {
			writeError(w, 404, "not_found", "截图不存在")
			return
		}
		path, err := s.cfg.Async.EvidencePath(s.asyncOwner(user, sid), rawPath)
		if err != nil {
			writeError(w, 404, "not_found", "截图不存在")
			return
		}
		rawPath = path
	}

	// Narrow exception matching tools.FileService.ReadLocalImage: allow only
	// <session>/<run>/screenshots/{shot-,crop-}* images inside configured
	// browser-runs / computer-runs directories via os.OpenInRoot. Checked
	// before workspace lookup. For clients without sessionId, recover the
	// parent from the durable run record.
	if opened, name, matched, openErr := openSafeSubagentScreenshot(s.cfg.SubagentRunDirs, rawPath); matched {
		if openErr != nil {
			if os.IsNotExist(openErr) {
				writeError(w, http.StatusNotFound, "not_found", "文件不存在")
				return
			}
			writeError(w, http.StatusForbidden, "forbidden", "无法读取目标文件")
			return
		}
		if !evidence {
			sid := r.URL.Query().Get("sessionId")
			var err error
			if lookup := s.cfg.SessionLookup; lookup != nil {
				if sid == "" {
					runID := filepath.Base(filepath.Dir(filepath.Dir(rawPath)))
					sid, err = lookup.SubagentParent(r.Context(), s.cfg.AppName, user, runID)
				} else {
					err = lookup.CheckSession(r.Context(), s.cfg.AppName, user, sid)
				}
			}
			if err != nil || sid != "" && !s.asyncOwner(user, sid).OwnsScreenshot(rawPath) {
				_ = opened.Close()
				writeError(w, http.StatusNotFound, "not_found", "截图不存在")
				return
			}
		}
		evidence = true
		file = opened
		resolvedName = name
	}

	if evidence && file == nil {
		writeError(w, 404, "not_found", "截图不存在")
		return
	}
	if file == nil {
		roots, ok := s.resolveWorkspaceRoots(w, r, user)
		if !ok {
			return
		}
		if len(roots) > 0 {
			if resolved, allowed := resolveSafeWorkspaceFile(roots, s.cfg.WorkspaceLoader.Denied, rawPath); allowed {
				opened, err := os.Open(resolved)
				if err != nil {
					if os.IsNotExist(err) {
						writeError(w, http.StatusNotFound, "not_found", "文件不存在")
						return
					}
					writeError(w, http.StatusForbidden, "forbidden", "无法读取目标文件")
					return
				}
				file = opened
				resolvedName = filepath.Base(resolved)
			}
		}
	}

	if file == nil && canPreviewExternalMarkdown(r) {
		resolved, allowed, resolveErr := resolveSafeExternalMarkdownFile(s.cfg.WorkspaceLoader.Denied, rawPath)
		if allowed {
			opened, err := os.Open(resolved)
			if err != nil {
				if os.IsNotExist(err) {
					writeError(w, http.StatusNotFound, "not_found", "文件不存在")
					return
				}
				writeError(w, http.StatusForbidden, "forbidden", "无法读取目标文件")
				return
			}
			file = opened
			resolvedName = filepath.Base(resolved)
		} else if os.IsNotExist(resolveErr) {
			writeError(w, http.StatusNotFound, "not_found", "文件不存在")
			return
		}
	}

	if file == nil {
		writeError(w, http.StatusForbidden, "forbidden", "文件路径不在允许的工作区范围内")
		return
	}
	defer func() { _ = file.Close() }()

	info, err := file.Stat()
	if err != nil || !info.Mode().IsRegular() {
		writeError(w, http.StatusNotFound, "not_found", "目标不是可读取的普通文件")
		return
	}
	if info.Size() > localmedia.MaxMediaBytes {
		writeError(w, http.StatusRequestEntityTooLarge, "file_too_large", "文件超过 50 MiB 限制")
		return
	}

	head := make([]byte, 512)
	n, _ := io.ReadFull(file, head)
	head = head[:n]
	if evidence && !strings.HasPrefix(http.DetectContentType(head), "image/") {
		writeError(w, 404, "not_found", "截图不存在")
		return
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		s.internalError(w, "seek workspace file", err)
		return
	}
	mimeType := detectUploadedMIME(head, resolvedName, "")
	if mimeType == "" {
		mimeType = "application/octet-stream"
	}

	forceDownload := r.URL.Query().Get("download") == "1" || !isSafeInlineMIME(mimeType)
	requestedWidth := 0
	if !forceDownload {
		if rawW := strings.TrimSpace(r.URL.Query().Get("w")); rawW != "" {
			if parsed, parseErr := strconv.Atoi(rawW); parseErr == nil && parsed > 0 {
				requestedWidth = localmedia.NormalizeThumbnailWidth(parsed)
			}
		}
	}

	etag := fmt.Sprintf(`"ws-%x-%x"`, info.ModTime().UnixNano(), info.Size())
	if requestedWidth > 0 {
		etag = fmt.Sprintf(`"ws-%x-%x-w%d"`, info.ModTime().UnixNano(), info.Size(), requestedWidth)
	}
	if r.Header.Get("If-None-Match") == etag {
		w.Header().Set("ETag", etag)
		w.Header().Set("Cache-Control", "private, no-cache")
		w.WriteHeader(http.StatusNotModified)
		return
	}

	var bodyReader io.Reader = file
	contentLength := info.Size()
	if requestedWidth > 0 {
		raw, readErr := io.ReadAll(io.LimitReader(file, localmedia.MaxMediaBytes+1))
		if readErr != nil {
			s.internalError(w, "read workspace image for thumbnail", readErr)
			return
		}
		if int64(len(raw)) > localmedia.MaxMediaBytes {
			writeError(w, http.StatusRequestEntityTooLarge, "file_too_large", "文件超过 50 MiB 限制")
			return
		}
		resizedBytes, outMIME, _, resized := localmedia.ResizeImageBytesContext(r.Context(), raw, mimeType, requestedWidth)
		if r.Context().Err() != nil {
			return
		}
		width, height := localmedia.ProbeImageDimensions(raw, mimeType)
		setImageVariant(w.Header(), resized, width, height)
		if resized {
			mimeType = outMIME
			bodyReader = bytes.NewReader(resizedBytes)
			contentLength = int64(len(resizedBytes))
		} else {
			bodyReader = bytes.NewReader(raw)
			contentLength = int64(len(raw))
		}
	}

	header := w.Header()
	header.Set("Content-Type", mimeType)
	header.Set("Content-Length", strconv.FormatInt(contentLength, 10))
	header.Set("ETag", etag)
	header.Set("Cache-Control", "private, no-cache")
	header.Set("Content-Security-Policy", "default-src 'none'; sandbox")

	if forceDownload {
		header.Set("Content-Disposition", mime.FormatMediaType("attachment", map[string]string{"filename": resolvedName}))
	}
	w.WriteHeader(http.StatusOK)
	if r.Method == http.MethodHead {
		return
	}
	_, _ = io.Copy(w, bodyReader)
}

func openSafeSubagentScreenshot(runDirs []string, rawPath string) (*os.File, string, bool, error) {
	cleaned := filepath.Clean(rawPath)
	if !filepath.IsAbs(cleaned) {
		return nil, "", false, nil
	}
	ext := strings.ToLower(filepath.Ext(cleaned))
	switch ext {
	case ".png", ".jpg", ".jpeg", ".webp", ".gif":
	default:
		return nil, "", false, nil
	}
	for _, root := range runDirs {
		if strings.TrimSpace(root) == "" {
			continue
		}
		candidates := []string{root}
		if evalRoot, err := filepath.EvalSymlinks(root); err == nil && evalRoot != root {
			candidates = append(candidates, evalRoot)
		}
		for _, r := range candidates {
			rel, err := filepath.Rel(r, cleaned)
			if err != nil || !filepath.IsLocal(rel) {
				continue
			}
			parts := strings.Split(filepath.ToSlash(rel), "/")
			if len(parts) != 4 || parts[2] != "screenshots" {
				continue
			}
			base := parts[3]
			if !strings.HasPrefix(base, "shot-") && !strings.HasPrefix(base, "crop-") {
				continue
			}
			f, openErr := os.OpenInRoot(r, rel)
			return f, base, true, openErr
		}
	}
	return nil, "", false, nil
}

func resolveDeniedDirs(denied []string) []string {
	resolvedDenied := make([]string, 0, len(denied))
	for _, dir := range denied {
		if r, err := filepath.EvalSymlinks(dir); err == nil {
			resolvedDenied = append(resolvedDenied, r)
		} else if abs, err2 := filepath.Abs(dir); err2 == nil {
			resolvedDenied = append(resolvedDenied, abs)
		}
	}
	return resolvedDenied
}

func isWithinAny(dirs []string, target string) bool {
	for _, d := range dirs {
		if workspace.Within(d, target) {
			return true
		}
	}
	return false
}

func canPreviewExternalMarkdown(r *http.Request) bool {
	if !manage(r) {
		return false
	}
	q := r.URL.Query()
	return !q.Has("token") && !q.Has("ticket")
}

func isMarkdownFilePath(path string) bool {
	switch strings.ToLower(filepath.Ext(strings.TrimSpace(path))) {
	case ".md", ".markdown", ".mdx":
		return true
	default:
		return false
	}
}

func resolveSafeExternalMarkdownFile(denied []string, rawPath string) (string, bool, error) {
	if strings.HasPrefix(rawPath, `\\`) || strings.HasPrefix(rawPath, "//") {
		return "", false, nil
	}
	cleaned := filepath.Clean(rawPath)
	if !filepath.IsAbs(cleaned) || strings.HasPrefix(cleaned, `\\`) || strings.HasPrefix(cleaned, "//") {
		return "", false, nil
	}
	if !isMarkdownFilePath(cleaned) {
		return "", false, nil
	}
	resolvedDenied := resolveDeniedDirs(denied)
	if workspace.HasSensitivePathSegment(cleaned) || isWithinAny(denied, cleaned) || isWithinAny(resolvedDenied, cleaned) {
		return "", false, nil
	}
	resolved, err := filepath.EvalSymlinks(cleaned)
	if err != nil {
		if os.IsNotExist(err) {
			return "", false, os.ErrNotExist
		}
		return "", false, nil
	}
	if strings.HasPrefix(resolved, `\\`) || strings.HasPrefix(resolved, "//") {
		return "", false, nil
	}
	if !isMarkdownFilePath(resolved) || workspace.HasSensitivePathSegment(resolved) || isWithinAny(resolvedDenied, resolved) {
		return "", false, nil
	}
	return resolved, true, nil
}

func resolveSafeWorkspaceFile(roots, denied []string, rawPath string) (string, bool) {
	cleaned := filepath.Clean(rawPath)
	candidates := make([]string, 0, len(roots)+1)
	if filepath.IsAbs(cleaned) {
		candidates = append(candidates, cleaned)
	} else {
		for _, root := range roots {
			candidates = append(candidates, filepath.Join(root, cleaned))
		}
	}

	resolvedRoots := make([]string, 0, len(roots))
	for _, root := range roots {
		if r, err := filepath.EvalSymlinks(root); err == nil {
			resolvedRoots = append(resolvedRoots, r)
		} else if abs, err2 := filepath.Abs(root); err2 == nil {
			resolvedRoots = append(resolvedRoots, abs)
		}
	}
	resolvedDenied := resolveDeniedDirs(denied)

	for _, candidate := range candidates {
		resolved, err := filepath.EvalSymlinks(candidate)
		if err != nil {
			continue
		}
		if !isWithinAny(resolvedRoots, resolved) {
			continue
		}
		if isWithinAny(resolvedDenied, resolved) {
			continue
		}
		return resolved, true
	}
	return "", false
}

func isSafeInlineMIME(mimeType string) bool {
	switch strings.ToLower(strings.TrimSpace(strings.Split(mimeType, ";")[0])) {
	case "image/jpeg", "image/png", "image/webp", "image/gif", "application/pdf":
		return true
	default:
		return false
	}
}
