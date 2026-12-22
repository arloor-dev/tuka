// Package localmedia stores user-attached images and documents on the local
// filesystem with SHA-256 content addressing and SQLite metadata indexing.
// Session events persist compact tuka-media://<sha256> URIs instead of raw
// binary blobs, and model providers resolve bytes on demand as data URIs.
package localmedia

import (
	"bytes"
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"image"
	_ "image/gif"
	_ "image/jpeg"
	_ "image/png"
	"io"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"sync"
	"time"

	_ "golang.org/x/image/webp"
)

const (
	// URIPrefix is the internal stable URI stored in ADK FileData parts.
	URIPrefix = "tuka-media://"
	// DisplayPathPrefix is the loopback HTTP path exposed to desktop clients.
	DisplayPathPrefix = "/api/chat/media/"
	// MaxMediaBytes caps a single stored media object (50 MiB).
	MaxMediaBytes = 50 << 20
)

var (
	// ErrNotFound reports that no local media object exists for the given ID.
	ErrNotFound = errors.New("local media object not found")
	// ErrInvalidID reports a malformed media identifier.
	ErrInvalidID = errors.New("invalid local media id")

	validSHA256 = regexp.MustCompile(`^[a-f0-9]{64}$`)
)

// Object describes one content-addressed media asset on disk.
type Object struct {
	ID           string    `json:"id"`
	URI          string    `json:"uri"`
	URL          string    `json:"url"`
	MIMEType     string    `json:"mimeType"`
	Size         int64     `json:"size"`
	Width        int       `json:"width,omitempty"`
	Height       int       `json:"height,omitempty"`
	OriginalName string    `json:"name,omitempty"`
	CreatedAt    time.Time `json:"createdAt"`
}

// Store persists blobs under <root>/blobs/<aa>/<sha256> and indexes metadata in SQLite.
type Store struct {
	reader *sql.DB
	root   string
	db     *sql.DB

	pdfMu    sync.Mutex
	pdfPages map[string]int
}

const createTableSQL = `CREATE TABLE IF NOT EXISTS tuka_media_objects (
	sha256 TEXT PRIMARY KEY,
	mime_type TEXT NOT NULL,
	size_bytes INTEGER NOT NULL,
	width INTEGER NOT NULL DEFAULT 0,
	height INTEGER NOT NULL DEFAULT 0,
	original_name TEXT NOT NULL DEFAULT '',
	created_at TEXT NOT NULL
)`

// Migrate creates the local media and remote image cache tables idempotently.
func Migrate(ctx context.Context, db *sql.DB) error {
	if db == nil {
		return fmt.Errorf("localmedia database handle is required")
	}
	if _, err := db.ExecContext(ctx, createTableSQL); err != nil {
		return fmt.Errorf("create tuka_media_objects table: %w", err)
	}
	if _, err := db.ExecContext(ctx, createRemoteCacheSQL); err != nil {
		return fmt.Errorf("create remote image cache table: %w", err)
	}
	return nil
}

// New initializes a local media store rooted at root using the shared SQLite db.
func New(ctx context.Context, root string, db *sql.DB) (*Store, error) {
	return NewWithReader(ctx, root, db, db)
}

func NewWithReader(ctx context.Context, root string, db, reader *sql.DB) (*Store, error) {
	if reader == nil {
		return nil, fmt.Errorf("reader is required")
	}
	root = strings.TrimSpace(root)
	if root == "" {
		return nil, fmt.Errorf("localmedia root directory is required")
	}
	if db == nil {
		return nil, fmt.Errorf("localmedia database handle is required")
	}
	absRoot, err := filepath.Abs(root)
	if err != nil {
		return nil, fmt.Errorf("resolve localmedia root: %w", err)
	}
	if err := os.MkdirAll(filepath.Join(absRoot, "blobs"), 0o700); err != nil {
		return nil, fmt.Errorf("create localmedia directory: %w", err)
	}
	if err := Migrate(ctx, db); err != nil {
		return nil, err
	}
	return &Store{reader: reader, root: absRoot, db: db}, nil
}

// Root returns the absolute media root directory.
func (s *Store) Root() string {
	if s == nil {
		return ""
	}
	return s.root
}

// URI builds the canonical internal URI for a content SHA-256.
func URI(id string) string {
	return URIPrefix + strings.ToLower(strings.TrimSpace(id))
}

// DisplayURL builds the local API display URL for a content SHA-256.
func DisplayURL(id string) string {
	return DisplayPathPrefix + strings.ToLower(strings.TrimSpace(id))
}

// ParseURI extracts the lowercase SHA-256 ID from a tuka-media://<id> URI.
func ParseURI(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if !strings.HasPrefix(trimmed, URIPrefix) {
		return "", false
	}
	id := strings.ToLower(strings.TrimPrefix(trimmed, URIPrefix))
	if !validSHA256.MatchString(id) {
		return "", false
	}
	return id, true
}

// ParseReference accepts either tuka-media://<id>, /api/chat/media/<id>, or a bare 64-hex ID.
func ParseReference(raw string) (string, bool) {
	trimmed := strings.TrimSpace(raw)
	if id, ok := ParseURI(trimmed); ok {
		return id, true
	}
	if strings.HasPrefix(trimmed, DisplayPathPrefix) {
		id := strings.ToLower(strings.TrimPrefix(trimmed, DisplayPathPrefix))
		if validSHA256.MatchString(id) {
			return id, true
		}
		return "", false
	}
	lower := strings.ToLower(trimmed)
	if validSHA256.MatchString(lower) {
		return lower, true
	}
	return "", false
}

// ToDisplayURL rewrites tuka-media://<id> to /api/chat/media/<id> and leaves other URLs unchanged.
func ToDisplayURL(raw string) string {
	if id, ok := ParseURI(raw); ok {
		return DisplayURL(id)
	}
	return raw
}

// Save stores bytes content-addressed by SHA-256 and records metadata in SQLite.
func (s *Store) Save(ctx context.Context, data []byte, mimeType, originalName string) (Object, error) {
	if len(data) == 0 {
		return Object{}, fmt.Errorf("media payload is empty")
	}
	if len(data) > MaxMediaBytes {
		return Object{}, fmt.Errorf("media payload exceeds %d bytes", MaxMediaBytes)
	}
	mimeType = strings.TrimSpace(mimeType)
	if mimeType == "" {
		mimeType = "application/octet-stream"
	}
	originalName = strings.TrimSpace(originalName)
	if len(originalName) > 240 {
		originalName = originalName[:240]
	}

	sum := sha256.Sum256(data)
	id := hex.EncodeToString(sum[:])

	width, height := 0, 0
	if strings.HasPrefix(strings.ToLower(mimeType), "image/") {
		width, height = ProbeImageDimensions(data, mimeType)
	}

	blobPath := s.blobPath(id)
	if _, err := os.Stat(blobPath); errors.Is(err, os.ErrNotExist) {
		if err := writeAtomic(blobPath, data); err != nil {
			return Object{}, fmt.Errorf("write local media blob: %w", err)
		}
	} else if err != nil {
		return Object{}, fmt.Errorf("stat local media blob: %w", err)
	}

	now := time.Now().UTC()
	_, err := s.db.ExecContext(ctx, `
		INSERT OR IGNORE INTO tuka_media_objects
			(sha256, mime_type, size_bytes, width, height, original_name, created_at)
		VALUES (?, ?, ?, ?, ?, ?, ?)`,
		id, mimeType, int64(len(data)), width, height, originalName, now.Format(time.RFC3339Nano),
	)
	if err != nil {
		return Object{}, fmt.Errorf("index local media object: %w", err)
	}
	obj, err := s.Stat(ctx, id)
	if err != nil {
		return Object{}, err
	}
	if originalName != "" {
		obj.OriginalName = originalName
	}
	return obj, nil
}

// Stat returns metadata for one stored media object.
func (s *Store) Stat(ctx context.Context, ref string) (Object, error) {
	id, ok := ParseReference(ref)
	if !ok {
		return Object{}, ErrInvalidID
	}
	var obj Object
	var createdAt string
	err := s.reader.QueryRowContext(ctx, `
		SELECT sha256, mime_type, size_bytes, width, height, original_name, created_at
		FROM tuka_media_objects
		WHERE sha256 = ?`, id,
	).Scan(&obj.ID, &obj.MIMEType, &obj.Size, &obj.Width, &obj.Height, &obj.OriginalName, &createdAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Object{}, ErrNotFound
	}
	if err != nil {
		return Object{}, fmt.Errorf("load local media metadata: %w", err)
	}
	if parsed, parseErr := time.Parse(time.RFC3339Nano, createdAt); parseErr == nil {
		obj.CreatedAt = parsed.UTC()
	}
	obj.URI = URI(obj.ID)
	obj.URL = DisplayURL(obj.ID)
	return obj, nil
}

// Dimensions returns the pixel width and height for a stored image object.
// Fast path reads the indexed SQLite row; if a legacy row has zero dimensions,
// it probes only the image header on disk and backfills SQLite.
func (s *Store) Dimensions(ctx context.Context, ref string) (int, int, bool) {
	if s == nil || s.db == nil {
		return 0, 0, false
	}
	id, ok := ParseReference(ref)
	if !ok {
		return 0, 0, false
	}
	var width, height int
	err := s.reader.QueryRowContext(ctx, `
		SELECT width, height
		FROM tuka_media_objects
		WHERE sha256 = ?`, id,
	).Scan(&width, &height)
	if err != nil {
		return 0, 0, false
	}
	if width > 0 && height > 0 {
		return width, height, true
	}
	return s.probeDimensions(ctx, id)
}

// LookupDimensions fills a de-duplicated set of SHA-256 IDs. Close each read
// before probing legacy blobs: their backfill needs the writer connection.
func (s *Store) LookupDimensions(ctx context.Context, dims map[string][2]int) {
	args := make([]any, 0, len(dims))
	for id := range dims {
		args = append(args, id)
	}
	for batch := range slices.Chunk(args, 256) {
		rows, err := s.reader.QueryContext(ctx, `SELECT sha256,width,height FROM tuka_media_objects WHERE sha256 IN (?`+strings.Repeat(",?", len(batch)-1)+`)`, batch...)
		if err != nil {
			return
		}
		var legacy []string
		for rows.Next() {
			var id string
			var w, h int
			if err := rows.Scan(&id, &w, &h); err != nil {
				continue
			}
			if w > 0 && h > 0 {
				dims[id] = [2]int{w, h}
			} else {
				legacy = append(legacy, id)
			}
		}
		rows.Close()
		for _, id := range legacy {
			if ctx.Err() != nil {
				return
			}
			w, h, _ := s.probeDimensions(ctx, id)
			dims[id] = [2]int{w, h}
		}
	}
}

func (s *Store) probeDimensions(ctx context.Context, id string) (int, int, bool) {
	f, err := os.Open(s.blobPath(id))
	if err != nil {
		return 0, 0, false
	}
	defer func() { _ = f.Close() }()
	// Keep only the bounded header for EXIF; never read full image payloads on replay.
	var header bytes.Buffer
	cfg, format, err := image.DecodeConfig(io.TeeReader(io.LimitReader(f, 1<<20), &header))
	if err != nil || cfg.Width <= 0 || cfg.Height <= 0 {
		return 0, 0, false
	}
	if format == "jpeg" && jpegOrientation(header.Bytes()) >= 5 {
		cfg.Width, cfg.Height = cfg.Height, cfg.Width
	}
	_, _ = s.db.ExecContext(ctx, `
		UPDATE tuka_media_objects
		SET width = ?, height = ?
		WHERE sha256 = ? AND (width = 0 OR height = 0)`,
		cfg.Width, cfg.Height, id,
	)
	return cfg.Width, cfg.Height, true
}

// Open opens a stored media blob for streaming along with its metadata.
func (s *Store) Open(ctx context.Context, ref string) (io.ReadCloser, Object, error) {
	obj, err := s.Stat(ctx, ref)
	if err != nil {
		return nil, Object{}, err
	}
	file, err := s.openBlob(obj.ID)
	return file, obj, err
}

func (s *Store) openBlob(id string) (io.ReadCloser, error) {
	file, err := os.Open(s.blobPath(id))
	if errors.Is(err, os.ErrNotExist) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, fmt.Errorf("open local media blob: %w", err)
	}
	return file, nil
}

// ReadBytes loads a stored media blob into memory.
func (s *Store) ReadBytes(ctx context.Context, ref string) ([]byte, Object, error) {
	reader, obj, err := s.Open(ctx, ref)
	if err != nil {
		return nil, Object{}, err
	}
	defer func() { _ = reader.Close() }()
	data, err := io.ReadAll(io.LimitReader(reader, MaxMediaBytes+1))
	if err != nil {
		return nil, Object{}, fmt.Errorf("read local media blob: %w", err)
	}
	if len(data) > MaxMediaBytes {
		return nil, Object{}, fmt.Errorf("local media blob exceeds limit")
	}
	return data, obj, nil
}

// ReadByURI resolves a tuka-media://<id> or /api/chat/media/<id> reference into raw bytes and MIME type.
func (s *Store) ReadByURI(ctx context.Context, rawURI string) ([]byte, string, error) {
	data, obj, err := s.ReadBytes(ctx, rawURI)
	if err != nil {
		return nil, "", err
	}
	return data, obj.MIMEType, nil
}

func (s *Store) blobPath(id string) string {
	return filepath.Join(s.root, "blobs", id[:2], id)
}

func writeAtomic(target string, data []byte) error {
	dir := filepath.Dir(target)
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return err
	}
	tmp, err := os.CreateTemp(dir, ".tuka-media-*")
	if err != nil {
		return err
	}
	tmpPath := tmp.Name()
	if _, err := tmp.Write(data); err != nil {
		_ = tmp.Close()
		_ = os.Remove(tmpPath)
		return err
	}
	if err := tmp.Close(); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	if err := os.Chmod(tmpPath, 0o600); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	if err := os.Rename(tmpPath, target); err != nil {
		_ = os.Remove(tmpPath)
		return err
	}
	return nil
}
