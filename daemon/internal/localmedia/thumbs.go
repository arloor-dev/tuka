package localmedia

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"image"
	"image/jpeg"
	"image/png"
	"io"
	"os"
	"path/filepath"
	"strings"

	"golang.org/x/image/draw"
)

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
		int64(cfg.Width)*int64(cfg.Height) > 40_000_000 {
		return raw, mimeType, 0, false
	}
	src, _, decErr := image.Decode(bytes.NewReader(raw))
	if decErr != nil {
		return raw, mimeType, 0, false
	}
	bounds := src.Bounds()
	srcW, srcH := bounds.Dx(), bounds.Dy()
	edge := max(srcW, srcH)
	dstW := max(1, (srcW*bucket+edge/2)/edge)
	dstH := max(1, (srcH*bucket+edge/2)/edge)
	dst := image.NewRGBA(image.Rect(0, 0, dstW, dstH))
	draw.CatmullRom.Scale(dst, dst.Bounds(), src, bounds, draw.Over, nil)
	if mimeType == "image/jpeg" {
		dst = orientThumbnail(dst, jpegOrientation(raw))
	}

	ext, targetMIME := thumbFormat(mimeType)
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

	ext, outMIME := thumbFormat(obj.MIMEType)
	thumbFile := s.thumbPath(obj.ID, bucket, ext)
	if f, openErr := os.Open(thumbFile); openErr == nil {
		if info, statErr := f.Stat(); statErr == nil && info.Mode().IsRegular() {
			thumbObj := obj
			thumbObj.MIMEType = outMIME
			thumbObj.Size = info.Size()
			return f, thumbObj, fmt.Sprintf("%s-w%d", obj.ID, bucket), nil
		}
		_ = f.Close()
	}

	raw, _, readErr := s.ReadBytes(ctx, obj.ID)
	if readErr != nil {
		return nil, Object{}, "", readErr
	}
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
	dstW := bucket
	dstH := int(float64(srcH) * float64(dstW) / float64(srcW))
	if dstH < 1 {
		dstH = 1
	}

	dst := image.NewRGBA(image.Rect(0, 0, dstW, dstH))
	draw.CatmullRom.Scale(dst, dst.Bounds(), src, bounds, draw.Over, nil)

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

func thumbFormat(mimeType string) (ext, outMIME string) {
	if strings.EqualFold(strings.TrimSpace(mimeType), "image/png") {
		return "png", "image/png"
	}
	return "jpg", "image/jpeg"
}
