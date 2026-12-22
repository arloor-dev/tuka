package localmedia

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"io"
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
		if err != nil || !thumb.Thumbnail || thumb.Width != 256 || thumb.Height != 1280 || thumb.ETag == original.ETag {
			t.Fatalf("invalid thumbnail metadata: %s %dx%d, %v", thumb.ETag, thumb.Width, thumb.Height, err)
		}
		if w, h := ProbeImageDimensions(thumb.Data, thumb.MIMEType); w != (bucket+2)/5 || h != bucket {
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
	store, err := New(t.Context(), t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}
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
		if w, h := ProbeImageDimensions(data, "image/jpeg"); w != 900 || h != 450 {
			t.Fatalf("%s EXIF dimensions = %dx%d", order, w, h)
		}
		thumb := RemoteImageVariant(data, "image/jpeg", 320)
		if w, h := ProbeImageDimensions(thumb.Data, thumb.MIMEType); w != 320 || h != 160 {
			t.Fatalf("%s thumbnail dimensions = %dx%d", order, w, h)
		}
		saved, err := store.Save(t.Context(), data, "image/jpeg", "rotated.jpg")
		if err != nil || saved.Width != 900 || saved.Height != 450 {
			t.Fatalf("invalid JPEG dimensions: %+v, %v", saved, err)
		}
		// Existing non-zero rows cannot be assumed to have been EXIF corrected.
		if _, err := store.db.Exec(`UPDATE tuka_media_objects SET width=450, height=900 WHERE sha256=?`, saved.ID); err != nil {
			t.Fatal(err)
		}
		for range 2 {
			rc, variant, err := store.OpenThumbnail(t.Context(), saved.ID, 320)
			if err != nil {
				t.Fatal(err)
			}
			got, err := io.ReadAll(rc)
			rc.Close()
			if err != nil || !variant.Thumbnail || variant.Width != 900 || variant.Height != 450 || !bytes.Equal(got, thumb.Data) {
				t.Fatalf("stored JPEG differs from proxy result: %+v, %v", variant, err)
			}
		}
		if _, err := store.db.Exec(`UPDATE tuka_media_objects SET width=0,height=0 WHERE sha256=?`, saved.ID); err != nil {
			t.Fatal(err)
		}
		if w, h, ok := store.Dimensions(t.Context(), saved.ID); !ok || w != 900 || h != 450 {
			t.Fatalf("legacy JPEG backfill = %dx%d", w, h)
		}
	}
}

func TestThumbnailMemoryBudgetPlanAndCancellation(t *testing.T) {
	// 8-bit 6000x6000 -> 1024x1024 would need ~188 MiB for Catmull-Rom scratch alone plus ~137 MiB decoded RGBA.
	// The default 256 MiB limiter must keep the planned peak within budget by falling back to ApproxBiLinear.
	cost, scaler, ok := defaultThumbnailLimiter.plan(6000, 6000, 1024, 1024, color.NRGBAModel)
	if !ok {
		t.Fatal("expected 8-bit 6000x6000 -> 1024x1024 to fit via low-memory scaler")
	}
	if cost > defaultThumbnailMemoryBudget {
		t.Fatalf("planned memory cost %d exceeds default budget %d", cost, defaultThumbnailMemoryBudget)
	}
	if scaler == nil {
		t.Fatal("expected non-nil scaler")
	}

	// 16-bit RGBA 6000x6000 decodes to 8 bytes/pixel (~275 MiB), exceeding the 256 MiB budget on its own.
	if cost16, _, fits16 := defaultThumbnailLimiter.plan(6000, 6000, 1024, 1024, color.NRGBA64Model); fits16 {
		t.Fatalf("expected 16-bit 6000x6000 PNG to exceed 256 MiB budget, got fits=true cost=%d", cost16)
	}

	// An image whose decoded pixels alone exceed the limiter budget must be rejected cleanly.
	tinyLimiter := newThumbnailMemoryLimiter(1024)
	if _, _, fits := tinyLimiter.plan(400, 400, 320, 320, color.NRGBAModel); fits {
		t.Fatal("expected image larger than tiny budget to be rejected")
	}

	// Exhaust a custom limiter and verify waiting resize honors context cancellation,
	// then succeeds once budget is released.
	imgBytes := samplePNG(t, 640, 640)
	needed, _, fits := defaultThumbnailLimiter.plan(640, 640, 320, 320, color.NRGBAModel)
	if !fits {
		t.Fatal("expected 640x640 -> 320x320 to fit")
	}
	limiter := newThumbnailMemoryLimiter(needed)
	release, err := limiter.acquire(context.Background(), needed)
	if err != nil {
		t.Fatalf("acquire: %v", err)
	}

	cancelCtx, cancel := context.WithTimeout(context.Background(), 50*time.Millisecond)
	defer cancel()
	out, mime, bucket, resized := resizeImageBytesWithLimiter(cancelCtx, limiter, imgBytes, "image/png", 320)
	if resized || bucket != 0 || mime != "image/png" || !bytes.Equal(out, imgBytes) {
		t.Fatalf("expected cancelled resize to fall back to original bytes, got resized=%v bucket=%d mime=%s", resized, bucket, mime)
	}

	// Release budget and verify resize now succeeds.
	release()
	out, mime, bucket, resized = resizeImageBytesWithLimiter(context.Background(), limiter, imgBytes, "image/png", 320)
	if !resized || bucket != 320 || mime != "image/png" {
		t.Fatalf("expected resize to succeed after budget release, got resized=%v bucket=%d mime=%s", resized, bucket, mime)
	}
	if w, h := ProbeImageDimensions(out, mime); w != 320 || h != 320 {
		t.Fatalf("resized dimensions = %dx%d, want 320x320", w, h)
	}
}

func TestThumbnailMemoryBudgetRejects16BitPNGOverBudget(t *testing.T) {
	// Encode a real 16-bit RGBA PNG (image.NRGBA64 -> color.NRGBA64Model, 8 bytes/pixel).
	src := image.NewNRGBA64(image.Rect(0, 0, 400, 400))
	src.SetNRGBA64(0, 0, color.NRGBA64{R: 0xffff, G: 0x8000, B: 0x0000, A: 0xffff})
	var buf bytes.Buffer
	if err := png.Encode(&buf, src); err != nil {
		t.Fatalf("encode 16-bit png: %v", err)
	}
	raw := buf.Bytes()

	// Budget comfortably fits 4 bytes/pixel (400*400*4 + 320*320*4 = ~1.05 MiB)
	// but is smaller than 8 bytes/pixel (400*400*8 + 320*320*4 = ~1.69 MiB).
	budgetBetween8And16Bit := int64(400*400*4+320*320*4) + (256 << 10)
	narrowLimiter := newThumbnailMemoryLimiter(budgetBetween8And16Bit)

	out, mime, bucket, resized := resizeImageBytesWithLimiter(context.Background(), narrowLimiter, raw, "image/png", 320)
	if resized || bucket != 0 || mime != "image/png" || !bytes.Equal(out, raw) {
		t.Fatalf("expected 16-bit PNG exceeding 8 B/px budget to skip resize, got resized=%v bucket=%d mime=%s", resized, bucket, mime)
	}

	// With enough budget for 8 bytes/pixel + dst buffer, the 16-bit PNG resizes cleanly.
	adequateLimiter := newThumbnailMemoryLimiter(int64(400*400*8 + 320*320*4))
	out, mime, bucket, resized = resizeImageBytesWithLimiter(context.Background(), adequateLimiter, raw, "image/png", 320)
	if !resized || bucket != 320 || mime != "image/png" {
		t.Fatalf("expected 16-bit PNG within 8 B/px budget to resize, got resized=%v bucket=%d mime=%s", resized, bucket, mime)
	}
	if w, h := ProbeImageDimensions(out, mime); w != 320 || h != 320 {
		t.Fatalf("16-bit PNG thumbnail dimensions = %dx%d, want 320x320", w, h)
	}
}

func TestTransparentWebPThumbnailPreservesAlpha(t *testing.T) {
	// 400x400 static WebP fixtures (transparent corners, semi-transparent center):
	// 1. VP8L lossless with alpha
	// 2. VP8X lossy with ALPH chunk
	// 3. VP8 opaque lossy
	const (
		vp8lAlphaB64 = "UklGRjgAAABXRUJQVlA4TCsAAAAvj8FjEA8Q8x8DGAw1AQhBGujfUgOr3T0R/Z8AvP87WY7z/ff+23ve/+ULAA=="
		vp8xAlphaB64 = "UklGRp4CAABXRUJQVlA4WAoAAAAQAAAAjwEAjwEAQUxQSCYAAAABDzC0ERFCTQBCkAb6t9TAandPRP8nAO//TpbjfP+9//ae93/5AlZQOCBSAgAAEDEAnQEqkAGQAT5tNplJJCKioSK3uFiADYlnbuF3YRGAB6sSwPMBygGj/9H/6Kv9m3l3/b9QAAeomU10+KFzVprp8ULmrTXT4oXNWmunxQuatNdPihc1aa6fFC5q010+KFzVprp8ULmrTXT4oXNWmunxQuatNdPihc1aa6fEzjPL1t6HhQ8Gh4UPBoeFDwaKm99dPig17UeWmunph7BAiZTXT0NzKFzVpqyoa/8tNdPhEl+geWmuVqaXHl10+JnjQcUxc1UOifBTXT4oNe1Hlprp6X7dIoxc1aX5/+Wmunwn/ObsQHlpqrGg4pi5qodE+CmunxQa9qPLTXT0v26RRi5q0vz/8tNdPhP+c3YgPLTVWNBxTFzVQ6J8FNdPig17UeWmunpft0ijFzVpfndEFfcuIm+5cRN9y4ib7q6v/LTXT4SvZuzTeA60yXbWcbs03gOtMqaB6iZTXT4oXNWmunxQuatNdPihc1aa6fFC5q010+KFzVprp8ULmrTXT4oXNWmunxQuatNdPihc1aa6YAAA/v/rAAAAAAAAAAp//qkf3xvSz5TJgVjU/+AvQeY1ajx/8gn+B5Bub//K/wIWt/3px/OLmchUjg+IHxA+IHxA+IHxA+I0VDrBt0YlUPrylQDKYZTxrm98I0/IW7JhI1aFbmAjJBIVoJqkK0E1SFaCapCtBNUhWgmqQrQTVIVoJqkK0E1SFaCauDjLx+imR41+vergMphlPddf/Cog2LhElzQ7Degb0Degc78cWRBX0H1uEfHIQa/uAAAAAAAAAAAA"
		vp8OpaqueB64 = "" +
			"UklGRhgBAABXRUJQVlA4IAwBAABwGwCdASpKAUoBPm02mUmkIyKhICgAgA2JaW7h" +
			"d2Ee3AfgAAAT2Ae+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32y" +
			"ch77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych" +
			"77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77" +
			"ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZOQ99snIe+2TkPfbJyHvtk5D32ych77ZO" +
			"Q99snIe+sAAA/v+gxf//9Js8gz5Bn5+///8/M7txftcS4NwIAAAAAAAAAAAAAAAA"
	)

	decodeFixture := func(tb *testing.T, b64 string) []byte {
		tb.Helper()
		raw, err := base64.StdEncoding.DecodeString(b64)
		if err != nil {
			tb.Fatalf("decode fixture: %v", err)
		}
		return raw
	}

	ctx := context.Background()
	store, err := New(ctx, t.TempDir(), openTestDB(t))
	if err != nil {
		t.Fatal(err)
	}

	for _, tc := range []struct {
		name string
		url  string
		raw  []byte
	}{
		{name: "vp8l-alpha", url: "https://example.com/alpha-vp8l.webp", raw: decodeFixture(t, vp8lAlphaB64)},
		{name: "vp8x-alpha", url: "https://example.com/alpha-vp8x.webp", raw: decodeFixture(t, vp8xAlphaB64)},
	} {
		t.Run(tc.name, func(t *testing.T) {
			if !isAlphaWebP(tc.raw) {
				t.Fatalf("expected isAlphaWebP=true for %s", tc.name)
			}
			cache := NewRemoteImageCache(store, func(context.Context, string) ([]byte, string, error) {
				return tc.raw, "image/webp", nil
			})
			thumb, err := cache.FetchImageVariant(ctx, tc.url, 320)
			if err != nil {
				t.Fatalf("FetchImageVariant: %v", err)
			}
			if thumb.MIMEType != "image/png" {
				t.Fatalf("thumbnail MIME = %q, want image/png", thumb.MIMEType)
			}
			decoded, err := png.Decode(bytes.NewReader(thumb.Data))
			if err != nil {
				t.Fatalf("png.Decode: %v", err)
			}
			_, _, _, cornerA := decoded.At(0, 0).RGBA()
			if cornerA != 0 {
				t.Fatalf("expected transparent corner alpha=0, got %d", cornerA)
			}
			// Second read hits disk cache and must still report image/png.
			cached, err := cache.FetchImageVariant(ctx, tc.url, 320)
			if err != nil || cached.MIMEType != "image/png" || !bytes.Equal(cached.Data, thumb.Data) {
				t.Fatalf("cached thumbnail mismatch: mime=%q err=%v", cached.MIMEType, err)
			}
		})
	}

	t.Run("vp8-opaque-remains-jpeg", func(t *testing.T) {
		raw := decodeFixture(t, vp8OpaqueB64)
		if isAlphaWebP(raw) {
			t.Fatal("expected isAlphaWebP=false for opaque VP8")
		}
		out, mime, bucket, resized := ResizeImageBytes(raw, "image/webp", 320)
		if !resized || bucket != 320 || mime != "image/jpeg" {
			t.Fatalf("opaque webp resize = (resized=%v bucket=%d mime=%q), want (true, 320, image/jpeg)", resized, bucket, mime)
		}
		if _, err := jpeg.Decode(bytes.NewReader(out)); err != nil {
			t.Fatalf("jpeg.Decode: %v", err)
		}
	})
}
