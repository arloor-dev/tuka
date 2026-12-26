package tools

import (
	"context"
	"errors"
	"fmt"
	"maps"
	"net/http"
	"os"
	"path/filepath"
	"strings"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"github.com/arloor/tuka/daemon/internal/localmedia"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
	"google.golang.org/adk/v2/tool/toolutils"
	"google.golang.org/genai"
)

const (
	inspectImageName        = "inspect_image"
	maxInspectImageBytes    = 10 << 20
	maxInspectQuestionBytes = 4096
)

type InspectImageSource struct {
	Source string `json:"source" jsonschema:"Image file path, public HTTP(S) URL or local media URI."`
	Label  string `json:"label,omitempty" jsonschema:"Short identifier such as before or after."`
}

type InspectImageInput struct {
	Source   string               `json:"source,omitempty" jsonschema:"Image path (absolute or workspace-relative), public HTTP(S) URL or local media URI."`
	Images   []InspectImageSource `json:"images,omitempty" jsonschema:"One or two ordered images instead of a top-level source."`
	Question string               `json:"question,omitempty" jsonschema:"Optional focus for the inspection or comparison."`
}

type ImageReceipt struct {
	Index          int    `json:"index"`
	Source         string `json:"source"`
	Label          string `json:"label,omitempty"`
	MIMEType       string `json:"mime_type"`
	Width          int    `json:"width"`
	Height         int    `json:"height"`
	SentWidth      int    `json:"sent_width"`
	SentHeight     int    `json:"sent_height"`
	FirstFrameOnly bool   `json:"first_frame_only,omitempty"`
}

type InspectImageOutput struct {
	QueueID  string         `json:"queue_id"`
	Status   string         `json:"status"`
	Images   []ImageReceipt `json:"images"`
	Source   string         `json:"source,omitempty"`
	MIMEType string         `json:"mime_type,omitempty"`
}

// ImageSourceData never enters a tool response or session event.
type ImageSourceData struct {
	Data                    []byte `json:"-"`
	Source, MIMEType, Label string
}

type InspectImageConfig struct {
	Enqueue     func(agent.Context, []ImageSourceData, string) ([]ImageReceipt, error)
	Files       FileServiceConfig
	MaxBytes    int64
	MediaReader func(context.Context, string) ([]byte, string, error)
	Remote      *FetchService
	RunDirs     []string
}

type inspectImageService struct {
	cfg   InspectImageConfig
	files *FileService
}

func NewInspectImageTool(cfg InspectImageConfig) (adktool.Tool, error) {
	s, err := newInspectImageService(cfg)
	if err != nil {
		return nil, err
	}
	fn, err := functiontool.New(functiontool.Config{
		Name:        inspectImageName,
		Description: "Load JPEG, PNG, WebP or GIF (first frame) into your next model request only, alongside the conversation. Use source for one image, or images for an ordered comparison of up to two. Browser and computer subagent screenshot paths can be used directly without copying them into the workspace. Optional question sets the focus. Returns loading metadata, not a description. Images already visible in this request need no reload.",
	}, s.Inspect)
	if err != nil {
		return nil, err
	}
	return inspectImageTool{fn.(imageFunction)}, nil
}

// ADK validates arguments against the published schema before invoking Inspect.
// Normalize legacy calls on a copy, keeping the schema and stored calls intact.
type imageFunction interface {
	adktool.Tool
	Declaration() *genai.FunctionDeclaration
	Run(agent.Context, any) (map[string]any, error)
}

type inspectImageTool struct{ imageFunction }

func (t inspectImageTool) ProcessRequest(_ agent.Context, req *model.LLMRequest) error {
	return toolutils.PackTool(req, t)
}

func (t inspectImageTool) Run(ctx agent.Context, args any) (map[string]any, error) {
	raw, ok := args.(map[string]any)
	if !ok {
		return t.imageFunction.Run(ctx, args)
	}
	input := maps.Clone(raw)
	items := []map[string]any{input}
	switch images := raw["images"].(type) {
	case []map[string]any:
		for _, item := range images {
			items = append(items, maps.Clone(item))
		}
		input["images"] = items[1:]
	case []any:
		normalized := make([]any, len(images))
		for i, value := range images {
			normalized[i] = value
			if item, ok := value.(map[string]any); ok {
				cp := maps.Clone(item)
				normalized[i] = cp
				items = append(items, cp)
			}
		}
		input["images"] = normalized
	}
	for _, item := range items {
		for _, key := range []string{"path", "url"} {
			if value, ok := item[key]; ok {
				if _, exists := item["source"]; exists {
					return nil, toolError(ErrorInvalidArgument, inspectImageName, "provide only one source per image", nil)
				}
				item["source"] = value
				delete(item, key)
			}
		}
	}
	return t.imageFunction.Run(ctx, input)
}

func newInspectImageService(cfg InspectImageConfig) (*inspectImageService, error) {
	if cfg.Enqueue == nil {
		return nil, toolError(ErrorInvalidArgument, inspectImageName, "image queue is required", nil)
	}
	files, err := NewFileService(cfg.Files)
	if err != nil {
		return nil, rewriteToolOperation(err, inspectImageName)
	}
	if cfg.MaxBytes <= 0 {
		cfg.MaxBytes = maxInspectImageBytes
	}
	if cfg.MaxBytes > maxInspectImageBytes {
		return nil, toolError(ErrorInvalidArgument, inspectImageName, "image byte limit exceeds 10 MiB", nil)
	}
	return &inspectImageService{cfg: cfg, files: files}, nil
}

func (s *inspectImageService) Inspect(ctx agent.Context, input InspectImageInput) (InspectImageOutput, error) {
	var out InspectImageOutput
	if err := ctx.Err(); err != nil {
		return out, contextToolError(inspectImageName, err)
	}
	sources := input.Images
	if sources == nil {
		sources = []InspectImageSource{{Source: input.Source}}
	} else if len(sources) < 1 || len(sources) > 2 || input.Source != "" {
		return out, toolError(ErrorInvalidArgument, inspectImageName, "provide source or one to two images", nil)
	}
	question := strings.TrimSpace(input.Question)
	if len(question) > maxInspectQuestionBytes || !utf8.ValidString(question) {
		return out, toolError(ErrorInvalidArgument, inspectImageName, "question must be UTF-8 and at most 4096 bytes", nil)
	}
	for i := range sources {
		item := &sources[i]
		item.Source = strings.TrimSpace(item.Source)
		item.Label = strings.TrimSpace(item.Label)
		if item.Source == "" || len(item.Label) > 256 || !utf8.ValidString(item.Label) {
			return out, toolError(ErrorInvalidArgument, inspectImageName, fmt.Sprintf("image %d: provide a source and an optional label of at most 256 bytes", i+1), nil)
		}
	}
	batch := make([]ImageSourceData, 0, len(sources))
	for i, item := range sources {
		ref := item.Source
		if strings.HasPrefix(ref, asynctask.EvidencePrefix) {
			r, err := asynctask.Caller(ctx, false)
			if err != nil {
				return out, toolError(ErrorNotFound, inspectImageName, "screenshot unavailable", nil)
			}
			item.Source, err = r.M.EvidencePath(r.Owner, ref)
			if err != nil {
				return out, toolError(ErrorNotFound, inspectImageName, "screenshot unavailable", nil)
			}
		}
		img, err := s.load(ctx, item)
		if err != nil {
			if ctx.Err() != nil {
				return out, contextToolError(inspectImageName, ctx.Err())
			}
			var e *ToolError
			if errors.As(err, &e) {
				copy := *e
				copy.Operation = inspectImageName
				copy.Detail = fmt.Sprintf("image %d: %s", i+1, e.Detail)
				return out, &copy
			}
			return out, toolError(ErrorUnavailable, inspectImageName, fmt.Sprintf("image %d could not be loaded", i+1), err)
		}
		if ref != item.Source {
			img.Source = ref
		}
		batch = append(batch, img)
	}
	receipts, err := s.cfg.Enqueue(ctx, batch, question)
	if err != nil {
		return out, err
	}
	out.Status = "queued"
	// ADK strips synthetic function IDs from model-facing responses.
	out.QueueID = ctx.FunctionCallID()
	out.Images = receipts
	if len(receipts) == 1 {
		out.Source = receipts[0].Source
		out.MIMEType = receipts[0].MIMEType
	}
	return out, nil
}

func (s *inspectImageService) load(ctx context.Context, item InspectImageSource) (ImageSourceData, error) {
	var img ImageSourceData
	var err error
	img.Label = item.Label
	source, kind := localmedia.ParseChannelImage(item.Source)
	img.Source = source
	switch kind {
	case localmedia.LocalImage:
		img.Data, img.MIMEType, err = s.files.ReadLocalImage(ctx, source, s.cfg.RunDirs, s.cfg.MaxBytes)
		return img, err
	case localmedia.StoredImage:
		if s.cfg.MediaReader == nil {
			return img, toolError(ErrorUnavailable, inspectImageName, "local media store is not configured", nil)
		}
		img.Source = localmedia.ToDisplayURL(source)
		img.Data, _, err = s.cfg.MediaReader(ctx, source)
		if err != nil {
			return img, toolError(ErrorNotFound, inspectImageName, "local media image not found", err)
		}
	case localmedia.RemoteImage:
		if s.cfg.Remote == nil {
			return img, toolError(ErrorUnavailable, inspectImageName, "image fetcher is not configured", nil)
		}
		img.Data, _, err = s.cfg.Remote.FetchImage(ctx, source)
		if err != nil {
			return img, err
		}
	default:
		return img, toolError(ErrorInvalidArgument, inspectImageName, "invalid image source", nil)
	}
	if int64(len(img.Data)) > s.cfg.MaxBytes {
		return img, toolError(ErrorOutputLimit, inspectImageName, "image exceeds byte limit", nil)
	}
	img.MIMEType, err = classifyInspectImage(img.Data)
	return img, err
}

// ReadChannelImage treats explicit parent paths in outbound Markdown like
// absolute paths. Ordinary relative paths retain the workspace symlink check.
func (s *FileService) ReadChannelImage(ctx context.Context, path string, runDirs []string) ([]byte, string, error) {
	if strings.HasPrefix(filepath.ToSlash(path), "../") {
		path = filepath.Join(s.workingDirectory, path)
	}
	return s.ReadLocalImage(ctx, path, runDirs, 0)
}

// ReadLocalImage uses the file tool's path rules, with a narrow exception for
// browser and computer run screenshots. A non-positive maxBytes uses 10 MiB.
func (s *FileService) ReadLocalImage(ctx context.Context, path string, runDirs []string, maxBytes int64) ([]byte, string, error) {
	const operation = "read_image"
	if maxBytes <= 0 || maxBytes > maxInspectImageBytes {
		maxBytes = maxInspectImageBytes
	}
	if err := ctx.Err(); err != nil {
		return nil, "", contextToolError(operation, err)
	}
	resolved, err := s.resolveExistingPath(path, operation)
	var file *os.File
	if err != nil {
		originalErr := err
		// Durable subagent artifacts live under the denied app-data directory.
		// Grant only <session>/<run>/screenshots/{shot-,crop-}* images, and use
		// OpenInRoot so symlinks cannot escape into config, tokens, or the DB.
		matched := false
		for _, root := range runDirs {
			rel, relErr := filepath.Rel(root, path)
			parts := strings.Split(filepath.ToSlash(rel), "/")
			ext := strings.ToLower(filepath.Ext(path))
			imageExt := ext == ".png" || ext == ".jpg" || ext == ".jpeg" || ext == ".webp" || ext == ".gif"
			if root == "" || !filepath.IsAbs(path) || relErr != nil || !filepath.IsLocal(rel) || len(parts) != 4 || parts[2] != "screenshots" ||
				(!strings.HasPrefix(parts[3], "shot-") && !strings.HasPrefix(parts[3], "crop-")) || !imageExt {
				continue
			}
			if run := asynctask.Current(ctx); run != nil && !run.Owner.OwnsScreenshot(path) {
				return nil, "", toolError(ErrorNotFound, operation, "screenshot unavailable", nil)
			}
			matched = true
			file, err = os.OpenInRoot(root, rel)
			break
		}
		if !matched {
			return nil, "", rewriteToolOperation(originalErr, operation)
		}
		resolved = path
	} else {
		if isSensitiveFile(resolved) {
			return nil, "", toolError(ErrorPermissionDenied, operation, "sensitive files cannot be read", nil)
		}
		info, statErr := os.Stat(resolved)
		if statErr != nil {
			return nil, "", filesystemToolError(operation, "file is unavailable", statErr)
		}
		if !info.Mode().IsRegular() {
			return nil, "", toolError(ErrorInvalidArgument, operation, "image must be a regular file", nil)
		}
		file, err = os.Open(resolved)
	}
	if err != nil {
		return nil, "", filesystemToolError(operation, "file could not be opened", err)
	}
	defer func() { _ = file.Close() }()
	info, err := file.Stat()
	if err != nil {
		return nil, "", filesystemToolError(operation, "file is unavailable", err)
	}
	if !info.Mode().IsRegular() {
		return nil, "", toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q is not a regular file", path), nil)
	}
	if info.Size() > maxBytes {
		return nil, "", toolError(ErrorOutputLimit, operation, "image exceeds 10 MiB", nil)
	}

	data, overflow, err := readBounded(file, maxBytes)
	if err != nil {
		if ctx.Err() != nil {
			return nil, "", contextToolError(operation, ctx.Err())
		}
		return nil, "", filesystemToolError(operation, "file could not be read", err)
	}
	if overflow {
		return nil, "", toolError(ErrorOutputLimit, operation, "image exceeds 10 MiB", nil)
	}
	if kind := mediaKind(data, resolved); kind == "video" {
		return nil, "", toolError(ErrorUnsupportedMedia, operation, "video files are not supported", nil)
	}
	mimeType, err := classifyInspectImage(data)
	if err != nil {
		return nil, "", err
	}
	return data, mimeType, nil
}

func classifyInspectImage(body []byte) (string, error) {
	if len(body) == 0 {
		return "", toolError(ErrorUnsupportedMedia, inspectImageName, "image is empty", nil)
	}
	sniffed := strings.ToLower(http.DetectContentType(firstBytes(body, 512)))
	if !allowedInspectImageMIME(sniffed) {
		return "", toolError(ErrorUnsupportedMedia, inspectImageName, "only JPEG, PNG, WebP, and GIF images are supported", nil)
	}
	return sniffed, nil
}

func allowedInspectImageMIME(value string) bool {
	switch strings.ToLower(strings.TrimSpace(value)) {
	case "image/jpeg", "image/png", "image/webp", "image/gif":
		return true
	default:
		return false
	}
}
