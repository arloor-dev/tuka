package localmedia

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"fmt"
	"image"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"golang.org/x/sync/singleflight"
)

const (
	MaxRemoteCacheBytes   = 256 << 20
	MaxRemoteCacheEntries = 2000
	RemoteCacheTTL        = 14 * 24 * time.Hour
	remoteAccessInterval  = 5 * time.Minute
	remoteCacheTimeFormat = "2006-01-02T15:04:05.000000000Z"
)

const createRemoteCacheSQL = `CREATE TABLE IF NOT EXISTS tuka_remote_image_cache (
	url_hash TEXT PRIMARY KEY,
	url TEXT NOT NULL,
	mime_type TEXT NOT NULL,
	size_bytes INTEGER NOT NULL,
	width INTEGER NOT NULL DEFAULT 0,
	height INTEGER NOT NULL DEFAULT 0,
	content_sha256 TEXT NOT NULL DEFAULT '',
	fetched_at TEXT NOT NULL,
	last_accessed_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_tuka_remote_image_cache_lru
	ON tuka_remote_image_cache(last_accessed_at);`

type ImageDimension struct {
	Width  int `json:"width"`
	Height int `json:"height"`
}

type CachedRemoteImage struct {
	Thumbnail bool
	Data      []byte
	MIMEType  string
	ETag      string
	Width     int
	Height    int
}

type remoteOriginal struct {
	data     []byte
	mimeType string
	sha      string
	width    int
	height   int
}

// RemoteImageCache persists validated upstream images and derived thumbnails.
// The store's separate media-object directory is unaffected by its capacity limits.
type RemoteImageCache struct {
	store       *Store
	upstream    func(context.Context, string) ([]byte, string, error)
	maxBytes    int64
	maxEntries  int
	ttl         time.Duration
	flight      singleflight.Group
	diskMu      sync.Mutex
	thumbMemory *thumbnailMemoryLimiter
}

func NewRemoteImageCache(store *Store, upstream func(context.Context, string) ([]byte, string, error)) *RemoteImageCache {
	return &RemoteImageCache{
		store: store, upstream: upstream,
		maxBytes: MaxRemoteCacheBytes, maxEntries: MaxRemoteCacheEntries, ttl: RemoteCacheTTL,
		thumbMemory: defaultThumbnailLimiter,
	}
}

func (c *RemoteImageCache) FetchImage(ctx context.Context, rawURL string) ([]byte, string, error) {
	result, err := c.FetchImageVariant(ctx, rawURL, 0)
	return result.Data, result.MIMEType, err
}

func (c *RemoteImageCache) FetchImageVariant(ctx context.Context, rawURL string, requestedWidth int) (CachedRemoteImage, error) {
	hash := fmt.Sprintf("%x", sha256.Sum256([]byte(rawURL)))
	result := c.flight.DoChan(hash, func() (any, error) {
		// One disconnected caller must not cancel the shared fetch for all callers.
		fetchCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 30*time.Second)
		defer cancel()
		return c.fetchOriginal(fetchCtx, hash, rawURL)
	})
	select {
	case <-ctx.Done():
		return CachedRemoteImage{}, ctx.Err()
	case fetched := <-result:
		if fetched.Err != nil {
			return CachedRemoteImage{}, fetched.Err
		}
		original := fetched.Val.(remoteOriginal)
		bucket := NormalizeThumbnailWidth(requestedWidth)
		if bucket == 0 || !isThumbnailableMIME(original.mimeType) ||
			(original.width > 0 && original.height > 0 && max(original.width, original.height) <= bucket) {
			return original.variant(original.data, original.mimeType, 0), nil
		}
		key := fmt.Sprintf("%s/%s/w%d", hash, original.sha, bucket)
		variant := c.flight.DoChan(key, func() (any, error) {
			thumbCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), 30*time.Second)
			defer cancel()
			return c.thumbnail(thumbCtx, hash, original, bucket), nil
		})
		select {
		case <-ctx.Done():
			return CachedRemoteImage{}, ctx.Err()
		case resized := <-variant:
			return resized.Val.(CachedRemoteImage), nil
		}
	}
}

func (original remoteOriginal) variant(data []byte, mimeType string, bucket int) CachedRemoteImage {
	return CachedRemoteImage{
		Data: data, MIMEType: mimeType, ETag: fmt.Sprintf("\"%.16s-w%d\"", original.sha, bucket),
		Width: original.width, Height: original.height, Thumbnail: bucket > 0,
	}
}

// RemoteImageVariant builds a response for fetchers that do not have a disk cache.
func RemoteImageVariant(data []byte, mimeType string, requestedWidth int) CachedRemoteImage {
	width, height := ProbeImageDimensions(data, mimeType)
	original := remoteOriginal{data, mimeType, fmt.Sprintf("%x", sha256.Sum256(data)), width, height}
	resized, outMIME, bucket, _ := ResizeImageBytes(data, mimeType, requestedWidth)
	return original.variant(resized, outMIME, bucket)
}

func (c *RemoteImageCache) fetchOriginal(ctx context.Context, hash, rawURL string) (remoteOriginal, error) {
	path := c.originalPath(hash)
	c.diskMu.Lock()
	var old remoteOriginal
	var fetchedAt, accessedAt string
	if err := c.store.db.QueryRowContext(ctx, `SELECT mime_type, width, height, content_sha256, fetched_at, last_accessed_at
		FROM tuka_remote_image_cache WHERE url_hash = ?`, hash).
		Scan(&old.mimeType, &old.width, &old.height, &old.sha, &fetchedAt, &accessedAt); err == nil {
		old.data, _ = os.ReadFile(path)
	}
	fetched, _ := time.Parse(remoteCacheTimeFormat, fetchedAt)
	if len(old.data) > 0 && time.Since(fetched) < c.ttl {
		c.touch(ctx, hash, accessedAt)
		c.diskMu.Unlock()
		return old, nil
	}
	c.diskMu.Unlock()

	data, mimeType, err := c.upstream(ctx, rawURL)
	if err != nil {
		if len(old.data) == 0 {
			return remoteOriginal{}, err
		}
		touchCtx, cancel := context.WithTimeout(context.WithoutCancel(ctx), time.Second)
		defer cancel()
		c.diskMu.Lock()
		c.touch(touchCtx, hash, accessedAt)
		c.diskMu.Unlock()
		return old, nil
	}
	width, height := ProbeImageDimensions(data, mimeType)
	original := remoteOriginal{data, mimeType, fmt.Sprintf("%x", sha256.Sum256(data)), width, height}
	if int64(len(data)) > c.maxBytes || c.maxEntries < 1 {
		return original, nil
	}
	c.diskMu.Lock()
	defer c.diskMu.Unlock()
	if err := writeAtomic(path, data); err != nil {
		return original, nil
	}
	now := time.Now().UTC().Format(remoteCacheTimeFormat)
	_, err = c.store.db.ExecContext(ctx, `INSERT INTO tuka_remote_image_cache
		(url_hash, url, mime_type, size_bytes, width, height, content_sha256, fetched_at, last_accessed_at)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(url_hash) DO UPDATE SET
		mime_type=excluded.mime_type, width=excluded.width, height=excluded.height,
		size_bytes=CASE WHEN content_sha256=excluded.content_sha256 THEN size_bytes ELSE excluded.size_bytes END,
		content_sha256=excluded.content_sha256, fetched_at=excluded.fetched_at, last_accessed_at=excluded.last_accessed_at`,
		hash, rawURL, mimeType, len(data), width, height, original.sha, now, now)
	if err != nil {
		if len(old.data) == 0 || writeAtomic(path, old.data) != nil {
			_ = os.Remove(path)
		}
		return original, nil
	}
	if old.sha != original.sha {
		c.removeThumbnails(hash)
	}
	c.evict(ctx)
	return original, nil
}

func (c *RemoteImageCache) touch(ctx context.Context, hash, accessedAt string) {
	accessed, _ := time.Parse(remoteCacheTimeFormat, accessedAt)
	if time.Since(accessed) >= remoteAccessInterval {
		_, _ = c.store.db.ExecContext(ctx, `UPDATE tuka_remote_image_cache SET last_accessed_at = ? WHERE url_hash = ?`,
			time.Now().UTC().Format(remoteCacheTimeFormat), hash)
	}
}

func (c *RemoteImageCache) thumbnail(ctx context.Context, hash string, original remoteOriginal, bucket int) CachedRemoteImage {
	path := c.thumbnailPath(hash, bucket)
	_, expectedMIME := thumbFormatForBytes(original.mimeType, original.data)
	c.diskMu.Lock()
	var sha string
	_ = c.store.db.QueryRowContext(ctx, `SELECT content_sha256 FROM tuka_remote_image_cache WHERE url_hash = ?`, hash).Scan(&sha)
	if sha == original.sha {
		if data, err := os.ReadFile(path); err == nil && len(data) > 0 {
			detectedMIME := http.DetectContentType(data)
			if detectedMIME == expectedMIME {
				c.diskMu.Unlock()
				return original.variant(data, detectedMIME, bucket)
			}
		}
	}
	c.diskMu.Unlock()

	limiter := c.thumbMemory
	if limiter == nil {
		limiter = defaultThumbnailLimiter
	}
	data, mimeType, effectiveBucket, resized := resizeImageBytesWithLimiter(ctx, limiter, original.data, original.mimeType, bucket)
	if resized && int64(len(original.data)+len(data)) <= c.maxBytes {
		c.diskMu.Lock()
		defer c.diskMu.Unlock()
		// A refresh or eviction may have happened while resizing outside the lock.
		var currentSHA string
		var entryBytes int64
		if err := c.store.db.QueryRowContext(ctx, `SELECT content_sha256, size_bytes FROM tuka_remote_image_cache WHERE url_hash = ?`, hash).
			Scan(&currentSHA, &entryBytes); err == nil && currentSHA == original.sha {
			var oldThumbSize int64
			if info, statErr := os.Stat(path); statErr == nil {
				oldThumbSize = info.Size()
			}
			delta := int64(len(data)) - oldThumbSize
			if entryBytes+delta <= c.maxBytes {
				if err := writeAtomic(path, data); err == nil {
					if _, err := c.store.db.ExecContext(ctx, `UPDATE tuka_remote_image_cache SET size_bytes = MAX(0, size_bytes + ?) WHERE url_hash = ?`, delta, hash); err == nil {
						c.evict(ctx)
					} else if oldThumbSize == 0 {
						_ = os.Remove(path)
					}
				}
			}
		}
	}
	return original.variant(data, mimeType, effectiveBucket)
}

func (c *RemoteImageCache) originalPath(hash string) string {
	return filepath.Join(c.store.root, "remote-cache", hash[:2], hash)
}

func (c *RemoteImageCache) thumbnailPath(hash string, bucket int) string {
	return filepath.Join(c.store.root, "remote-cache", "thumbs", hash[:2], fmt.Sprintf("%s_w%d", hash, bucket))
}

func (c *RemoteImageCache) removeThumbnails(hash string) {
	for _, bucket := range []int{320, 640, 1024} {
		_ = os.Remove(c.thumbnailPath(hash, bucket))
	}
}

func (c *RemoteImageCache) evict(ctx context.Context) {
	var size int64
	var count int
	if err := c.store.db.QueryRowContext(ctx, `SELECT COALESCE(SUM(size_bytes), 0), COUNT(*) FROM tuka_remote_image_cache`).Scan(&size, &count); err != nil {
		return
	}
	for size > c.maxBytes || count > c.maxEntries {
		var hash string
		var entryBytes int64
		if err := c.store.db.QueryRowContext(ctx, `SELECT url_hash, size_bytes FROM tuka_remote_image_cache ORDER BY last_accessed_at LIMIT 1`).Scan(&hash, &entryBytes); err != nil {
			return
		}
		if _, err := c.store.db.ExecContext(ctx, `DELETE FROM tuka_remote_image_cache WHERE url_hash = ?`, hash); err != nil {
			return
		}
		_ = os.Remove(c.originalPath(hash))
		c.removeThumbnails(hash)
		size -= entryBytes
		count--
	}
}

func (c *RemoteImageCache) LookupDimensions(ctx context.Context, urls []string) map[string]ImageDimension {
	byHash := make(map[string]string, len(urls))
	for _, rawURL := range urls {
		byHash[fmt.Sprintf("%x", sha256.Sum256([]byte(rawURL)))] = rawURL
	}
	result := make(map[string]ImageDimension)
	args := make([]any, 0, 256)
	query := func(args []any) {
		if len(args) == 0 {
			return
		}
		rows, err := c.store.reader.QueryContext(ctx, `SELECT url_hash, width, height FROM tuka_remote_image_cache
			WHERE width > 0 AND height > 0 AND url_hash IN (?`+strings.Repeat(",?", len(args)-1)+`)`, args...)
		if err != nil {
			return
		}
		defer func() { _ = rows.Close() }()
		for rows.Next() {
			var hash string
			var dim ImageDimension
			if rows.Scan(&hash, &dim.Width, &dim.Height) == nil {
				result[byHash[hash]] = dim
			}
		}
	}
	for hash := range byHash {
		args = append(args, hash)
		if len(args) == cap(args) {
			query(args)
			args = args[:0]
		}
	}
	query(args)
	return result
}

// ProbeImageDimensions reads the original display dimensions without decoding pixels.
func ProbeImageDimensions(data []byte, mimeType string) (int, int) {
	if mimeType == "image/webp" && isAnimatedWebP(data) {
		width := 1 + int(data[24]) + int(data[25])<<8 + int(data[26])<<16
		height := 1 + int(data[27]) + int(data[28])<<8 + int(data[29])<<16
		return width, height
	}
	cfg, _, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil {
		return 0, 0
	}
	if mimeType == "image/jpeg" && jpegOrientation(data) >= 5 {
		return cfg.Height, cfg.Width
	}
	return cfg.Width, cfg.Height
}

func isAnimatedWebP(data []byte) bool {
	return len(data) >= 30 && string(data[:4]) == "RIFF" && string(data[8:16]) == "WEBPVP8X" &&
		binary.LittleEndian.Uint32(data[16:20]) == 10 && data[20]&0x02 != 0
}

func jpegOrientation(data []byte) uint16 {
	if len(data) < 2 || data[0] != 0xff || data[1] != 0xd8 {
		return 1
	}
	for data = data[2:]; len(data) >= 4 && data[0] == 0xff; {
		marker := data[1]
		if marker == 0xff {
			data = data[1:]
			continue
		}
		length := int(binary.BigEndian.Uint16(data[2:4]))
		if marker == 0xda || marker == 0xd9 || length < 2 || length > len(data)-2 {
			break
		}
		segment := data[4 : 2+length]
		if marker == 0xe1 && bytes.HasPrefix(segment, []byte("Exif\x00\x00")) {
			return tiffOrientation(segment[6:])
		}
		data = data[2+length:]
	}
	return 1
}

func tiffOrientation(data []byte) uint16 {
	if len(data) < 8 {
		return 1
	}
	var order binary.ByteOrder
	switch string(data[:2]) {
	case "II":
		order = binary.LittleEndian
	case "MM":
		order = binary.BigEndian
	default:
		return 1
	}
	offset := order.Uint32(data[4:8])
	if order.Uint16(data[2:4]) != 42 || offset > uint32(len(data)-2) {
		return 1
	}
	entries := int(order.Uint16(data[offset:]))
	data = data[offset+2:]
	for i := 0; i < entries && len(data) >= 12; i, data = i+1, data[12:] {
		if order.Uint16(data[:2]) == 0x0112 && order.Uint16(data[2:4]) == 3 && order.Uint32(data[4:8]) == 1 {
			if value := order.Uint16(data[8:10]); value >= 1 && value <= 8 {
				return value
			}
		}
	}
	return 1
}
