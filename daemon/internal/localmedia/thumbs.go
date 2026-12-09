package localmedia

import (
	"bytes"
	"context"
	"encoding/binary"
	"errors"
	"fmt"
	"image"
	"image/color"
	"image/jpeg"
	"image/png"
	"io"
	"os"
	"path/filepath"
	"strings"

	"golang.org/x/image/draw"
	"golang.org/x/sync/semaphore"
)

const (
	// defaultThumbnailMemoryBudget caps total concurrent in-flight memory spent
	// decoding and scaling thumbnails across all images so multi-image bursts
	// cannot OOM the daemon.
	defaultThumbnailMemoryBudget int64 = 256 << 20
	maxThumbnailSourcePixels     int64 = 40_000_000
)

type thumbnailMemoryLimiter struct {
	budget int64
	sem    *semaphore.Weighted
}

func newThumbnailMemoryLimiter(budget int64) *thumbnailMemoryLimiter {
	if budget <= 0 {
		budget = defaultThumbnailMemoryBudget
	}
	return &thumbnailMemoryLimiter{
		budget: budget,
		sem:    semaphore.NewWeighted(budget),
	}
}

// bytesPerDecodedPixel returns a conservative bytes-per-pixel estimate for the
// in-memory image buffer allocated by image.Decode for the given ColorModel.
// 16-bit RGBA/NRGBA PNGs decode into 8-byte pixels; unknown models also fall
// back to 8 bytes conservatively so decode allocations cannot exceed budget.
func bytesPerDecodedPixel(model color.Model) int64 {
	if _, ok := model.(color.Palette); ok {
		return 4
	}
	switch model {
	case color.RGBAModel, color.NRGBAModel,
		color.YCbCrModel, color.NYCbCrAModel, color.CMYKModel,
		color.GrayModel, color.Gray16Model,
		color.AlphaModel, color.Alpha16Model:
		return 4
	case color.RGBA64Model, color.NRGBA64Model:
		return 8
	default:
		return 8
	}
}

// plan returns the estimated peak bytes needed to decode and scale an image of
// size (srcW, srcH) with the given ColorModel into (dstW, dstH). When
// Catmull-Rom's separable float64 scratch buffer (dstW * srcH * 32) would push
// peak memory above the limiter budget, it falls back to ApproxBiLinear which
// has no intermediate row buffer.
func (l *thumbnailMemoryLimiter) plan(srcW, srcH, dstW, dstH int, model color.Model) (cost int64, scaler draw.Scaler, ok bool) {
	if srcW <= 0 || srcH <= 0 || dstW <= 0 || dstH <= 0 {
		return 0, nil, false
	}
	srcBPP := bytesPerDecodedPixel(model)
	base := int64(srcW)*int64(srcH)*srcBPP + int64(dstW)*int64(dstH)*4
	if base <= 0 || base > l.budget {
		return 0, nil, false
	}
	catmullScratch := int64(dstW) * int64(srcH) * 32
	if catmullScratch > 0 && base+catmullScratch <= l.budget {
		return base + catmullScratch, draw.CatmullRom, true
	}
	return base, draw.ApproxBiLinear, true
}

func (l *thumbnailMemoryLimiter) acquire(ctx context.Context, cost int64) (func(), error) {
	if cost <= 0 || cost > l.budget {
		return nil, errors.New("thumbnail memory estimate exceeds budget")
	}
	if ctx == nil {
		ctx = context.Background()
	}
	if err := l.sem.Acquire(ctx, cost); err != nil {
		return nil, err
	}
	return func() { l.sem.Release(cost) }, nil
}

var defaultThumbnailLimiter = newThumbnailMemoryLimiter(defaultThumbnailMemoryBudget)

// NormalizeThumbnailWidth snaps a requested width to one of the supported
// fixed cache buckets (320, 640, 1024). Returns 0 when thumbnailing is not requested.
func NormalizeThumbnailWidth(requested int) int {
	switch {
	case requested <= 0:
		return 0
	case requested <= 360:
		return 320
	case requested <= 760:
		return 640
	default:
		return 1024
	}
}

// ResizeImageBytes downscales supported raster images to the normalized
// thumbnail bucket on their longest edge. Returns resized=false when
// the input should be served as-is.
func ResizeImageBytes(raw []byte, mimeType string, requestedWidth int) (data []byte, outMIME string, bucket int, resized bool) {
	return ResizeImageBytesContext(context.Background(), raw, mimeType, requestedWidth)
}

// ResizeImageBytesContext behaves like ResizeImageBytes while honoring ctx
// cancellation while waiting for the global thumbnail memory budget.
func ResizeImageBytesContext(ctx context.Context, raw []byte, mimeType string, requestedWidth int) (data []byte, outMIME string, bucket int, resized bool) {
	return resizeImageBytesWithLimiter(ctx, defaultThumbnailLimiter, raw, mimeType, requestedWidth)
}

func resizeImageBytesWithLimiter(ctx context.Context, limiter *thumbnailMemoryLimiter, raw []byte, mimeType string, requestedWidth int) (data []byte, outMIME string, bucket int, resized bool) {
	bucket = NormalizeThumbnailWidth(requestedWidth)
	if bucket <= 0 || !isThumbnailableMIME(mimeType) {
		return raw, mimeType, 0, false
	}
	// Animated WebP has a VP8X animation flag. Serve all its frames unchanged.
	if isAnimatedWebP(raw) {
		return raw, mimeType, 0, false
	}
	cfg, _, err := image.DecodeConfig(bytes.NewReader(raw))
	if err != nil || min(cfg.Width, cfg.Height) <= 0 || max(cfg.Width, cfg.Height) <= bucket ||
		int64(cfg.Width)*int64(cfg.Height) > maxThumbnailSourcePixels {
		return raw, mimeType, 0, false
	}
	edge := max(cfg.Width, cfg.Height)
	dstW := max(1, (cfg.Width*bucket+edge/2)/edge)
	dstH := max(1, (cfg.Height*bucket+edge/2)/edge)

	if limiter == nil {
		limiter = defaultThumbnailLimiter
	}
	cost, scaler, fits := limiter.plan(cfg.Width, cfg.Height, dstW, dstH, cfg.ColorModel)
	if !fits {
		return raw, mimeType, 0, false
	}
	release, acqErr := limiter.acquire(ctx, cost)
	if acqErr != nil {
		return raw, mimeType, 0, false
	}
	defer release()

	src, _, decErr := image.Decode(bytes.NewReader(raw))
	if decErr != nil {
		return raw, mimeType, 0, false
	}
	bounds := src.Bounds()
	srcW, srcH := bounds.Dx(), bounds.Dy()
	if srcW <= 0 || srcH <= 0 || max(srcW, srcH) <= bucket {
		return raw, mimeType, 0, false
	}
	edge = max(srcW, srcH)
	dstW = max(1, (srcW*bucket+edge/2)/edge)
	dstH = max(1, (srcH*bucket+edge/2)/edge)
	dst := image.NewRGBA(image.Rect(0, 0, dstW, dstH))
	scaler.Scale(dst, dst.Bounds(), src, bounds, draw.Over, nil)
	if mimeType == "image/jpeg" {
		dst = orientThumbnail(dst, jpegOrientation(raw))
	}

	ext, targetMIME := thumbFormatForImage(mimeType, raw, src)
	var buf bytes.Buffer
	if ext == "png" {
		if err := png.Encode(&buf, dst); err != nil {
			return raw, mimeType, 0, false
		}
	} else {
		if err := jpeg.Encode(&buf, dst, &jpeg.Options{Quality: 82}); err != nil {
			return raw, mimeType, 0, false
		}
	}
	return buf.Bytes(), targetMIME, bucket, true
}

func orientThumbnail(src *image.RGBA, orientation uint16) *image.RGBA {
	if orientation == 1 {
		return src
	}
	w, h := src.Bounds().Dx(), src.Bounds().Dy()
	dstW, dstH := w, h
	if orientation >= 5 {
		dstW, dstH = h, w
	}
	dst := image.NewRGBA(image.Rect(0, 0, dstW, dstH))
	for y := range h {
		for x := range w {
			x2, y2 := x, y
			switch orientation {
			case 2:
				x2 = w - 1 - x
			case 3:
				x2, y2 = w-1-x, h-1-y
			case 4:
				y2 = h - 1 - y
			case 5:
				x2, y2 = y, x
			case 6:
				x2, y2 = h-1-y, x
			case 7:
				x2, y2 = h-1-y, w-1-x
			case 8:
				x2, y2 = y, w-1-x
			}
			dst.SetRGBA(x2, y2, src.RGBAAt(x, y))
		}
	}
	return dst
}

// OpenThumbnail returns a downscaled cached image for supported raster media.
// If the object is not an image or is already smaller than the target width,
// it falls back to opening the original blob.
func (s *Store) OpenThumbnail(ctx context.Context, ref string, requestedWidth int) (io.ReadCloser, Object, string, error) {
	bucket := NormalizeThumbnailWidth(requestedWidth)
	if bucket <= 0 {
		rc, obj, err := s.Open(ctx, ref)
		return rc, obj, obj.ID, err
	}
	obj, err := s.Stat(ctx, ref)
	if err != nil {
		return nil, Object{}, "", err
	}
	if !isThumbnailableMIME(obj.MIMEType) || (obj.Width > 0 && obj.Width <= bucket) {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}

	// Check cached thumbnail files before reading the original blob.
	// Static WebP thumbnails may be stored as PNG (when alpha is present) or JPEG.
	candidateFormats := thumbCandidateFormats(obj.MIMEType)
	for _, cand := range candidateFormats {
		thumbFile := s.thumbPath(obj.ID, bucket, cand.ext)
		if f, openErr := os.Open(thumbFile); openErr == nil {
			if info, statErr := f.Stat(); statErr == nil && info.Mode().IsRegular() {
				thumbObj := obj
				thumbObj.MIMEType = cand.mimeType
				thumbObj.Size = info.Size()
				return f, thumbObj, fmt.Sprintf("%s-w%d", obj.ID, bucket), nil
			}
			_ = f.Close()
		}
	}

	raw, _, readErr := s.ReadBytes(ctx, obj.ID)
	if readErr != nil {
		return nil, Object{}, "", readErr
	}
	if isAnimatedWebP(raw) {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}
	cfg, _, cfgErr := image.DecodeConfig(bytes.NewReader(raw))
	if cfgErr != nil || cfg.Width <= bucket || cfg.Width <= 0 || cfg.Height <= 0 ||
		int64(cfg.Width)*int64(cfg.Height) > maxThumbnailSourcePixels {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}
	dstW := bucket
	dstH := int(float64(cfg.Height) * float64(dstW) / float64(cfg.Width))
	if dstH < 1 {
		dstH = 1
	}
	cost, scaler, fits := defaultThumbnailLimiter.plan(cfg.Width, cfg.Height, dstW, dstH, cfg.ColorModel)
	if !fits {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}
	release, acqErr := defaultThumbnailLimiter.acquire(ctx, cost)
	if acqErr != nil {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}
	defer release()

	src, _, decErr := image.Decode(bytes.NewReader(raw))
	if decErr != nil {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}
	bounds := src.Bounds()
	srcW, srcH := bounds.Dx(), bounds.Dy()
	if srcW <= bucket || srcW <= 0 || srcH <= 0 {
		rc, orig, openErr := s.Open(ctx, obj.ID)
		return rc, orig, orig.ID, openErr
	}
	dstW = bucket
	dstH = int(float64(srcH) * float64(dstW) / float64(srcW))
	if dstH < 1 {
		dstH = 1
	}

	dst := image.NewRGBA(image.Rect(0, 0, dstW, dstH))
	scaler.Scale(dst, dst.Bounds(), src, bounds, draw.Over, nil)

	ext, outMIME := thumbFormatForImage(obj.MIMEType, raw, src)
	thumbFile := s.thumbPath(obj.ID, bucket, ext)
	var buf bytes.Buffer
	if ext == "png" {
		if err := png.Encode(&buf, dst); err != nil {
			rc, orig, openErr := s.Open(ctx, obj.ID)
			return rc, orig, orig.ID, openErr
		}
	} else {
		if err := jpeg.Encode(&buf, dst, &jpeg.Options{Quality: 82}); err != nil {
			rc, orig, openErr := s.Open(ctx, obj.ID)
			return rc, orig, orig.ID, openErr
		}
	}

	data := buf.Bytes()
	if err := writeAtomic(thumbFile, data); err != nil && !errors.Is(err, os.ErrExist) {
		// Serve in-memory thumbnail even if caching failed.
		thumbObj := obj
		thumbObj.MIMEType = outMIME
		thumbObj.Size = int64(len(data))
		return io.NopCloser(bytes.NewReader(data)), thumbObj, fmt.Sprintf("%s-w%d", obj.ID, bucket), nil
	}

	f, openErr := os.Open(thumbFile)
	if openErr != nil {
		thumbObj := obj
		thumbObj.MIMEType = outMIME
		thumbObj.Size = int64(len(data))
		return io.NopCloser(bytes.NewReader(data)), thumbObj, fmt.Sprintf("%s-w%d", obj.ID, bucket), nil
	}
	thumbObj := obj
	thumbObj.MIMEType = outMIME
	thumbObj.Size = int64(len(data))
	return f, thumbObj, fmt.Sprintf("%s-w%d", obj.ID, bucket), nil
}

func (s *Store) thumbPath(id string, width int, ext string) string {
	return filepath.Join(s.root, "thumbs", id[:2], fmt.Sprintf("%s_w%d.%s", id, width, ext))
}

func isThumbnailableMIME(mimeType string) bool {
	switch strings.ToLower(strings.TrimSpace(mimeType)) {
	case "image/jpeg", "image/png", "image/webp":
		return true
	default:
		return false
	}
}

type thumbFormatSpec struct {
	ext      string
	mimeType string
}

func thumbCandidateFormats(mimeType string) []thumbFormatSpec {
	switch strings.ToLower(strings.TrimSpace(mimeType)) {
	case "image/png":
		return []thumbFormatSpec{{ext: "png", mimeType: "image/png"}}
	case "image/webp":
		return []thumbFormatSpec{
			{ext: "png", mimeType: "image/png"},
			{ext: "jpg", mimeType: "image/jpeg"},
		}
	default:
		return []thumbFormatSpec{{ext: "jpg", mimeType: "image/jpeg"}}
	}
}

func thumbFormat(mimeType string) (ext, outMIME string) {
	if strings.EqualFold(strings.TrimSpace(mimeType), "image/png") {
		return "png", "image/png"
	}
	return "jpg", "image/jpeg"
}

func thumbFormatForBytes(mimeType string, raw []byte) (ext, outMIME string) {
	if strings.EqualFold(strings.TrimSpace(mimeType), "image/png") {
		return "png", "image/png"
	}
	if strings.EqualFold(strings.TrimSpace(mimeType), "image/webp") && isAlphaWebP(raw) {
		return "png", "image/png"
	}
	return "jpg", "image/jpeg"
}

func thumbFormatForImage(mimeType string, raw []byte, src image.Image) (ext, outMIME string) {
	if ext, outMIME := thumbFormatForBytes(mimeType, raw); ext == "png" {
		return ext, outMIME
	}
	if strings.EqualFold(strings.TrimSpace(mimeType), "image/webp") && !isOpaqueImage(src) {
		return "png", "image/png"
	}
	return "jpg", "image/jpeg"
}

func isOpaqueImage(img image.Image) bool {
	if img == nil {
		return true
	}
	if op, ok := img.(interface{ Opaque() bool }); ok {
		return op.Opaque()
	}
	return true
}

// isAlphaWebP reports whether a RIFF WebP header declares an alpha channel:
// either a VP8X chunk with the Alpha flag (0x10) or a VP8L lossless bitstream
// with the alpha_is_used bit (bit 28) set.
func isAlphaWebP(data []byte) bool {
	if len(data) < 25 || string(data[:4]) != "RIFF" || string(data[8:12]) != "WEBP" {
		return false
	}
	switch string(data[12:16]) {
	case "VP8X":
		return len(data) >= 30 && binary.LittleEndian.Uint32(data[16:20]) == 10 && data[20]&0x10 != 0
	case "VP8L":
		if data[20] != 0x2f {
			return false
		}
		bits := binary.LittleEndian.Uint32(data[21:25])
		return bits&(1<<28) != 0
	default:
		return false
	}
}
