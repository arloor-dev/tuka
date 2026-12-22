package workspace

import (
	"bytes"
	"context"
	"fmt"
	"io"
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

type GitRepoStatus struct {
	Name         string          `json:"name"`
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
	Repos        []GitRepoStatus `json:"repos,omitempty"`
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

func gitRepoRoots(ctx context.Context, roots []string) []string {
	seen := make(map[string]struct{}, len(roots))
	result := make([]string, 0, len(roots))
	for _, root := range roots {
		root = strings.TrimSpace(root)
		if root == "" {
			continue
		}
		out, err := runGit(ctx, root, "rev-parse", "--show-toplevel")
		if err != nil {
			continue
		}
		repoRoot := filepath.Clean(strings.TrimSpace(out))
		if repoRoot == "" {
			continue
		}
		key := repoRoot
		if os.PathSeparator == '\\' {
			key = strings.ToLower(key)
		}
		if _, dup := seen[key]; dup {
			continue
		}
		seen[key] = struct{}{}
		result = append(result, repoRoot)
	}
	return result
}

func isAllowedWorkspacePath(fullPath string, roots, denied []string) bool {
	if len(roots) > 0 {
		inRoot := false
		for _, r := range roots {
			r = strings.TrimSpace(r)
			if r != "" && Within(r, fullPath) {
				inRoot = true
				break
			}
		}
		if !inRoot {
			return false
		}
	}
	for _, d := range denied {
		d = strings.TrimSpace(d)
		if d != "" && Within(d, fullPath) {
			return false
		}
	}
	return true
}

func loadSingleGitRepo(ctx context.Context, repoRoot string, roots, denied []string) GitRepoStatus {
	repoName := filepath.Base(repoRoot)
	if repoName == "" || repoName == "." || repoName == string(filepath.Separator) {
		repoName = repoRoot
	}
	repo := GitRepoStatus{
		Name:  repoName,
		Root:  repoRoot,
		Files: []GitFileChange{},
	}

	raw, err := runGit(ctx, repoRoot, "status", "--porcelain=v1", "-b", "-z", "--untracked-files=all")
	if err != nil {
		repo.Error = err.Error()
		return repo
	}

	var tmp GitStatus
	tokens := strings.Split(raw, "\x00")
	for i := 0; i < len(tokens); i++ {
		tok := tokens[i]
		if tok == "" {
			continue
		}
		if i == 0 && strings.HasPrefix(tok, "## ") {
			parseBranchHeader(tok[3:], &tmp)
			repo.Branch = tmp.Branch
			repo.Ahead = tmp.Ahead
			repo.Behind = tmp.Behind
			continue
		}
		if len(tok) < 4 {
			continue
		}
		xy := tok[:2]
		pathPart := tok[3:]
		// With -z, rename/copy entries emit destination first, followed by source as next NUL token.
		if (xy[0] == 'R' || xy[0] == 'C' || xy[1] == 'R' || xy[1] == 'C') && i+1 < len(tokens) {
			i++
		}
		if pathPart == "" {
			continue
		}
		fullPath := filepath.Join(repoRoot, filepath.FromSlash(pathPart))
		if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
			continue
		}
		change := GitFileChange{
			Path:   pathPart,
			Status: normalizePorcelainStatus(xy),
			Staged: xy[0] != ' ' && xy[0] != '?',
		}
		repo.Files = append(repo.Files, change)
	}

	// Collect line diff counts via `git diff --numstat -z HEAD` (fallback for unborn HEAD).
	numstat := map[string][2]int{}
	if out, err := runGit(ctx, repoRoot, "diff", "--numstat", "-z", "HEAD"); err == nil {
		parseNumstatZ(out, numstat)
	} else {
		if out1, err1 := runGit(ctx, repoRoot, "diff", "--numstat", "-z"); err1 == nil {
			parseNumstatZ(out1, numstat)
		}
		if out2, err2 := runGit(ctx, repoRoot, "diff", "--cached", "--numstat", "-z"); err2 == nil {
			parseNumstatZ(out2, numstat)
		}
	}

	for i := range repo.Files {
		if stats, ok := numstat[repo.Files[i].Path]; ok {
			repo.Files[i].Added = stats[0]
			repo.Files[i].Removed = stats[1]
		} else if repo.Files[i].Status == "?" {
			// Estimate added lines for untracked UTF-8 text files.
			fullPath := filepath.Join(repoRoot, filepath.FromSlash(repo.Files[i].Path))
			if info, err := os.Stat(fullPath); err == nil && info.Mode().IsRegular() && info.Size() <= 256<<10 {
				if data, err := readBoundedFile(fullPath, 256<<10); err == nil && utf8.Valid(data) && bytes.IndexByte(data, 0) < 0 {
					repo.Files[i].Added = countLines(string(data))
				}
			}
		}
		repo.TotalAdded += repo.Files[i].Added
		repo.TotalRemoved += repo.Files[i].Removed
	}

	sort.Slice(repo.Files, func(i, j int) bool {
		return repo.Files[i].Path < repo.Files[j].Path
	})
	if len(repo.Files) > maxGitFilesListed {
		repo.Files = repo.Files[:maxGitFilesListed]
	}
	repo.Dirty = len(repo.Files) > 0

	if repo.Branch == "" || repo.Branch == "HEAD" {
		if sha, err := runGit(ctx, repoRoot, "rev-parse", "--short", "HEAD"); err == nil {
			sha = strings.TrimSpace(sha)
			if sha != "" {
				repo.Branch = "detached@" + sha
			}
		}
	}
	return repo
}

// LoadGitStatus inspects all deduplicated Git repositories among roots.
func LoadGitStatus(ctx context.Context, roots []string) GitStatus {
	return LoadGitStatusScoped(ctx, roots, nil)
}

// LoadGitStatusScoped inspects all deduplicated Git repositories among roots while
// enforcing workspace root and denied-directory boundaries.
func LoadGitStatusScoped(ctx context.Context, roots, denied []string) GitStatus {
	status := GitStatus{Files: []GitFileChange{}}
	repoRoots := gitRepoRoots(ctx, roots)
	if len(repoRoots) == 0 {
		return status
	}
	repos := make([]GitRepoStatus, 0, len(repoRoots))
	for _, repoRoot := range repoRoots {
		repos = append(repos, loadSingleGitRepo(ctx, repoRoot, roots, denied))
	}
	primary := repos[0]
	status.IsRepo = true
	status.Root = primary.Root
	status.Branch = primary.Branch
	status.Ahead = primary.Ahead
	status.Behind = primary.Behind
	status.Files = primary.Files
	status.Error = primary.Error
	status.Repos = repos
	for _, r := range repos {
		if r.Dirty {
			status.Dirty = true
		}
		status.TotalAdded += r.TotalAdded
		status.TotalRemoved += r.TotalRemoved
	}
	return status
}

// LoadGitDiff returns a unified diff for a specific file relative to the primary Git repo root.
func LoadGitDiff(ctx context.Context, roots []string, relPath string) (GitDiffResult, error) {
	return LoadGitDiffScoped(ctx, roots, nil, "", relPath)
}

// LoadGitDiffForRepo returns a unified diff for a specific file inside the requested
// workspace Git repository (or the primary repository when requestedRepo is empty).
func LoadGitDiffForRepo(ctx context.Context, roots []string, requestedRepo, relPath string) (GitDiffResult, error) {
	return LoadGitDiffScoped(ctx, roots, nil, requestedRepo, relPath)
}

// LoadGitDiffScoped enforces workspace root, denied-directory, literal pathspec,
// untracked-file verification, and bounded file read limits.
func LoadGitDiffScoped(ctx context.Context, roots, denied []string, requestedRepo, relPath string) (GitDiffResult, error) {
	relPath = strings.TrimSpace(relPath)
	if relPath == "" {
		return GitDiffResult{}, fmt.Errorf("文件路径不能为空")
	}
	repoRoots := gitRepoRoots(ctx, roots)
	if len(repoRoots) == 0 {
		return GitDiffResult{}, fmt.Errorf("当前工作区不是 Git 仓库")
	}
	repoRoot := repoRoots[0]
	if trimmedRepo := strings.TrimSpace(requestedRepo); trimmedRepo != "" {
		cleanedRepo := filepath.Clean(trimmedRepo)
		matched := ""
		for _, candidate := range repoRoots {
			if candidate == cleanedRepo || (os.PathSeparator == '\\' && strings.EqualFold(candidate, cleanedRepo)) {
				matched = candidate
				break
			}
		}
		if matched == "" {
			return GitDiffResult{}, fmt.Errorf("仓库路径不在当前工作区范围内")
		}
		repoRoot = matched
	}
	cleaned := filepath.Clean(filepath.FromSlash(relPath))
	if cleaned == "." || filepath.IsAbs(cleaned) || strings.HasPrefix(cleaned, "..") {
		return GitDiffResult{}, fmt.Errorf("非法文件路径")
	}
	fullPath := filepath.Join(repoRoot, cleaned)
	if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
		return GitDiffResult{}, fmt.Errorf("路径超出当前工作区范围")
	}
	if info, statErr := os.Lstat(fullPath); statErr == nil && info.IsDir() {
		return GitDiffResult{}, fmt.Errorf("不支持对目录查看 Diff")
	}
	slashPath := filepath.ToSlash(cleaned)
	literalSpec := ":(literal)" + slashPath

	diffOut, err := runGit(ctx, repoRoot, "diff", "--no-color", "HEAD", "--", literalSpec)
	if err != nil {
		// Unborn repository without HEAD commit: combine staged and unstaged diffs.
		cached, _ := runGit(ctx, repoRoot, "diff", "--no-color", "--cached", "--", literalSpec)
		unstaged, _ := runGit(ctx, repoRoot, "diff", "--no-color", "--", literalSpec)
		diffOut = strings.TrimSpace(cached + "\n" + unstaged)
	}

	if strings.TrimSpace(diffOut) == "" {
		// Only synthesize new-file diff when Git confirms this exact file is untracked.
		stOut, stErr := runGit(ctx, repoRoot, "status", "--porcelain=v1", "-z", "--untracked-files=all", "--", literalSpec)
		if stErr == nil && strings.HasPrefix(stOut, "?? ") {
			if info, statErr := os.Lstat(fullPath); statErr == nil && info.Mode().IsRegular() {
				data, readErr := readBoundedFile(fullPath, maxGitDiffBytes+1)
				if readErr == nil && utf8.Valid(data) && bytes.IndexByte(data, 0) < 0 {
					diffOut = syntheticNewFileDiff(slashPath, string(data))
				} else if readErr == nil {
					diffOut = fmt.Sprintf("Binary file %s (%d bytes)", slashPath, info.Size())
				}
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

func readBoundedFile(path string, maxBytes int64) ([]byte, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()
	return io.ReadAll(io.LimitReader(f, maxBytes))
}

func parseNumstatZ(raw string, out map[string][2]int) {
	tokens := strings.Split(raw, "\x00")
	for i := 0; i < len(tokens); i++ {
		tok := tokens[i]
		if tok == "" {
			continue
		}
		parts := strings.SplitN(tok, "\t", 3)
		if len(parts) < 3 {
			continue
		}
		added, err1 := strconv.Atoi(parts[0])
		removed, err2 := strconv.Atoi(parts[1])
		path := parts[2]
		if path == "" && i+2 < len(tokens) {
			// Rename in --numstat -z: "<added>\t<removed>\t\0<old>\0<new>\0"
			path = tokens[i+2]
			i += 2
		}
		if err1 != nil || err2 != nil || path == "" {
			continue
		}
		cur := out[path]
		cur[0] += added
		cur[1] += removed
		out[path] = cur
	}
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
