package api

import (
	"bytes"
	"errors"
	"fmt"
	"image"
	_ "image/gif"
	_ "image/jpeg"
	_ "image/png"
	"net/http"
	"strings"

	_ "golang.org/x/image/webp"
)

const deepSeekMaxImageDimension = 8192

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
