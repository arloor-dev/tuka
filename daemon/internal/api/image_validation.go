package api

import (
	"bytes"
	"errors"
	"fmt"
	"image"
	_ "image/gif"
	_ "image/jpeg"
	"image/png"
	"net/http"
	"strings"

	"golang.org/x/image/bmp"
	"golang.org/x/image/tiff"
	_ "golang.org/x/image/webp"
)

const (
	deepSeekMaxImageDimension = 8192
	maxTranscodeDimension     = 16384
	maxTranscodePixels        = 64_000_000
)

type imageMetadata struct {
	MIMEType string
	Size     int64
	Width    int
	Height   int
}

func maxImageDimension(model string) int {
	if model == "deepseek" {
		return deepSeekMaxImageDimension
	}
	return 0
}

func validateImageBytes(data []byte, declaredMIME string, maxDimension int) (image.Config, error) {
	if len(data) == 0 || len(data) > maxImageBytes {
		return image.Config{}, errors.New("图片为空或超过 10 MiB")
	}
	if detected := http.DetectContentType(data); detected != declaredMIME {
		return image.Config{}, errors.New("图片实际格式与声明格式不一致")
	}
	config, format, err := image.DecodeConfig(bytes.NewReader(data))
	if err != nil || config.Width <= 0 || config.Height <= 0 {
		return image.Config{}, errors.New("图片内容无法解析")
	}
	if !imageFormatMatchesMIME(format, declaredMIME) {
		return image.Config{}, errors.New("图片实际格式与声明格式不一致")
	}
	if err := validateImageDimensions(config.Width, config.Height, maxDimension); err != nil {
		return config, err
	}
	return config, nil
}

func validateImageMetadata(metadata imageMetadata, declaredMIME string, maxDimension int) error {
	if metadata.MIMEType != declaredMIME {
		return errors.New("图片实际格式与声明格式不一致")
	}
	if metadata.Size <= 0 || metadata.Size > maxImageBytes {
		return errors.New("图片为空或超过 10 MiB")
	}
	return validateImageDimensions(metadata.Width, metadata.Height, maxDimension)
}

func validateImageDimensions(width, height, maxDimension int) error {
	if width == 0 && height == 0 {
		return nil
	}
	if width <= 0 || height <= 0 {
		return errors.New("图片尺寸元数据无效")
	}
	if maxDimension > 0 && (width > maxDimension || height > maxDimension) {
		return fmt.Errorf(
			"图片尺寸为 %d×%d，最长边不能超过 %d 像素",
			width, height, maxDimension,
		)
	}
	return nil
}

func imageFormatMatchesMIME(format, mimeType string) bool {
	switch strings.ToLower(format) {
	case "jpeg":
		return mimeType == "image/jpeg"
	case "png":
		return mimeType == "image/png"
	case "gif":
		return mimeType == "image/gif"
	case "webp":
		return mimeType == "image/webp"
	default:
		return false
	}
}

func isTIFFMagic(data []byte) bool {
	if len(data) < 4 {
		return false
	}
	return (data[0] == 'I' && data[1] == 'I' && data[2] == 42 && data[3] == 0) ||
		(data[0] == 'M' && data[1] == 'M' && data[2] == 0 && data[3] == 42)
}

// transcodeImageToPNG safely decodes clipboard/local BMP or TIFF images and
// re-encodes them as PNG so downstream storage, display, and model providers
// operate on standard web image formats.
func transcodeImageToPNG(data []byte, sourceMIME string) ([]byte, error) {
	var (
		cfg image.Config
		err error
	)
	switch sourceMIME {
	case "image/bmp":
		cfg, err = bmp.DecodeConfig(bytes.NewReader(data))
	case "image/tiff":
		cfg, err = tiff.DecodeConfig(bytes.NewReader(data))
	default:
		return nil, errors.New("仅支持 JPEG、PNG、WebP、GIF、BMP 或 TIFF 图片")
	}
	if err != nil || cfg.Width <= 0 || cfg.Height <= 0 {
		return nil, errors.New("图片内容无法解析")
	}
	if cfg.Width > maxTranscodeDimension || cfg.Height > maxTranscodeDimension ||
		int64(cfg.Width)*int64(cfg.Height) > maxTranscodePixels {
		return nil, fmt.Errorf("图片尺寸为 %d×%d，超出可处理上限", cfg.Width, cfg.Height)
	}

	var img image.Image
	switch sourceMIME {
	case "image/bmp":
		img, err = bmp.Decode(bytes.NewReader(data))
	case "image/tiff":
		img, err = tiff.Decode(bytes.NewReader(data))
	}
	if err != nil {
		return nil, errors.New("图片内容无法解析")
	}

	var buf bytes.Buffer
	if err := png.Encode(&buf, img); err != nil {
		return nil, errors.New("图片转换为 PNG 失败")
	}
	return buf.Bytes(), nil
}
