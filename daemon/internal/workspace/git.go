package workspace

import (
	"bytes"
	"context"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"sort"
	"strconv"
	"strings"
	"time"
	"unicode/utf8"
)

const (
	gitCommandTimeout = 4 * time.Second
	maxGitDiffBytes   = 128 << 10
	maxGitFilesListed = 200
)

type GitFileChange struct {
	Path    string `json:"path"`
	Status  string `json:"status"`
	Staged  bool   `json:"staged"`
	Added   int    `json:"added"`
	Removed int    `json:"removed"`
}

type GitStatus struct {
	IsRepo       bool            `json:"isRepo"`
	Root         string          `json:"root"`
	Branch       string          `json:"branch"`
	Dirty        bool            `json:"dirty"`
	Ahead        int             `json:"ahead"`
	Behind       int             `json:"behind"`
	Files        []GitFileChange `json:"files"`
	TotalAdded   int             `json:"totalAdded"`
	TotalRemoved int             `json:"totalRemoved"`
	Error        string          `json:"error,omitempty"`
}

type GitDiffResult struct {
	Path      string `json:"path"`
	Diff      string `json:"diff"`
	Truncated bool   `json:"truncated"`
}

func runGit(ctx context.Context, dir string, args ...string) (string, error) {
	cctx, cancel := context.WithTimeout(ctx, gitCommandTimeout)
	defer cancel()
	cmd := exec.CommandContext(cctx, "git", append([]string{"-C", dir}, args...)...)
	hideGitWindow(cmd)
	var out, errBuf bytes.Buffer
	cmd.Stdout = &out
	cmd.Stderr = &errBuf
	err := cmd.Run()
	if err != nil {
		msg := strings.TrimSpace(errBuf.String())
		if msg == "" {
			msg = err.Error()
		}
		return "", fmt.Errorf("%s", msg)
	}
	return out.String(), nil
}

func gitRepoRoot(ctx context.Context, roots []string) (string, bool) {
	for _, root := range roots {
		root = strings.TrimSpace(root)
		if root == "" {
			continue
		}
		out, err := runGit(ctx, root, "rev-parse", "--show-toplevel")
		if err == nil {
			repoRoot := strings.TrimSpace(out)
			if repoRoot != "" {
				return repoRoot, true
			}
		}
	}
	return "", false
}

// LoadGitStatus inspects the primary Git repository among roots.
func LoadGitStatus(ctx context.Context, roots []string) GitStatus {
	status := GitStatus{Files: []GitFileChange{}}
	repoRoot, ok := gitRepoRoot(ctx, roots)
	if !ok {
		return status
	}
	status.IsRepo = true
	status.Root = repoRoot

	raw, err := runGit(ctx, repoRoot, "status", "--porcelain=v1", "-b", "--untracked-files=all")
	if err != nil {
		status.Error = err.Error()
		return status
	}

	lines := strings.Split(strings.ReplaceAll(raw, "\r\n", "\n"), "\n")
	for i, line := range lines {
		if i == 0 && strings.HasPrefix(line, "## ") {
			parseBranchHeader(line[3:], &status)
			continue
		}
		if len(line) < 4 {
			continue
		}
		xy := line[:2]
		pathPart := strings.TrimSpace(line[3:])
		if idx := strings.Index(pathPart, " -> "); idx >= 0 {
			pathPart = strings.TrimSpace(pathPart[idx+4:])
		}
		pathPart = strings.Trim(pathPart, "\"")
		if pathPart == "" {
			continue
		}
		change := GitFileChange{
			Path:   pathPart,
			Status: normalizePorcelainStatus(xy),
			Staged: xy[0] != ' ' && xy[0] != '?',
		}
		status.Files = append(status.Files, change)
	}

	// Collect line diff counts via `git diff --numstat HEAD` (fallback for unborn HEAD).
	numstat := map[string][2]int{}
	if out, err := runGit(ctx, repoRoot, "diff", "--numstat", "HEAD"); err == nil {
		parseNumstat(out, numstat)
	} else {
		if out1, err1 := runGit(ctx, repoRoot, "diff", "--numstat"); err1 == nil {
			parseNumstat(out1, numstat)
		}
		if out2, err2 := runGit(ctx, repoRoot, "diff", "--cached", "--numstat"); err2 == nil {
			parseNumstat(out2, numstat)
		}
	}

	for i := range status.Files {
		if stats, ok := numstat[status.Files[i].Path]; ok {
			status.Files[i].Added = stats[0]
			status.Files[i].Removed = stats[1]
		} else if status.Files[i].Status == "?" {
			// Estimate added lines for untracked UTF-8 text files.
			fullPath := filepath.Join(repoRoot, filepath.FromSlash(status.Files[i].Path))
			if info, err := os.Stat(fullPath); err == nil && info.Mode().IsRegular() && info.Size() <= 256<<10 {
				if data, err := os.ReadFile(fullPath); err == nil && utf8.Valid(data) && bytes.IndexByte(data, 0) < 0 {
					status.Files[i].Added = countLines(string(data))
				}
			}
		}
		status.TotalAdded += status.Files[i].Added
		status.TotalRemoved += status.Files[i].Removed
	}

	sort.Slice(status.Files, func(i, j int) bool {
		return status.Files[i].Path < status.Files[j].Path
	})
	if len(status.Files) > maxGitFilesListed {
		status.Files = status.Files[:maxGitFilesListed]
	}
	status.Dirty = len(status.Files) > 0

	if status.Branch == "" || status.Branch == "HEAD" {
		if sha, err := runGit(ctx, repoRoot, "rev-parse", "--short", "HEAD"); err == nil {
			sha = strings.TrimSpace(sha)
			if sha != "" {
				status.Branch = "detached@" + sha
			}
		}
	}
	return status
}

// LoadGitDiff returns a unified diff for a specific file relative to the Git repo root.
func LoadGitDiff(ctx context.Context, roots []string, relPath string) (GitDiffResult, error) {
	relPath = strings.TrimSpace(relPath)
	if relPath == "" {
		return GitDiffResult{}, fmt.Errorf("文件路径不能为空")
	}
	repoRoot, ok := gitRepoRoot(ctx, roots)
	if !ok {
		return GitDiffResult{}, fmt.Errorf("当前工作区不是 Git 仓库")
	}
	cleaned := filepath.Clean(filepath.FromSlash(relPath))
	if filepath.IsAbs(cleaned) || strings.HasPrefix(cleaned, "..") {
		return GitDiffResult{}, fmt.Errorf("非法文件路径")
	}
	fullPath := filepath.Join(repoRoot, cleaned)
	if !Within(repoRoot, fullPath) {
		return GitDiffResult{}, fmt.Errorf("路径超出当前仓库范围")
	}
	slashPath := filepath.ToSlash(cleaned)

	diffOut, err := runGit(ctx, repoRoot, "diff", "--no-color", "HEAD", "--", slashPath)
	if err != nil {
		// Unborn repository without HEAD commit: combine staged and unstaged diffs.
		cached, _ := runGit(ctx, repoRoot, "diff", "--no-color", "--cached", "--", slashPath)
		unstaged, _ := runGit(ctx, repoRoot, "diff", "--no-color", "--", slashPath)
		diffOut = strings.TrimSpace(cached + "\n" + unstaged)
	}

	if strings.TrimSpace(diffOut) == "" {
		// Check if this is an untracked regular text file.
		if info, statErr := os.Stat(fullPath); statErr == nil && info.Mode().IsRegular() {
			data, readErr := os.ReadFile(fullPath)
			if readErr == nil && utf8.Valid(data) && bytes.IndexByte(data, 0) < 0 {
				diffOut = syntheticNewFileDiff(slashPath, string(data))
			} else if readErr == nil {
				diffOut = fmt.Sprintf("Binary file %s (%d bytes)", slashPath, info.Size())
			}
		}
	}

	truncated := false
	if len(diffOut) > maxGitDiffBytes {
		cut := maxGitDiffBytes
		for cut > 0 && !utf8.RuneStart(diffOut[cut]) {
			cut--
		}
		diffOut = diffOut[:cut] + "\n... (diff truncated)"
		truncated = true
	}

	return GitDiffResult{
		Path:      slashPath,
		Diff:      diffOut,
		Truncated: truncated,
	}, nil
}

func parseBranchHeader(header string, status *GitStatus) {
	header = strings.TrimSpace(header)
	if strings.HasPrefix(header, "No commits yet on ") {
		status.Branch = strings.TrimSpace(strings.TrimPrefix(header, "No commits yet on "))
		return
	}
	if strings.HasPrefix(header, "HEAD (no branch)") {
		status.Branch = "HEAD"
		return
	}
	branchPart := header
	if idx := strings.Index(header, " ["); idx >= 0 {
		bracket := strings.TrimSuffix(strings.TrimSpace(header[idx+2:]), "]")
		branchPart = header[:idx]
		for _, tok := range strings.Split(bracket, ",") {
			tok = strings.TrimSpace(tok)
			if strings.HasPrefix(tok, "ahead ") {
				status.Ahead, _ = strconv.Atoi(strings.TrimSpace(strings.TrimPrefix(tok, "ahead ")))
			} else if strings.HasPrefix(tok, "behind ") {
				status.Behind, _ = strconv.Atoi(strings.TrimSpace(strings.TrimPrefix(tok, "behind ")))
			}
		}
	}
	if idx := strings.Index(branchPart, "..."); idx >= 0 {
		branchPart = branchPart[:idx]
	}
	status.Branch = strings.TrimSpace(branchPart)
}

func normalizePorcelainStatus(xy string) string {
	if xy == "??" {
		return "?"
	}
	if strings.Contains(xy, "U") || xy == "AA" || xy == "DD" {
		return "U"
	}
	if xy[0] == 'R' || xy[1] == 'R' {
		return "R"
	}
	if xy[0] == 'A' {
		return "A"
	}
	if xy[0] == 'D' || xy[1] == 'D' {
		return "D"
	}
	return "M"
}

func parseNumstat(raw string, out map[string][2]int) {
	for _, line := range strings.Split(strings.ReplaceAll(raw, "\r\n", "\n"), "\n") {
		if strings.TrimSpace(line) == "" {
			continue
		}
		parts := strings.SplitN(line, "\t", 3)
		if len(parts) < 3 {
			continue
		}
		added, err1 := strconv.Atoi(parts[0])
		removed, err2 := strconv.Atoi(parts[1])
		if err1 != nil || err2 != nil {
			continue
		}
		path := strings.TrimSpace(parts[2])
		cur := out[path]
		cur[0] += added
		cur[1] += removed
		out[path] = cur
	}
}

func countLines(content string) int {
	if content == "" {
		return 0
	}
	normalized := strings.ReplaceAll(content, "\r\n", "\n")
	n := strings.Count(normalized, "\n")
	if !strings.HasSuffix(normalized, "\n") {
		n++
	}
	return n
}

func syntheticNewFileDiff(slashPath, content string) string {
	normalized := strings.ReplaceAll(content, "\r\n", "\n")
	lines := strings.Split(normalized, "\n")
	if len(lines) > 0 && lines[len(lines)-1] == "" {
		lines = lines[:len(lines)-1]
	}
	var b strings.Builder
	fmt.Fprintf(&b, "--- /dev/null\n+++ b/%s\n@@ -0,0 +1,%d @@\n", slashPath, len(lines))
	for _, l := range lines {
		b.WriteByte('+')
		b.WriteString(l)
		b.WriteByte('\n')
	}
	return b.String()
}
