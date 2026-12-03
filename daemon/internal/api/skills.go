package api

import (
	"errors"
	"io"
	"mime"
	"net/http"
	"regexp"
	"strings"
	"time"

	"github.com/arloor/tuka/daemon/internal/userskill"
)

// maxSkillUploadBytes bounds one whole multipart skill submission. Parts are
// buffered in memory, so this is a bit above one 50 MiB resource plus SKILL.md.
const maxSkillUploadBytes = 52 << 20

var skillNamePattern = regexp.MustCompile(`^[a-z0-9]+(?:-[a-z0-9]+)*$`)

// SkillMetadataView is the list projection for local custom skills.
type SkillMetadataView struct {
	Name          string `json:"name"`
	Description   string `json:"description"`
	License       string `json:"license,omitempty"`
	Compatibility string `json:"compatibility,omitempty"`
	Directory     string `json:"directory,omitempty"`
	ResourceCount int    `json:"resourceCount"`
	CreatedAt     string `json:"createdAt"`
	UpdatedAt     string `json:"updatedAt"`
}

// SkillResourceView describes one local auxiliary file inside a skill.
type SkillResourceView struct {
	Path        string `json:"path"`
	LocalPath   string `json:"localPath,omitempty"`
	Size        int64  `json:"size"`
	ContentType string `json:"contentType"`
	SHA256      string `json:"sha256"`
}

// SkillDetailView is the full skill projection returned by get/create/update.
type SkillDetailView struct {
	SkillMetadataView
	Metadata     map[string]string   `json:"metadata,omitempty"`
	AllowedTools []string            `json:"allowedTools,omitempty"`
	Instructions string              `json:"instructions"`
	RawSkillMD   string              `json:"rawSkillMd,omitempty"`
	Resources    []SkillResourceView `json:"resources"`
}

func skillMetadataView(record userskill.Skill) SkillMetadataView {
	return SkillMetadataView{
		Name:          record.Frontmatter.Name,
		Description:   record.Frontmatter.Description,
		License:       record.Frontmatter.License,
		Compatibility: record.Frontmatter.Compatibility,
		Directory:     record.Directory,
		ResourceCount: len(record.Resources),
		CreatedAt:     record.CreatedAt.UTC().Format(time.RFC3339Nano),
		UpdatedAt:     record.UpdatedAt.UTC().Format(time.RFC3339Nano),
	}
}

func skillDetailView(record userskill.Skill) SkillDetailView {
	resources := make([]SkillResourceView, 0, len(record.Resources))
	for _, resource := range record.Resources {
		resources = append(resources, SkillResourceView{
			Path:        resource.Path,
			LocalPath:   resource.LocalPath,
			Size:        resource.Size,
			ContentType: resource.ContentType,
			SHA256:      resource.SHA256,
		})
	}
	return SkillDetailView{
		SkillMetadataView: skillMetadataView(record),
		Metadata:          record.Frontmatter.Metadata,
		AllowedTools:      record.Frontmatter.AllowedTools,
		Instructions:      record.Instructions,
		RawSkillMD:        record.RawSkillMD,
		Resources:         resources,
	}
}

// skillsEnabled reports whether user skill management is configured; when
// TUKE_MYSQL_DSN is absent the endpoints answer 503 instead of 404 so clients
// can distinguish "feature off" from "wrong path".
func (s *Server) skillsEnabled(w http.ResponseWriter) bool {
	if s.cfg.Skills == nil {
		writeError(w, http.StatusServiceUnavailable, "unavailable", "自定义技能功能未启用")
		return false
	}
	return true
}

func (s *Server) skillName(w http.ResponseWriter, request *http.Request) (string, bool) {
	name := request.PathValue("name")
	if len(name) > 64 || !skillNamePattern.MatchString(name) {
		writeError(w, http.StatusNotFound, "not_found", "技能不存在")
		return "", false
	}
	return name, true
}

func (s *Server) listSkills(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.skillsEnabled(w) {
		return
	}
	records, err := s.cfg.Skills.List(request.Context(), userID)
	if err != nil {
		s.internalError(w, "list user skills", err)
		return
	}
	views := make([]SkillMetadataView, 0, len(records))
	for _, record := range records {
		views = append(views, skillMetadataView(record))
	}
	writeJSON(w, http.StatusOK, map[string]any{"skills": views})
}

func (s *Server) getSkill(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.skillsEnabled(w) {
		return
	}
	name, ok := s.skillName(w, request)
	if !ok {
		return
	}
	record, err := s.cfg.Skills.Get(request.Context(), userID, name)
	if err != nil {
		s.writeSkillError(w, "get user skill", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"skill": skillDetailView(record)})
}

func (s *Server) createSkill(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.skillsEnabled(w) {
		return
	}
	upload, ok := s.parseSkillUpload(w, request)
	if !ok {
		return
	}
	record, err := s.cfg.Skills.Create(request.Context(), userID, upload)
	if err != nil {
		s.writeSkillError(w, "create user skill", err)
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{"skill": skillDetailView(record)})
}

func (s *Server) updateSkill(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.skillsEnabled(w) {
		return
	}
	name, ok := s.skillName(w, request)
	if !ok {
		return
	}
	upload, ok := s.parseSkillUpload(w, request)
	if !ok {
		return
	}
	record, err := s.cfg.Skills.Update(request.Context(), userID, name, upload)
	if err != nil {
		s.writeSkillError(w, "update user skill", err)
		return
	}
	writeJSON(w, http.StatusOK, map[string]any{"skill": skillDetailView(record)})
}

func (s *Server) deleteSkill(w http.ResponseWriter, request *http.Request) {
	userID, ok := s.userID(w, request)
	if !ok || !s.skillsEnabled(w) {
		return
	}
	name, ok := s.skillName(w, request)
	if !ok {
		return
	}
	if err := s.cfg.Skills.Delete(request.Context(), userID, name); err != nil {
		s.writeSkillError(w, "delete user skill", err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// parseSkillUpload reads a multipart submission where each part's form name
// is the skill-relative file path: exactly one "SKILL.md" plus optional
// resources under scripts/, references/, or assets/. Parts are buffered in
// memory so validation completes before anything reaches media-gateway.
func (s *Server) parseSkillUpload(w http.ResponseWriter, request *http.Request) (userskill.Upload, bool) {
	contentType, _, err := mime.ParseMediaType(request.Header.Get("Content-Type"))
	if err != nil || contentType != "multipart/form-data" {
		writeError(w, http.StatusBadRequest, "invalid_argument", "请求必须是 multipart/form-data")
		return userskill.Upload{}, false
	}
	request.Body = http.MaxBytesReader(w, request.Body, maxSkillUploadBytes)
	reader, err := request.MultipartReader()
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid_argument", "multipart 请求格式无效")
		return userskill.Upload{}, false
	}
	var upload userskill.Upload
	for {
		part, err := reader.NextPart()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "multipart 请求解析失败，可能超过大小上限")
			return userskill.Upload{}, false
		}
		partName := strings.TrimSpace(part.FormName())
		content, err := io.ReadAll(io.LimitReader(part, userskill.MaxResourceBytes+1))
		_ = part.Close()
		if err != nil {
			writeError(w, http.StatusBadRequest, "invalid_argument", "multipart 请求解析失败，可能超过大小上限")
			return userskill.Upload{}, false
		}
		if partName == "SKILL.md" {
			if upload.SkillMD != nil {
				writeError(w, http.StatusBadRequest, "invalid_argument", "SKILL.md 只能提交一份")
				return userskill.Upload{}, false
			}
			upload.SkillMD = content
			continue
		}
		upload.Resources = append(upload.Resources, userskill.UploadFile{Path: partName, Content: content})
	}
	return upload, true
}

func (s *Server) writeSkillError(w http.ResponseWriter, operation string, err error) {
	switch {
	case userskill.IsValidationError(err):
		writeError(w, http.StatusBadRequest, "invalid_argument", err.Error())
	case errors.Is(err, userskill.ErrNotFound):
		writeError(w, http.StatusNotFound, "not_found", "技能不存在")
	case errors.Is(err, userskill.ErrAlreadyExists):
		writeError(w, http.StatusConflict, "already_exists", "同名技能已存在")
	default:
		s.internalError(w, operation, err)
	}
}
