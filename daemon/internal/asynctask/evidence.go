package asynctask

import (
	"crypto/sha256"
	"fmt"
	"maps"
	"os"
	"path/filepath"
	"slices"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
)

// EvidencePrefix is read-only compatibility for links in pre-upgrade conversations.
const EvidencePrefix = "/__tuka_async__/"

type shot struct {
	ID   string `json:"ID,omitempty"` // Only present in legacy records.
	Path string
}
type evidence struct {
	dir         string
	shots       []shot
	stepRecords []contracts.SubagentStepRecord
	usage       *contracts.SubagentUsage
	compaction  *contracts.SubagentCompaction
}

func cloneCompaction(src *contracts.SubagentCompaction) *contracts.SubagentCompaction {
	if src == nil {
		return nil
	}
	cp := *src
	return &cp
}

func (c *Capture) recordStepLocked(step int, action, screenshotPath string) {
	if step <= 0 {
		return
	}
	action = strings.TrimSpace(action)
	screenshotPath = strings.TrimSpace(screenshotPath)
	if action == "" && screenshotPath == "" {
		return
	}
	for i := range c.stepRecords {
		if c.stepRecords[i].Step != step {
			continue
		}
		if strings.EqualFold(action, "crop_screenshot") && !strings.EqualFold(c.stepRecords[i].Action, "crop_screenshot") {
			return
		}
		if action != "" {
			c.stepRecords[i].Action = action
		}
		if screenshotPath != "" {
			c.stepRecords[i].ScreenshotPath = screenshotPath
		}
		return
	}
	if action == "" {
		action = "screenshot"
	}
	if len(c.stepRecords) >= 256 {
		return
	}
	c.stepRecords = append(c.stepRecords, contracts.SubagentStepRecord{
		Step:           step,
		Action:         action,
		ScreenshotPath: screenshotPath,
	})
}

func (c *Capture) BindJournal(dir string) {
	if !filepath.IsAbs(dir) {
		return
	}
	c.mu.Lock()
	defer c.mu.Unlock()
	c.dir = filepath.Clean(dir)
}

// Child models may echo journal paths in their natural-language summary.
// Keep progress and task-list previews free of internal paths.
func publicText(text, dir string) string {
	if dir == "" {
		return text
	}
	run := filepath.Dir(dir)
	text = strings.ReplaceAll(text, run, "[subagent]")
	return strings.ReplaceAll(text, filepath.ToSlash(run), "[subagent]")
}

func (c *Capture) Screenshot(_, _, _ string, step int, action, path string) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if !filepath.IsAbs(path) || filepath.Dir(path) != c.dir || filepath.Clean(path) != path {
		return
	}
	if !screenshotName(filepath.Base(path)) {
		return
	}
	if step > 0 {
		c.recordStepLocked(step, clip(publicText(action, c.dir), 256), path)
	}
	for _, s := range c.shots {
		if path == s.Path {
			return
		}
	}
	c.shots = append(c.shots, shot{Path: path})
}

// Journal callbacks carry cumulative snapshots, not deltas. Late callbacks
// must not replace a newer snapshot or charge the same tokens twice.
func (c *Capture) Usage(_, _, _ string, u contracts.SubagentUsage) {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.usage != nil && (u.TotalTokens < c.usage.TotalTokens || u == *c.usage) {
		return
	}
	c.usage = &u
}

func (c *Capture) Compaction(info contracts.SubagentCompaction) {
	c.mu.Lock()
	defer c.mu.Unlock()
	cp := info
	c.compaction = &cp
	c.dirty = true
}

func screenshotName(name string) bool {
	if !strings.HasPrefix(name, "shot-") && !strings.HasPrefix(name, "crop-") {
		return false
	}
	switch strings.ToLower(filepath.Ext(name)) {
	case ".jpg", ".jpeg", ".png", ".webp", ".gif":
		return true
	}
	return false
}

// SubagentModelResult projects a completed tool result without mutating the
// original event (also used by the UI, replay and automatic image injection).
func SubagentModelResult(result map[string]any) map[string]any {
	if IsReceipt(result) {
		return result
	}
	out := maps.Clone(result)
	if out["partial"] == false {
		delete(out, "partial")
	}
	if reason := out["stop_reason"]; reason == "" || reason == "completed" {
		delete(out, "stop_reason")
	}
	for _, key := range []string{"blockers", "changed_files"} {
		if len(stringsOf(out[key])) == 0 {
			delete(out, key)
		}
	}
	for _, key := range []string{
		"steps", "step", "action", "step_records", "verification", "usage", "compaction",
		"run_id", "subagent_app_name", "subagent_session_id", "model", "trace_path",
		"profile", "mode", "browser", "platform", "screenshots", "selected_screenshots",
	} {
		delete(out, key)
	}
	// Full/legacy results use the captured paths as the authority. A partial
	// journal may lack metadata for some captures; keep those paths usable.
	if _, hasList := result["screenshots"]; hasList {
		delete(out, "screenshot_details")
		if paths := stringsOf(result["screenshots"]); len(paths) != 0 {
			out["screenshot_details"] = orderedDetails(paths, result["screenshot_details"])
		}
	}
	if selected := SelectedScreenshots(result); len(selected) != 0 {
		out["selected_screenshots"] = selected
	}
	return out
}

func orderedDetails(paths []string, raw any) []any {
	records, _ := raw.([]any)
	byPath := make(map[string]any, len(records))
	for _, record := range records {
		detail, _ := record.(map[string]any)
		if path, _ := detail["path"].(string); path != "" {
			byPath[path] = detail
		}
	}
	details := make([]any, 0, len(paths))
	for _, path := range paths {
		detail := byPath[path]
		if detail == nil {
			detail = map[string]any{"path": path}
		}
		details = append(details, detail)
	}
	return details
}

// SelectedScreenshots resolves a child selection only against the same result's captures.
func SelectedScreenshots(result map[string]any) []string {
	paths := stringsOf(result["selected_screenshots"])
	if len(paths) == 0 {
		return nil
	}
	shots := stringsOf(result["screenshots"])
	if _, legacy := result["screenshots"]; !legacy {
		records, _ := result["screenshot_details"].([]any)
		for _, record := range records {
			detail, _ := record.(map[string]any)
			if path, _ := detail["path"].(string); path != "" {
				shots = append(shots, path)
			}
		}
	}
	var selected []string
	for _, path := range paths {
		if filepath.IsAbs(path) && filepath.Clean(path) == path && screenshotName(filepath.Base(path)) && slices.Contains(shots, path) {
			selected = append(selected, path)
		}
	}
	return selected
}

// Restore only captured images in redacted summaries, including persisted
// tasks. Other journal files (e.g. events.jsonl) stay redacted.
func (t *task) addScreenshots(result map[string]any) {
	if len(t.Shots) == 0 {
		return
	}
	paths := make([]string, 0, len(t.Shots))
	summary, _ := result["summary"].(string)
	for _, shot := range t.Shots {
		paths = append(paths, shot.Path)
		name := publicText(shot.Path, filepath.Dir(shot.Path))
		summary = strings.ReplaceAll(summary, name, shot.Path)
		if slash := filepath.ToSlash(name); slash != name {
			summary = strings.ReplaceAll(summary, slash, shot.Path)
		}
	}
	result["screenshots"] = paths
	if summary != "" {
		result["summary"] = summary
	}

	if selected := SelectedScreenshots(t.UIResult); len(selected) != 0 {
		result["selected_screenshots"] = selected
	}
	// Preserve capture order even if the journal records arrive out of order.
	if records := t.UIResult["screenshot_details"]; records != nil {
		result["screenshot_details"] = orderedDetails(paths, records)
	}
}

// Resolve only an exact exported reference. The caller still opens the file
// through its existing run-root, size and media checks, never as a workspace file.
func (m *Manager) EvidencePath(o Owner, ref string) (string, error) {
	suffix, ok := strings.CutPrefix(ref, EvidencePrefix)
	parts := strings.Split(suffix, "/")
	if !ok || len(parts) != 3 || parts[0] != o.Session {
		return "", ErrMissing
	}
	m.lock("EvidencePath")
	t := m.tasks[parts[1]]
	path := ""
	if t != nil && t.Owner == o && t.SessionID == parts[0] && t.ID == parts[1] && t.Background && !t.Expired {
		for _, s := range t.Shots {
			if s.ID != "" && s.ID == parts[2] {
				path = s.Path
				break
			}
		}
	}
	m.mu.Unlock()
	if path == "" || !o.OwnsScreenshot(path) {
		return "", ErrMissing
	}
	return path, nil
}

// OwnsScreenshot checks the parent session directory used by subagentrun.New.
// Callers must also restrict the file to their configured run roots.
func (o Owner) OwnsScreenshot(path string) bool {
	key := sha256.Sum256([]byte(o.User + "\x00" + o.Session))
	dir := filepath.Dir(path)
	runDir := filepath.Dir(dir)
	sessionDir := filepath.Dir(runDir)
	if filepath.Base(dir) != "screenshots" || filepath.Base(sessionDir) != fmt.Sprintf("%x", key[:16]) {
		return false
	}
	real, err := filepath.EvalSymlinks(path)
	root, rootErr := filepath.EvalSymlinks(filepath.Dir(sessionDir))
	if err != nil || rootErr != nil || real != filepath.Join(root, filepath.Base(sessionDir), filepath.Base(runDir), "screenshots", filepath.Base(path)) {
		return false
	}
	info, err := os.Lstat(path)
	return err == nil && info.Mode().IsRegular()
}
