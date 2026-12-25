package asynctask

import (
	"crypto/sha256"
	"fmt"
	"os"
	"path/filepath"
	"strings"

	"github.com/arloor/tuka/daemon/internal/contracts"
	"github.com/google/uuid"
)

// EvidencePrefix reserves a virtual image path. Neither the task output nor
// the event hub needs to expose a daemon path, screenshot bytes or a token.
const EvidencePrefix = "/__tuka_async__/"

type shot struct{ ID, Path string }
type evidence struct {
	dir         string
	shotSeq     int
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
// Keep the opaque references in await_task / Background tool data as the only exported locations.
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
	name := filepath.Base(path)
	if !strings.HasPrefix(name, "shot-") && !strings.HasPrefix(name, "crop-") {
		return
	}
	ext := strings.ToLower(filepath.Ext(name))
	switch ext {
	case ".jpg", ".jpeg", ".png", ".webp", ".gif":
	default:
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
	if len(c.shots) == 32 {
		c.shots = c.shots[1:]
	}
	c.shots = append(c.shots, shot{ID: uuid.NewString() + ext, Path: path})
	c.shotSeq++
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

func (t *task) shotRef(s shot) string { return EvidencePrefix + t.SessionID + "/" + t.ID + "/" + s.ID }

// Resolve only an exact exported reference. The caller still opens the file
// through its existing run-root, size and media checks, never as a workspace file.
func (m *Manager) EvidencePath(o Owner, ref string) (string, error) {
	parts := strings.Split(strings.TrimPrefix(ref, EvidencePrefix), "/")
	if len(parts) != 3 || parts[0] != o.Session {
		return "", ErrMissing
	}
	m.lock("EvidencePath")
	t := m.tasks[parts[1]]
	path := ""
	if t != nil && t.Owner == o && t.Background && !t.Expired {
		for _, s := range t.Shots {
			if t.shotRef(s) == ref {
				path = s.Path
				break
			}
		}
	}
	m.mu.Unlock()
	if path == "" {
		return "", ErrMissing
	}
	key := sha256.Sum256([]byte(o.User + "\x00" + o.Session))
	dir := filepath.Dir(path)
	runDir := filepath.Dir(dir)
	sessionDir := filepath.Dir(runDir)
	if filepath.Base(dir) != "screenshots" || filepath.Base(sessionDir) != fmt.Sprintf("%x", key[:16]) {
		return "", ErrMissing
	}
	real, err := filepath.EvalSymlinks(path)
	root, rootErr := filepath.EvalSymlinks(filepath.Dir(sessionDir))
	if err != nil || rootErr != nil || real != filepath.Join(root, filepath.Base(sessionDir), filepath.Base(runDir), "screenshots", filepath.Base(path)) {
		return "", ErrMissing
	}
	info, err := os.Lstat(path)
	if err != nil || !info.Mode().IsRegular() {
		return "", ErrMissing
	}
	return path, nil
}
