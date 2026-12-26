package subagentvision

import (
	"bytes"
	"encoding/json"
	"fmt"
	"io"
	"os"
	"path"
	"path/filepath"
	"runtime"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/asynctask"
	"google.golang.org/adk/v2/agent"
	"google.golang.org/adk/v2/model"
)

const SelectionInstruction = `需主代理看图时，在汇报末行按优先级列出本次截图文件名（最多两张）：<selected_screenshots>["shot-1.png","crop-2.png"]</selected_screenshots>`

// SplitSelection accepts only a standalone trailer. File paths always come
// from the run's capture list, never from text supplied by the model.
func SplitSelection(summary string, shots []string) (string, []string) {
	text := strings.TrimSpace(summary)
	i := strings.LastIndexByte(text, '\n')
	line := strings.TrimPrefix(strings.TrimSpace(text[i+1:]), `\`)
	raw, ok := strings.CutPrefix(line, "<selected_screenshots>")
	if !ok || !strings.HasSuffix(raw, "</selected_screenshots>") {
		return summary, nil
	}
	raw = strings.TrimSuffix(strings.TrimSuffix(raw, "</selected_screenshots>"), `\`)
	var refs []string
	if json.Unmarshal([]byte(raw), &refs) != nil || refs == nil {
		return summary, nil
	}
	var selected []string
	for _, ref := range refs {
		key := selectionPathKey(ref)
		if key == "." || key == ".." || strings.HasPrefix(key, "../") {
			continue
		}
		// Require a complete path for absolute references. Relative references
		// may omit leading directories, but must match whole path components.
		relative := !path.IsAbs(key) && !filepath.IsAbs(key)
		for _, shot := range shots {
			captured := selectionPathKey(shot)
			if captured == key || (relative && strings.HasSuffix(captured, "/"+key)) {
				if !slices.Contains(selected, shot) {
					selected = append(selected, shot)
				}
				break
			}
		}
		if len(selected) == maxPendingImages {
			break
		}
	}
	return strings.TrimSpace(text[:i+1]), selected
}

// Compare lexically without probing model-provided paths on disk.
func selectionPathKey(ref string) string {
	key := path.Clean(strings.ReplaceAll(strings.TrimSpace(ref), `\`, "/"))
	if runtime.GOOS == "windows" {
		key = strings.ToLower(key)
	}
	return key
}

// AttachScreenshots uses the same transient image budget and fallback as inspect_image.
func (b *ImageBroker) AttachScreenshots(ctx agent.Context, req *model.LLMRequest, paths []string) {
	if len(paths) == 0 || req == nil {
		return
	}
	// BeforeModel may have already attached inspect_image or a synchronous
	// result. Keep those parts in place, excluding ordinary user attachments.
	var seen [][]byte
	remaining := maxBatchBytes
	for _, content := range req.Contents {
		if content == nil {
			continue
		}
		for _, part := range content.Parts {
			if isEphemeralVisionPart(part) && part.InlineData != nil {
				seen = append(seen, part.InlineData.Data)
				remaining -= len(part.InlineData.Data)
				if len(seen) >= maxPendingImages || remaining <= 0 {
					return
				}
			}
		}
	}
	mk := b.modelKey(ctx, req.Model)
	b.mu.Lock()
	_, disabled := b.disabled[mk]
	b.mu.Unlock()
	if disabled {
		return
	}
	owner := asynctask.Owner{User: ctx.UserID(), Session: ctx.SessionID()}
	attached := len(seen)
	var images []PreparedImage
	for _, path := range paths {
		runDir := filepath.Dir(filepath.Dir(path))
		root := filepath.Dir(filepath.Dir(runDir))
		if !slices.Contains(b.RunDirs, root) || !owner.OwnsScreenshot(path) {
			continue
		}
		rel, err := filepath.Rel(root, path)
		if err != nil {
			continue
		}
		file, err := os.OpenInRoot(root, rel)
		if err != nil {
			continue
		}
		raw, err := io.ReadAll(io.LimitReader(file, maxSourceFileBytes+1))
		file.Close()
		if err != nil || len(raw) > maxSourceFileBytes {
			continue
		}
		img, err := prepareBytes(path, raw, PrepareOptions{})
		if err != nil {
			continue
		}
		if len(img.Data) > remaining || slices.ContainsFunc(seen, func(data []byte) bool {
			return bytes.Equal(data, img.Data)
		}) {
			continue
		}
		img.explicit = true
		img.focus = fmt.Sprintf("subagent screenshot source=%q", path)
		images = append(images, img)
		seen = append(seen, img.Data)
		remaining -= len(img.Data)
		if len(seen) == maxPendingImages {
			break
		}
	}
	if attached == 0 {
		// Inject consumes automatic images newest first. Keep the child's priority.
		slices.Reverse(images)
		b.Inject(ctx, req, images)
		return
	}
	if len(images) == 0 {
		return
	}
	candidate := *req
	appendImages(&candidate, images, attached)
	if b.Fits == nil || b.Fits(ctx, &candidate) {
		req.Contents = candidate.Contents
	}
}
