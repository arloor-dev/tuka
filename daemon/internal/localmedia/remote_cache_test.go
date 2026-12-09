package localmedia

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/binary"
	"errors"
	"fmt"
	"image"
	"image/jpeg"
	"os"
	"sync"
	"sync/atomic"
	"testing"
	"time"
)

func TestRemoteImageCachePersistsOriginalsVariantsAndDimensions(t *testing.T) {
	ctx := context.Background()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	const tallURL = "https://example.com/tall.png"
	const smallURL = "https://example.com/small.png"
	tall, small := samplePNG(t, 256, 1280), samplePNG(t, 500, 1024)
	calls := 0
	fetch := func(_ context.Context, url string) ([]byte, string, error) {
		calls++
		if url == tallURL {
			return tall, "image/png", nil
		}
		return small, "image/png", nil
	}
	cache := NewRemoteImageCache(store, fetch)
	original, err := cache.FetchImageVariant(ctx, tallURL, 0)
	if err != nil || !bytes.Equal(original.Data, tall) {
		t.Fatalf("original mismatch: %v", err)
	}
	hash := fmt.Sprintf("%x", sha256.Sum256([]byte(tallURL)))
	if data, err := os.ReadFile(cache.originalPath(hash)); err != nil || !bytes.Equal(data, tall) {
		t.Fatalf("original was not persisted: %v", err)
	}
	for _, requestedWidth := range []int{640, 960} {
		bucket := NormalizeThumbnailWidth(requestedWidth)
		thumb, err := cache.FetchImageVariant(ctx, tallURL, requestedWidth)
		if err != nil || thumb.Width != 256 || thumb.Height != 1280 || thumb.ETag == original.ETag {
			t.Fatalf("invalid thumbnail metadata: %s %dx%d, %v", thumb.ETag, thumb.Width, thumb.Height, err)
		}
		if w, h := probeImageDimensions(thumb.Data, thumb.MIMEType); w != (bucket+2)/5 || h != bucket {
			t.Fatalf("bucket %d: got %dx%d", bucket, w, h)
		}
		path := cache.thumbnailPath(hash, bucket)
		if data, err := os.ReadFile(path); err != nil || !bytes.Equal(data, thumb.Data) {
			t.Fatalf("thumbnail was not persisted: %v", err)
		}
		stamp := time.Unix(1_700_000_000, 0)
		if err := os.Chtimes(path, stamp, stamp); err != nil {
			t.Fatal(err)
		}
		reopened := NewRemoteImageCache(store, fetch)
		again, err := reopened.FetchImageVariant(ctx, tallURL, requestedWidth)
		info, statErr := os.Stat(path)
		if err != nil || statErr != nil || !info.ModTime().Equal(stamp) ||
			again.ETag != thumb.ETag || !bytes.Equal(again.Data, thumb.Data) {
			t.Fatalf("cached variant was regenerated or returned different data: %v, %v", err, statErr)
		}
	}
	smallOriginal, err := cache.FetchImageVariant(ctx, smallURL, 0)
	if err != nil {
		t.Fatal(err)
	}
	smallThumb, err := cache.FetchImageVariant(ctx, smallURL, 960)
	if err != nil || !bytes.Equal(smallThumb.Data, small) || smallThumb.ETag != smallOriginal.ETag || calls != 2 {
		t.Fatalf("small thumbnail did not reuse the original, upstream calls = %d: %v", calls, err)
	}
	dims := cache.LookupDimensions(ctx, []string{tallURL, tallURL, smallURL, "https://example.com/missing"})
	if len(dims) != 2 || dims[tallURL] != (ImageDimension{256, 1280}) || dims[smallURL] != (ImageDimension{500, 1024}) {
		t.Fatalf("dimensions = %v", dims)
	}
}

func TestRemoteImageCacheCoalescesConcurrentFetches(t *testing.T) {
	ctx := context.Background()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	data := samplePNG(t, 960, 480)
	var calls atomic.Int32
	entered := make(chan struct{})
	release := make(chan struct{})
	cache := NewRemoteImageCache(store, func(context.Context, string) ([]byte, string, error) {
		if calls.Add(1) == 1 {
			close(entered)
		}
		<-release
		return data, "image/png", nil
	})
	var group sync.WaitGroup
	for i := range 16 {
		group.Add(1)
		go func() {
			defer group.Done()
			result, err := cache.FetchImageVariant(ctx, "https://example.com/same.png", []int{0, 640, 960}[i%3])
			if err != nil || result.Width != 960 || result.Height != 480 {
				t.Errorf("fetch %d: %dx%d, %v", i, result.Width, result.Height, err)
			}
		}()
	}
	<-entered
	close(release)
	group.Wait()
	if got := calls.Load(); got != 1 {
		t.Fatalf("upstream calls = %d, want one", got)
	}
}

func TestRemoteImageCacheEvictsOriginalAndThumbnails(t *testing.T) {
	for _, limit := range []string{"bytes", "entries"} {
		t.Run(limit, func(t *testing.T) {
			ctx := context.Background()
			store, err := New(ctx, t.TempDir(), openTestDB(t))
			if err != nil {
				t.Fatal(err)
			}
			data := samplePNG(t, 1200, 600)
			cache := NewRemoteImageCache(store, func(context.Context, string) ([]byte, string, error) {
				return data, "image/png", nil
			})
			const oldURL = "https://example.com/old.png"
			thumb, err := cache.FetchImageVariant(ctx, oldURL, 320)
			if err != nil {
				t.Fatal(err)
			}
			if limit == "bytes" {
				cache.maxBytes = int64(len(data) + len(thumb.Data))
			} else {
				cache.maxEntries = 1
			}
			const newURL = "https://example.com/new.png"
			if _, _, err := cache.FetchImage(ctx, newURL); err != nil {
				t.Fatal(err)
			}
			hash := fmt.Sprintf("%x", sha256.Sum256([]byte(oldURL)))
			for _, path := range []string{cache.originalPath(hash), cache.thumbnailPath(hash, 320)} {
				if _, err := os.Stat(path); !errors.Is(err, os.ErrNotExist) {
					t.Fatalf("evicted file remains: %s (%v)", path, err)
				}
			}
			if dims := cache.LookupDimensions(ctx, []string{oldURL, newURL}); len(dims) != 1 || dims[newURL].Width != 1200 {
				t.Fatalf("dimensions after eviction = %v", dims)
			}
		})
	}
}

func TestRemoteImageCacheServesStaleOnUpstreamFailure(t *testing.T) {
	ctx := context.Background()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
	data := samplePNG(t, 32, 32)
	calls := 0
	cache := NewRemoteImageCache(store, func(context.Context, string) ([]byte, string, error) {
		calls++
		if calls > 1 {
			return nil, "", context.DeadlineExceeded
		}
		return data, "image/png", nil
	})
	const url = "https://example.com/old.png"
	first, err := cache.FetchImageVariant(ctx, url, 0)
	if err != nil {
		t.Fatal(err)
	}
	stamp := time.Now().Add(-2 * RemoteCacheTTL).UTC().Format(remoteCacheTimeFormat)
	if _, err := store.db.Exec(`UPDATE tuka_remote_image_cache SET fetched_at = ?, last_accessed_at = ?`, stamp, stamp); err != nil {
		t.Fatal(err)
	}
	stale, err := cache.FetchImageVariant(ctx, url, 0)
	if err != nil || !bytes.Equal(stale.Data, data) || stale.ETag != first.ETag || calls != 2 {
		t.Fatalf("stale fallback mismatch, upstream calls = %d: %v", calls, err)
	}
	var fetched, accessed string
	if err := store.db.QueryRow(`SELECT fetched_at, last_accessed_at FROM tuka_remote_image_cache`).Scan(&fetched, &accessed); err != nil || fetched != stamp || accessed <= stamp {
		t.Fatalf("wrong timestamps fetched=%s accessed=%s: %v", fetched, accessed, err)
	}
}

func TestRemoteImageDimensionsRespectJPEGOrientation(t *testing.T) {
	var buf bytes.Buffer
	if err := jpeg.Encode(&buf, image.NewRGBA(image.Rect(0, 0, 450, 900)), nil); err != nil {
		t.Fatal(err)
	}
	for _, order := range []binary.ByteOrder{binary.LittleEndian, binary.BigEndian} {
		tiff := make([]byte, 26)
		copy(tiff, "II")
		if order == binary.BigEndian {
			copy(tiff, "MM")
		}
		order.PutUint16(tiff[2:], 42)
		order.PutUint32(tiff[4:], 8)
		order.PutUint16(tiff[8:], 1)
		order.PutUint16(tiff[10:], 0x0112)
		order.PutUint16(tiff[12:], 3)
		order.PutUint32(tiff[14:], 1)
		order.PutUint16(tiff[18:], 6)
		data := append([]byte{0xff, 0xd8, 0xff, 0xe1, 0, byte(8 + len(tiff))}, []byte("Exif\x00\x00")...)
		data = append(append(data, tiff...), buf.Bytes()[2:]...)
		if w, h := probeImageDimensions(data, "image/jpeg"); w != 900 || h != 450 {
			t.Fatalf("%s EXIF dimensions = %dx%d", order, w, h)
		}
		thumb := RemoteImageVariant(data, "image/jpeg", 320)
		if w, h := probeImageDimensions(thumb.Data, thumb.MIMEType); w != 320 || h != 160 {
			t.Fatalf("%s thumbnail dimensions = %dx%d", order, w, h)
		}
	}
}
