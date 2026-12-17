package work

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"io/fs"
	"math"
	"path/filepath"
	"slices"
	"strconv"
	"strings"

	"github.com/google/uuid"
	"google.golang.org/adk/v2/artifact"
	"google.golang.org/genai"
)

// ArtifactService owns plan versions, not conversation visibility. The latter
// requires a matching persisted tool response and ArtifactDelta (catalog.go).
type ArtifactService struct {
	dir         string
	db, reader  *sql.DB
	fallback    artifact.Service
	pauseWrites bool
}

var _ artifact.Service = (*ArtifactService)(nil)

const planPrefix = "tuka-plan-"
const artifactKey = `app_name=? AND user_id=? AND session_id=? AND file_name=?`

var errWritesPaused = errors.New("工作产物写入已暂停，仍可读取已保存的方案")
var errArtifactModified = errors.New("artifact externally modified")
var errInvalidArtifact = errors.New("invalid artifact request")

func NewArtifactService(ctx context.Context, dir string, db, reader *sql.DB, fallback artifact.Service, pauseWrites bool) (*ArtifactService, error) {
	if !filepath.IsAbs(dir) || db == nil || reader == nil || fallback == nil {
		return nil, errInvalidArtifact
	}
	_, err := db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS tuka_artifact_versions (
		app_name TEXT NOT NULL, user_id TEXT NOT NULL, session_id TEXT NOT NULL, file_name TEXT NOT NULL,
		version INTEGER NOT NULL CHECK(version BETWEEN 0 AND 2147483647),
		status TEXT NOT NULL CHECK(status IN ('reserved','stored','deleted')),
		metadata TEXT, created_at DATETIME NOT NULL DEFAULT CURRENT_TIMESTAMP,
		PRIMARY KEY(app_name,user_id,session_id,file_name,version)
	) WITHOUT ROWID`)
	if err != nil {
		return nil, fmt.Errorf("initialize artifact versions: %w", err)
	}
	return &ArtifactService{dir: dir, db: db, reader: reader, fallback: fallback, pauseWrites: pauseWrites}, nil
}

func (s *ArtifactService) Files(app, user, sid string, allowPath bool) Files {
	f := NewFiles(s.dir, app, user, allowPath)
	f.service = s
	f.sid = sid
	return f
}

func planName(id string) string { return planPrefix + id + ".md" }

// Invalid variants of a reserved name must never fall through to a shared
// user namespace or to another provider.
func planID(name string, rev *int64) (string, error) {
	if rev != nil && *rev < 0 {
		return "", errInvalidArtifact
	}
	if !strings.HasPrefix(strings.TrimPrefix(strings.ToLower(name), "user:"), planPrefix) {
		return "", nil
	}
	id, err := uuid.Parse(strings.TrimSuffix(strings.TrimPrefix(name, planPrefix), ".md"))
	if err != nil || name != planName(id.String()) {
		return "", errInvalidArtifact
	}
	return id.String(), nil
}

type saveKey struct{}
type planSave struct {
	app, user, sid string
	doc            Document
	// Highest authorized historical reference, including files lost externally.
	floor int64
}

// On first adoption include withdrawn legacy versions and recovery sidecars.
// Never enumerate other document directories or treat these as permissions.
func (f Files) legacyMax(id string, floor int64) (int64, error) {
	root, err := f.open(id, true)
	if err != nil {
		return 0, errArtifactUnavailable
	}
	defer root.Close()
	entries, err := fs.ReadDir(root.FS(), ".")
	if err != nil {
		return 0, errArtifactUnavailable
	}
	for _, e := range entries {
		tail, ok := strings.CutPrefix(e.Name(), "implementation_plan-v")
		if !ok {
			continue
		}
		digits, key, ok := strings.Cut(tail, "-")
		key = strings.TrimSuffix(key, ".json")
		n, err := strconv.ParseInt(digits, 10, 32)
		if !ok || err != nil || n < 0 || !strings.HasSuffix(key, ".md") || uuid.Validate(strings.TrimSuffix(key, ".md")) != nil {
			return 0, errors.New("无法核实历史文档版本，请检查版本目录")
		}
		floor = max(floor, n)
	}
	return floor, nil
}

func (s *ArtifactService) Save(ctx context.Context, r *artifact.SaveRequest) (*artifact.SaveResponse, error) {
	if r == nil || r.Validate() != nil {
		return nil, errInvalidArtifact
	}
	id, err := planID(r.FileName, nil)
	if err != nil {
		return nil, err
	}
	if id == "" {
		return s.fallback.Save(ctx, r)
	}
	if s.pauseWrites {
		return nil, errWritesPaused
	}
	w, ok := ctx.Value(saveKey{}).(planSave)
	if !ok || w.doc.ID != id || w.app != r.AppName || w.user != r.UserID || w.sid != r.SessionID ||
		w.doc.Content != r.Part.Text || r.Part.InlineData != nil || w.doc.Type != "implementation_plan" || !validDocument(w.doc) {
		return nil, errInvalidArtifact
	}
	f := s.Files(w.app, w.user, w.sid, false)
	var indexed bool
	if err = s.reader.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM tuka_artifact_versions WHERE `+artifactKey+`)`, w.app, w.user, w.sid, r.FileName).Scan(&indexed); err != nil {
		return nil, err
	}
	floor := w.floor
	if !indexed {
		floor, err = f.legacyMax(id, floor)
		if err != nil {
			return nil, err
		}
	}
	// SQLite executes the allocation as a single write statement, including
	// tombstones and failed reservations. Never hold the writer across fsync.
	var rev int64
	err = s.db.QueryRowContext(ctx, `INSERT INTO tuka_artifact_versions(app_name,user_id,session_id,file_name,version,status)
		SELECT ?, ?, ?, ?, previous+1, 'reserved' FROM (
			SELECT max(?, coalesce(max(version), -1)) AS previous FROM tuka_artifact_versions WHERE `+artifactKey+`
		) WHERE previous < ? RETURNING version`,
		w.app, w.user, w.sid, r.FileName, floor, w.app, w.user, w.sid, r.FileName, math.MaxInt32).Scan(&rev)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, errors.New("artifact version limit reached")
	}
	if err != nil {
		return nil, fmt.Errorf("reserve artifact: %w", err)
	}
	v, err := f.stage(id, rev, w.doc)
	if err != nil {
		return nil, errArtifactUnavailable
	}
	meta, err := json.Marshal(v)
	if err != nil {
		return nil, err
	}
	result, err := s.db.ExecContext(ctx, `UPDATE tuka_artifact_versions SET metadata=?, status='stored' WHERE `+artifactKey+` AND version=? AND status='reserved'`, string(meta), w.app, w.user, w.sid, r.FileName, rev)
	if err != nil {
		return nil, err
	}
	if n, err := result.RowsAffected(); err != nil || n != 1 {
		return nil, errArtifactUnavailable
	}
	return &artifact.SaveResponse{Version: rev}, nil
}

func (s *ArtifactService) version(ctx context.Context, app, user, sid, name string, rev *int64) (version, error) {
	var raw string
	var n int64
	err := s.reader.QueryRowContext(ctx, `SELECT version, metadata FROM tuka_artifact_versions
		WHERE `+artifactKey+` AND status='stored' AND (? IS NULL OR version=?)
		ORDER BY version DESC LIMIT 1`, app, user, sid, name, rev, rev).Scan(&n, &raw)
	if errors.Is(err, sql.ErrNoRows) {
		return version{}, fmt.Errorf("artifact: %w", fs.ErrNotExist)
	}
	if err != nil {
		return version{}, err
	}
	var v version
	if json.Unmarshal([]byte(raw), &v) != nil || planName(v.ID) != name || n != v.Revision {
		return version{}, errArtifactUnavailable
	}
	return v, nil
}

func (s *ArtifactService) Load(ctx context.Context, r *artifact.LoadRequest) (*artifact.LoadResponse, error) {
	if r == nil || r.Validate() != nil {
		return nil, errInvalidArtifact
	}
	id, err := planID(r.FileName, r.Version)
	if err != nil {
		return nil, err
	}
	if id == "" {
		return s.fallback.Load(ctx, r)
	}
	v, err := s.version(ctx, r.AppName, r.UserID, r.SessionID, r.FileName, r.Version)
	if err != nil {
		return nil, err
	}
	data, err := s.Files(r.AppName, r.UserID, r.SessionID, false).read(v)
	if err != nil {
		return nil, err
	}
	if data.Modified {
		return nil, errArtifactModified
	}
	return &artifact.LoadResponse{Part: genai.NewPartFromText(data.Content)}, nil
}

func (s *ArtifactService) GetArtifactVersion(ctx context.Context, r *artifact.GetArtifactVersionRequest) (*artifact.GetArtifactVersionResponse, error) {
	if r == nil || r.Validate() != nil {
		return nil, errInvalidArtifact
	}
	id, err := planID(r.FileName, r.Version)
	if err != nil {
		return nil, err
	}
	if id == "" {
		return s.fallback.GetArtifactVersion(ctx, r)
	}
	v, err := s.version(ctx, r.AppName, r.UserID, r.SessionID, r.FileName, r.Version)
	if err != nil {
		return nil, err
	}
	scope := digest([]byte(r.AppName + "\x00" + r.UserID + "\x00" + r.SessionID))
	return &artifact.GetArtifactVersionResponse{ArtifactVersion: &artifact.ArtifactVersion{
		Version:      v.Revision,
		CanonicalURI: fmt.Sprintf("tuka://artifact/%s/%s/%d", scope, id, v.Revision),
		CreateTime:   v.Created,
		MimeType:     "text/markdown",
		CustomMetadata: map[string]any{
			"artifact_id": id, "title": v.Title, "summary": v.Summary, "type": v.Type,
			"file": v.File, "sha256": v.Hash, "header": strconv.Itoa(v.Header), "source": v.Source,
		},
	}}, nil
}

func (s *ArtifactService) Delete(ctx context.Context, r *artifact.DeleteRequest) error {
	if r == nil || r.Validate() != nil {
		return errInvalidArtifact
	}
	id, err := planID(r.FileName, r.Version)
	if err != nil {
		return err
	}
	if id == "" {
		return s.fallback.Delete(ctx, r)
	}
	if s.pauseWrites {
		return errWritesPaused
	}
	result, err := s.db.ExecContext(ctx, `UPDATE tuka_artifact_versions SET status='deleted' WHERE `+artifactKey+` AND status!='deleted' AND (? IS NULL OR version=?)`, r.AppName, r.UserID, r.SessionID, r.FileName, r.Version, r.Version)
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err == nil && n == 0 {
		return fmt.Errorf("artifact: %w", fs.ErrNotExist)
	}
	return err
}

func (s *ArtifactService) Versions(ctx context.Context, r *artifact.VersionsRequest) (*artifact.VersionsResponse, error) {
	if r == nil || r.Validate() != nil {
		return nil, errInvalidArtifact
	}
	id, err := planID(r.FileName, nil)
	if err != nil {
		return nil, err
	}
	if id == "" {
		return s.fallback.Versions(ctx, r)
	}
	rows, err := s.reader.QueryContext(ctx, `SELECT version FROM tuka_artifact_versions WHERE `+artifactKey+` AND status='stored' ORDER BY version`, r.AppName, r.UserID, r.SessionID, r.FileName)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := &artifact.VersionsResponse{}
	for rows.Next() {
		var n int64
		if err := rows.Scan(&n); err != nil {
			return nil, err
		}
		out.Versions = append(out.Versions, n)
	}
	return out, rows.Err()
}

func (s *ArtifactService) List(ctx context.Context, r *artifact.ListRequest) (*artifact.ListResponse, error) {
	if r == nil || r.Validate() != nil {
		return nil, errInvalidArtifact
	}
	out, err := s.fallback.List(ctx, r)
	if err != nil {
		return nil, err
	}
	rows, err := s.reader.QueryContext(ctx, `SELECT DISTINCT file_name FROM tuka_artifact_versions WHERE app_name=? AND user_id=? AND session_id=? AND status='stored'`, r.AppName, r.UserID, r.SessionID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	for rows.Next() {
		var name string
		if err := rows.Scan(&name); err != nil {
			return nil, err
		}
		out.FileNames = append(out.FileNames, name)
	}
	slices.Sort(out.FileNames)
	out.FileNames = slices.Compact(out.FileNames)
	return out, rows.Err()
}
