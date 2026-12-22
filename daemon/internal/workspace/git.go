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
	"sync"
	"time"
	"unicode/utf8"
)

const (
	gitCommandTimeout       = 4 * time.Second
	maxGitDiffBytes         = 128 << 10
	maxGitFilesListed       = 200
	maxSubmoduleDepth       = 2
	maxSubmoduleConcurrency = 6
)

type GitFileChange struct {
	Path         string `json:"path"`
	OriginalPath string `json:"originalPath,omitempty"`
	Status       string `json:"status"`
	Staged       bool   `json:"staged"`
	Added        int    `json:"added"`
	Removed      int    `json:"removed"`
}

type GitSubmodulePointerChange struct {
	OldSHA string `json:"oldSha,omitempty"`
	NewSHA string `json:"newSha,omitempty"`
	Staged bool   `json:"staged,omitempty"`
	// When both sides changed, NewSHA is the index and WorktreeSHA is the checkout.
	WorktreeSHA string `json:"worktreeSha,omitempty"`
}

type GitRepoStatus struct {
	Name             string                     `json:"name"`
	Root             string                     `json:"root"`
	Branch           string                     `json:"branch"`
	Dirty            bool                       `json:"dirty"`
	Ahead            int                        `json:"ahead"`
	Behind           int                        `json:"behind"`
	Files            []GitFileChange            `json:"files"`
	TotalAdded       int                        `json:"totalAdded"`
	TotalRemoved     int                        `json:"totalRemoved"`
	Error            string                     `json:"error,omitempty"`
	IsSubmodule      bool                       `json:"isSubmodule,omitempty"`
	ParentRoot       string                     `json:"parentRoot,omitempty"`
	SubmoduleRelPath string                     `json:"submoduleRelPath,omitempty"`
	PointerChange    *GitSubmodulePointerChange `json:"pointerChange,omitempty"`
}

type submoduleEntry struct {
	relPath    string
	fullPath   string
	parentRoot string
	subState   string
	headSHA    string
	indexSHA   string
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

func repoPathKey(p string) string {
	cleaned := filepath.Clean(p)
	if resolved, err := filepath.EvalSymlinks(cleaned); err == nil {
		cleaned = resolved
	}
	if os.PathSeparator == '\\' {
		return strings.ToLower(cleaned)
	}
	return cleaned
}

func samePath(a, b string) bool {
	return repoPathKey(a) == repoPathKey(b)
}

func isGitRepoDir(dir string) bool {
	info, err := os.Stat(dir)
	if err != nil || !info.IsDir() {
		return false
	}
	_, err = os.Stat(filepath.Join(dir, ".git"))
	return err == nil
}

func zeroToEmpty(sha string) string {
	sha = strings.TrimSpace(sha)
	if sha == "" || strings.Trim(sha, "0") == "" {
		return ""
	}
	return sha
}

func shortCommitSHA(sha string) string {
	sha = zeroToEmpty(sha)
	if len(sha) > 7 {
		return sha[:7]
	}
	return sha
}

func loadSingleGitRepo(ctx context.Context, repoRoot string, roots, denied []string, collectSubmodules bool) (GitRepoStatus, string, []submoduleEntry) {
	repoName := filepath.Base(repoRoot)
	if repoName == "" || repoName == "." || repoName == string(filepath.Separator) {
		repoName = repoRoot
	}
	repo := GitRepoStatus{
		Name:  repoName,
		Root:  repoRoot,
		Files: []GitFileChange{},
	}

	raw, err := runGit(ctx, repoRoot, "status", "--porcelain=v2", "--branch", "-z", "--untracked-files=all")
	if err != nil {
		repo.Error = err.Error()
		return repo, "", nil
	}

	var headOID string
	var submodules []submoduleEntry
	tokens := strings.Split(raw, "\x00")
	for i := 0; i < len(tokens); i++ {
		tok := tokens[i]
		if tok == "" {
			continue
		}
		if strings.HasPrefix(tok, "# ") {
			parsePorcelainV2Header(tok[2:], &repo, &headOID)
			continue
		}
		switch tok[0] {
		case '1':
			// 1 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <path>
			fields := strings.SplitN(tok, " ", 9)
			if len(fields) < 9 {
				continue
			}
			xy, sub := fields[1], fields[2]
			mH, mI, mW := fields[3], fields[4], fields[5]
			hH, hI := fields[6], fields[7]
			pathPart := fields[8]
			if pathPart == "" {
				continue
			}
			fullPath := filepath.Join(repoRoot, filepath.FromSlash(pathPart))
			if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
				continue
			}
			isSubmodule := strings.HasPrefix(sub, "S") || mH == "160000" || mI == "160000" || mW == "160000"
			if collectSubmodules && isSubmodule && isGitRepoDir(fullPath) {
				submodules = append(submodules, submoduleEntry{
					relPath:    pathPart,
					fullPath:   filepath.Clean(fullPath),
					parentRoot: repoRoot,
					subState:   sub,
					headSHA:    hH,
					indexSHA:   hI,
				})
				continue
			}
			repo.Files = append(repo.Files, GitFileChange{
				Path:   pathPart,
				Status: normalizePorcelainV2Status(xy),
				Staged: len(xy) > 0 && xy[0] != '.' && xy[0] != '?',
			})
		case '2':
			// 2 <XY> <sub> <mH> <mI> <mW> <hH> <hI> <X><score> <path>\0<origPath>\0
			fields := strings.SplitN(tok, " ", 10)
			if i+1 >= len(tokens) {
				continue
			}
			i++
			original := tokens[i]
			if len(fields) < 10 {
				continue
			}
			xy, sub := fields[1], fields[2]
			mH, mI, mW := fields[3], fields[4], fields[5]
			hH, hI := fields[6], fields[7]
			pathPart := fields[9]
			status := normalizePorcelainV2Status(xy)
			if pathPart == "" {
				continue
			}
			fullPath := filepath.Join(repoRoot, filepath.FromSlash(pathPart))
			if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
				continue
			}
			isSubmodule := strings.HasPrefix(sub, "S") || mH == "160000" || mI == "160000" || mW == "160000"
			if collectSubmodules && isSubmodule && isGitRepoDir(fullPath) {
				submodules = append(submodules, submoduleEntry{
					relPath:    pathPart,
					fullPath:   filepath.Clean(fullPath),
					parentRoot: repoRoot,
					subState:   sub,
					headSHA:    hH,
					indexSHA:   hI,
				})
				// The parent owns the rename even if the child has no changes.
				if status != "R" {
					continue
				}
			}
			source := filepath.Join(repoRoot, filepath.FromSlash(original))
			if status != "R" || !Within(repoRoot, source) || !isAllowedWorkspacePath(source, roots, denied) {
				original = ""
			}
			repo.Files = append(repo.Files, GitFileChange{
				Path:         pathPart,
				OriginalPath: original,
				Status:       status,
				Staged:       len(xy) > 0 && xy[0] != '.' && xy[0] != '?',
			})
		case 'u':
			// u <XY> <sub> <m1> <m2> <m3> <mW> <h1> <h2> <h3> <path>
			fields := strings.SplitN(tok, " ", 11)
			if len(fields) < 11 {
				continue
			}
			xy := fields[1]
			pathPart := fields[10]
			if pathPart == "" {
				continue
			}
			fullPath := filepath.Join(repoRoot, filepath.FromSlash(pathPart))
			if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
				continue
			}
			repo.Files = append(repo.Files, GitFileChange{
				Path:   pathPart,
				Status: "U",
				Staged: len(xy) > 0 && xy[0] != '.' && xy[0] != '?',
			})
		case '?':
			if len(tok) < 3 {
				continue
			}
			pathPart := tok[2:]
			fullPath := filepath.Join(repoRoot, filepath.FromSlash(pathPart))
			if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
				continue
			}
			repo.Files = append(repo.Files, GitFileChange{
				Path:   pathPart,
				Status: "?",
				Staged: false,
			})
		}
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

	if repo.Branch == "" || repo.Branch == "HEAD" || repo.Branch == "(detached)" {
		if sha := shortCommitSHA(headOID); sha != "" {
			repo.Branch = "detached@" + sha
		} else if sha, err := runGit(ctx, repoRoot, "rev-parse", "--short", "HEAD"); err == nil {
			sha = strings.TrimSpace(sha)
			if sha != "" {
				repo.Branch = "detached@" + sha
			}
		}
	}
	return repo, headOID, submodules
}

func (repo *GitRepoStatus) applySubmodule(e submoduleEntry, checkout string) {
	repo.Name = e.relPath
	repo.IsSubmodule = true
	repo.ParentRoot = e.parentRoot
	repo.SubmoduleRelPath = e.relPath

	head, index := zeroToEmpty(e.headSHA), zeroToEmpty(e.indexSHA)
	checkout = zeroToEmpty(checkout)
	staged := head != index
	// An untracked checkout left by git rm --cached is not an unstaged gitlink.
	unstaged := index != "" && ((checkout != "" && checkout != index) || strings.HasPrefix(e.subState, "SC"))
	if !staged && !unstaged {
		return
	}
	change := &GitSubmodulePointerChange{OldSHA: shortCommitSHA(head), Staged: staged}
	if staged {
		change.NewSHA = shortCommitSHA(index)
		if unstaged {
			change.WorktreeSHA = shortCommitSHA(checkout)
		}
	} else {
		change.NewSHA = shortCommitSHA(checkout)
	}
	repo.PointerChange = change
	repo.Dirty = true
}

func expandGitSubmodules(
	ctx context.Context,
	entries []submoduleEntry,
	roots, denied []string,
	seen map[string]submoduleEntry,
	depth int,
) []GitRepoStatus {
	if len(entries) == 0 || depth > maxSubmoduleDepth {
		return nil
	}
	sort.Slice(entries, func(i, j int) bool {
		return entries[i].relPath < entries[j].relPath
	})

	filtered := make([]submoduleEntry, 0, len(entries))
	for _, entry := range entries {
		key := repoPathKey(entry.fullPath)
		_, dup := seen[key]
		seen[key] = entry
		if !dup {
			filtered = append(filtered, entry)
		}
	}
	if len(filtered) == 0 {
		return nil
	}

	type subResult struct {
		repo   GitRepoStatus
		nested []submoduleEntry
	}
	results := make([]subResult, len(filtered))
	sem := make(chan struct{}, maxSubmoduleConcurrency)
	var wg sync.WaitGroup

	for i, entry := range filtered {
		wg.Add(1)
		go func(idx int, e submoduleEntry) {
			defer wg.Done()
			sem <- struct{}{}
			defer func() { <-sem }()

			subRepo, subHeadOID, nested := loadSingleGitRepo(ctx, e.fullPath, roots, denied, depth < maxSubmoduleDepth)
			subRepo.applySubmodule(e, subHeadOID)
			results[idx] = subResult{repo: subRepo, nested: nested}
		}(i, entry)
	}
	wg.Wait()

	out := make([]GitRepoStatus, 0, len(results))
	for _, res := range results {
		out = append(out, res.repo)
		if depth < maxSubmoduleDepth && len(res.nested) > 0 {
			out = append(out, expandGitSubmodules(ctx, res.nested, roots, denied, seen, depth+1)...)
		}
	}
	return out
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
	// Reserve explicit roots so expansion only records their parent metadata.
	// A parent can appear before or after its child in the workspace.
	seen := make(map[string]submoduleEntry, len(repoRoots))
	for _, r := range repoRoots {
		seen[repoPathKey(r)] = submoduleEntry{}
	}
	explicitHeads := make(map[int]string, len(repoRoots))
	repos := make([]GitRepoStatus, 0, len(repoRoots))
	for _, repoRoot := range repoRoots {
		repo, head, submodules := loadSingleGitRepo(ctx, repoRoot, roots, denied, true)
		explicitHeads[len(repos)] = head
		repos = append(repos, repo)
		if len(submodules) > 0 {
			repos = append(repos, expandGitSubmodules(ctx, submodules, roots, denied, seen, 1)...)
		}
	}
	for i, head := range explicitHeads {
		if entry := seen[repoPathKey(repos[i].Root)]; entry.parentRoot != "" {
			repos[i].applySubmodule(entry, head)
		}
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

func resolveAllowedGitRepoRoot(ctx context.Context, repoRoots []string, roots, denied []string, requestedRepo string) (string, error) {
	trimmedRepo := strings.TrimSpace(requestedRepo)
	if trimmedRepo == "" {
		return repoRoots[0], nil
	}
	cleanedRepo := filepath.Clean(trimmedRepo)
	for _, candidate := range repoRoots {
		if samePath(candidate, cleanedRepo) {
			return candidate, nil
		}
	}
	// Allow nested Git repositories (e.g. submodules) inside an allowed workspace repo root.
	if isAllowedWorkspacePath(cleanedRepo, roots, denied) {
		withinTopRepo := false
		for _, top := range repoRoots {
			if Within(top, cleanedRepo) {
				withinTopRepo = true
				break
			}
		}
		if withinTopRepo && isGitRepoDir(cleanedRepo) {
			if out, err := runGit(ctx, cleanedRepo, "rev-parse", "--show-toplevel"); err == nil {
				topLevel := filepath.Clean(strings.TrimSpace(out))
				if topLevel != "" && samePath(topLevel, cleanedRepo) {
					return topLevel, nil
				}
			}
		}
	}
	return "", fmt.Errorf("仓库路径不在当前工作区范围内")
}

func gitlinkPath(ctx context.Context, repoRoot, slashPath string) (indexed bool, deletedSHA string) {
	out, err := runGit(ctx, repoRoot, "ls-files", "--stage", "-z", "--", ":(literal)"+slashPath)
	if err != nil {
		return false, ""
	}
	// Literal pathspecs also match descendants. Never authorize a directory
	// diff based on a gitlink under it. Paths may themselves contain tabs.
	for record := range strings.SplitSeq(out, "\x00") {
		meta, path, ok := strings.Cut(record, "\t")
		if ok && path == slashPath && strings.HasPrefix(meta, "160000 ") {
			return true, ""
		}
	}
	if out == "" {
		// A cached removal can leave the directory on disk. Accept only the
		// exact HEAD gitlink, never an ordinary tree or indexed descendants.
		head, err := runGit(ctx, repoRoot, "ls-tree", "-z", "HEAD", "--", ":(literal)"+slashPath)
		meta, path, ok := strings.Cut(strings.TrimSuffix(head, "\x00"), "\t")
		if err == nil && ok && path == slashPath {
			if sha, ok := strings.CutPrefix(meta, "160000 commit "); ok {
				return false, sha
			}
		}
	}
	return false, ""
}

func loadSubmodulePointerDiff(ctx context.Context, repoRoot, subFullPath, slashPath, literalSpec string, roots, denied []string) string {
	var b strings.Builder
	// HEAD vs checkout hides an index-only change when checkout returns to HEAD.
	for _, staged := range []bool{true, false} {
		args := []string{"diff", "--no-color", "--submodule=short"}
		label := "未暂存"
		if staged {
			args = append(args, "--cached")
			label = "已暂存"
		}
		args = append(args, "--", literalSpec)
		raw, err := runGit(ctx, repoRoot, args...)
		if err != nil || raw == "" {
			continue
		}
		oldSHA, newSHA := extractSubprojectSHAs(raw)
		if staged && oldSHA == "" && newSHA != "" {
			// A pathspec restricted to the destination makes a rename look like
			// an addition. Request only exact rename metadata, never other diffs.
			renames, _ := runGit(ctx, repoRoot, "diff", "--cached", "--name-status", "-z", "--find-renames=100%", "--diff-filter=R")
			fields := strings.Split(renames, "\x00")
			for i := 0; i+2 < len(fields); i += 3 {
				if fields[i] != "R100" || fields[i+2] != slashPath {
					continue
				}
				from := filepath.Join(repoRoot, filepath.FromSlash(fields[i+1]))
				if Within(repoRoot, from) && isAllowedWorkspacePath(from, roots, denied) {
					fmt.Fprintf(&b, "diff --git a/%s b/%s\n@@ 已暂存 · 子模块重命名 @@\nrename from %s\nrename to %s\n", fields[i+1], slashPath, fields[i+1], slashPath)
				}
				break
			}
			if b.Len() != 0 {
				continue
			}
		}
		if b.Len() == 0 {
			fmt.Fprintf(&b, "diff --git a/%s b/%s\n", slashPath, slashPath)
		}
		fmt.Fprintf(&b, "@@ %s · 子模块指针 @@\n", label)
		args[2] = "--submodule=log"
		logDiff, _ := runGit(ctx, repoRoot, args...)
		logDiff = strings.TrimSpace(logDiff)
		oldClean := strings.TrimSuffix(oldSHA, "-dirty")
		newClean := strings.TrimSuffix(newSHA, "-dirty")
		if oldSHA != "" {
			fmt.Fprintf(&b, "-Subproject commit %s\n", oldSHA)
		}
		if newSHA != "" {
			fmt.Fprintf(&b, "+Subproject commit %s\n", newSHA)
		}

		if logDiff != "" {
			b.WriteString("@@ 提交记录 @@\n")
			b.WriteString(logDiff)
			b.WriteByte('\n')
		}

		if oldClean != "" && newClean != "" && oldClean != newClean && isGitRepoDir(subFullPath) {
			if statOut, statErr := runGit(ctx, subFullPath, "diff", "--no-color", "--stat", oldClean+".."+newClean); statErr == nil {
				statOut = strings.TrimSpace(statOut)
				if statOut != "" {
					fmt.Fprintf(&b, "@@ 变更文件统计 (%s..%s) @@\n", shortCommitSHA(oldClean), shortCommitSHA(newClean))
					b.WriteString(statOut)
					b.WriteByte('\n')
				}
			}
		}
	}
	return b.String()
}

func extractSubprojectSHAs(rawDiff string) (oldSHA, newSHA string) {
	for _, line := range strings.Split(strings.ReplaceAll(rawDiff, "\r\n", "\n"), "\n") {
		if strings.HasPrefix(line, "-Subproject commit ") {
			oldSHA = strings.TrimSpace(strings.TrimPrefix(line, "-Subproject commit "))
		} else if strings.HasPrefix(line, "+Subproject commit ") {
			newSHA = strings.TrimSpace(strings.TrimPrefix(line, "+Subproject commit "))
		}
	}
	return oldSHA, newSHA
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
	repoRoot, err := resolveAllowedGitRepoRoot(ctx, repoRoots, roots, denied, requestedRepo)
	if err != nil {
		return GitDiffResult{}, err
	}
	cleaned := filepath.Clean(filepath.FromSlash(relPath))
	if cleaned == "." || filepath.IsAbs(cleaned) || strings.HasPrefix(cleaned, "..") {
		return GitDiffResult{}, fmt.Errorf("非法文件路径")
	}
	fullPath := filepath.Join(repoRoot, cleaned)
	if !Within(repoRoot, fullPath) || !isAllowedWorkspacePath(fullPath, roots, denied) {
		return GitDiffResult{}, fmt.Errorf("路径超出当前工作区范围")
	}
	slashPath := filepath.ToSlash(cleaned)
	literalSpec := ":(literal)" + slashPath

	var diffOut string
	if info, statErr := os.Lstat(fullPath); statErr == nil && info.IsDir() {
		indexed, deletedSHA := gitlinkPath(ctx, repoRoot, slashPath)
		switch {
		case indexed:
			diffOut = loadSubmodulePointerDiff(ctx, repoRoot, fullPath, slashPath, literalSpec, roots, denied)
		case deletedSHA != "":
			diffOut = fmt.Sprintf("diff --git a/%s b/%s\n@@ 已暂存 · 子模块指针 @@\n-Subproject commit %s\n", slashPath, slashPath, deletedSHA)
		default:
			return GitDiffResult{}, fmt.Errorf("不支持对目录查看 Diff")
		}
	} else {
		var diffErr error
		diffOut, diffErr = runGit(ctx, repoRoot, "diff", "--no-color", "HEAD", "--", literalSpec)
		if diffErr != nil {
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

func parsePorcelainV2Header(header string, repo *GitRepoStatus, headOID *string) {
	if strings.HasPrefix(header, "branch.oid ") {
		oid := strings.TrimSpace(strings.TrimPrefix(header, "branch.oid "))
		if oid != "" && oid != "(initial)" {
			*headOID = oid
		}
		return
	}
	if strings.HasPrefix(header, "branch.head ") {
		head := strings.TrimSpace(strings.TrimPrefix(header, "branch.head "))
		repo.Branch = head
		return
	}
	if strings.HasPrefix(header, "branch.ab ") {
		parts := strings.Fields(strings.TrimPrefix(header, "branch.ab "))
		if len(parts) >= 2 {
			repo.Ahead, _ = strconv.Atoi(strings.TrimPrefix(parts[0], "+"))
			repo.Behind, _ = strconv.Atoi(strings.TrimPrefix(parts[1], "-"))
		}
	}
}

func normalizePorcelainV2Status(xy string) string {
	if len(xy) < 2 {
		return "M"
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
