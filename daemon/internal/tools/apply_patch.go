package tools

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"runtime"
	"strings"
	"syscall"
	"time"
	"unicode"
	"unicode/utf8"

	"github.com/arloor/tuka/daemon/internal/workspace"
	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

const ApplyPatchToolName = "apply_patch"

const (
	maxPatchBytes         = 1 << 20
	maxPatchFiles         = 128
	maxPatchFileBytes     = 8 << 20
	maxPatchPreparedBytes = 32 << 20
)

type ApplyPatchInput struct {
	Patch string `json:"patch" jsonschema:"The raw Codex patch, including the Begin Patch and End Patch markers."`
}

type ApplyPatchOutput struct {
	Changes []patchChange `json:"changes"`
	Message string        `json:"message"`
	Error   string        `json:"error,omitempty"`
}

type patchChange struct {
	Action string `json:"action"`
	Path   string `json:"path"`
	MoveTo string `json:"move_to,omitempty"`
}

func newApplyPatchTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: ApplyPatchToolName,
		Description: "Apply a Codex patch to UTF-8 text files. Relative paths resolve against the active workspace. " +
			"Sensitive files and protected directories cannot be patched.",
	}, func(ctx agent.Context, input ApplyPatchInput) (ApplyPatchOutput, error) {
		roots, err := workspace.ResolveRoots(workspace.SessionRoots(ctx.ReadonlyState(), service.workingDirectory), service.deniedDirectories)
		if err != nil {
			return ApplyPatchOutput{}, filesystemToolError(ApplyPatchToolName, "workspace is unavailable", err)
		}
		return service.applyPatch(ctx, roots.Active[0], input.Patch)
	})
}

type patchPath struct {
	path     string // Normalized spelling, used for duplicate operation detection.
	resolved string // Referent for reads and writes.
	entry    string // Directory entry for deletion, without following its final symlink.
}

type preparedPatchFile struct {
	patchFile
	source, destination patchPath
	original            [sha256.Size]byte
	content             string
	mode                os.FileMode
}

func (s *FileService) applyPatch(ctx context.Context, root, patch string) (ApplyPatchOutput, error) {
	const operation = ApplyPatchToolName
	if err := ctx.Err(); err != nil {
		return ApplyPatchOutput{}, contextToolError(operation, err)
	}
	files, err := parsePatch(patch)
	if err != nil {
		return ApplyPatchOutput{}, patchVerificationError(toolError(ErrorInvalidArgument, operation, err.Error(), nil))
	}
	root, err = canonicalExistingPath(root)
	if err != nil {
		return ApplyPatchOutput{}, filesystemToolError(operation, "workspace is unavailable", err)
	}
	if info, err := os.Stat(root); err != nil || !info.IsDir() || s.isDeniedPath(root) {
		return ApplyPatchOutput{}, toolError(ErrorPermissionDenied, operation, "workspace is not an allowed directory", err)
	}
	s.mutationMu.Lock()
	defer s.mutationMu.Unlock()

	// Codex's custom tool verifies all source hunks before running any writes.
	// The executor then runs them in order; move destinations are not source hunks.
	plan := make([]preparedPatchFile, 0, len(files))
	seen := make(map[string]bool)
	preparedBytes := 0
	for _, file := range files {
		if err := ctx.Err(); err != nil {
			return ApplyPatchOutput{}, contextToolError(operation, err)
		}
		target, err := s.resolvePatchPath(root, file.Path)
		if err != nil {
			return ApplyPatchOutput{}, patchVerificationError(err)
		}
		key := patchPathKey(target.path)
		if seen[key] {
			return ApplyPatchOutput{}, patchVerificationError(toolError(ErrorInvalidArgument, operation, "invalid patch: multiple operations target "+target.path, nil))
		}
		seen[key] = true
		entry := preparedPatchFile{patchFile: file}
		if file.Action == "add" {
			entry.destination = target
			if len(file.lines) != 0 {
				entry.content = strings.Join(file.lines, "\n") + "\n"
			}
		} else {
			entry.source = target
			raw, mode, err := readPatchFile(target.resolved, file.Action)
			if err != nil {
				return ApplyPatchOutput{}, patchVerificationError(err)
			}
			entry.original, entry.mode = sha256.Sum256(raw), mode
			if file.Action != "delete" {
				entry.content, err = applyPatchChunks(string(raw), target.path, file.chunks)
				if err != nil {
					return ApplyPatchOutput{}, patchVerificationError(toolError(ErrorInvalidArgument, operation, err.Error(), nil))
				}
			}
			if file.Action == "move" {
				entry.destination, err = s.resolvePatchPath(root, file.MoveTo)
				if err != nil {
					return ApplyPatchOutput{}, patchVerificationError(err)
				}
			}
		}
		preparedBytes += len(entry.content)
		if preparedBytes > maxPatchPreparedBytes {
			return ApplyPatchOutput{}, patchVerificationError(toolError(ErrorInvalidArgument, operation, "patched contents are too large; split the patch", nil))
		}
		plan = append(plan, entry)
	}

	started := time.Now()
	output := ApplyPatchOutput{Changes: make([]patchChange, 0, len(plan))}
	if len(plan) == 0 {
		output.Error = formatPatchExecution(started, 1, "No files were modified.\n")
		return output, nil
	}
	changed := make(map[string]bool)
	for _, file := range plan {
		if err := ctx.Err(); err != nil {
			return output, contextToolError(operation, err)
		}
		change, err := s.writePatchFile(root, file, changed)
		if change.Action != "" {
			output.Changes = append(output.Changes, change)
		}
		if err != nil {
			output.Error = formatPatchExecution(started, 1, patchErrorDetail(err)+"\n")
			return output, nil
		}
	}
	var summary strings.Builder
	summary.WriteString("Success. Updated the following files:\n")
	for _, code := range []byte{'A', 'M', 'D'} {
		for _, change := range output.Changes {
			switch {
			case code == 'A' && change.Action == "add", code == 'M' && change.Action == "update", code == 'D' && change.Action == "delete":
				fmt.Fprintf(&summary, "%c %s\n", code, change.Path)
			case code == 'M' && change.Action == "move":
				fmt.Fprintf(&summary, "M %s\n", change.MoveTo)
			}
		}
	}
	output.Message = formatPatchExecution(started, 0, summary.String())
	return output, nil
}

func formatPatchExecution(started time.Time, code int, body string) string {
	elapsed := time.Since(started).Round(100 * time.Millisecond).Seconds()
	return fmt.Sprintf("Exit code: %d\nWall time: %g seconds\nOutput:\n%s", code, elapsed, body)
}

func patchVerificationError(err error) error {
	code, _ := ErrorCodeOf(err)
	return toolError(code, ApplyPatchToolName, "apply_patch verification failed: "+patchErrorDetail(err), err)
}

func patchErrorDetail(err error) string {
	var typed *ToolError
	if errors.As(err, &typed) {
		return typed.Detail
	}
	return err.Error()
}

func patchPathKey(path string) string {
	if runtime.GOOS == "windows" || runtime.GOOS == "darwin" {
		return strings.ToLower(path)
	}
	return path
}

func (s *FileService) resolvePatchPath(root, raw string) (patchPath, error) {
	const operation = ApplyPatchToolName
	if raw == "" || strings.ContainsRune(raw, 0) {
		return patchPath{}, toolError(ErrorInvalidArgument, operation, "invalid file path", nil)
	}
	path := raw
	if runtime.GOOS == "windows" {
		// Reject device paths, streams, and aliases of sensitive names.
		native := filepath.FromSlash(path)
		volume := filepath.VolumeName(native)
		if strings.HasPrefix(native, `\\?\`) || strings.HasPrefix(native, `\\.\`) || !filepath.IsAbs(native) && (volume != "" || strings.HasPrefix(native, `\`)) {
			return patchPath{}, toolError(ErrorInvalidArgument, operation, "invalid Windows file path", nil)
		}
		for _, part := range strings.Split(native[len(volume):], `\`) {
			if part != "" && part != "." && part != ".." && (!filepath.IsLocal(part) || strings.TrimRight(part, " .") != part) {
				return patchPath{}, toolError(ErrorInvalidArgument, operation, "invalid Windows file path", nil)
			}
		}
	}
	absolute := filepath.IsAbs(path)
	if !absolute {
		path = filepath.Join(root, path)
	} else {
		path = filepath.Clean(path)
	}
	validate := func(path string) error {
		if !absolute && !pathWithin(path, root) {
			return toolError(ErrorPermissionDenied, operation, "relative path escapes the working directory", nil)
		}
		if s.isDeniedPath(path) || isSensitiveFile(path) {
			return toolError(ErrorPermissionDenied, operation, "cannot patch a sensitive file or protected directory", nil)
		}
		return nil
	}
	if err := validate(path); err != nil {
		return patchPath{}, err
	}
	parent, err := canonicalPatchPath(filepath.Dir(path))
	if err != nil {
		return patchPath{}, filesystemToolError(operation, fmt.Sprintf("%q is unavailable", raw), err)
	}
	entry := filepath.Join(parent, filepath.Base(path))
	if path == filepath.Dir(path) {
		entry = path // A Windows volume root has a non-empty Base.
	}
	if err := validate(entry); err != nil {
		return patchPath{}, err
	}
	resolved, err := canonicalPatchPath(entry)
	if err != nil {
		return patchPath{}, filesystemToolError(operation, fmt.Sprintf("%q is unavailable", raw), err)
	}
	if err := validate(resolved); err != nil {
		return patchPath{}, err
	}
	return patchPath{path: path, resolved: resolved, entry: entry}, nil
}

func canonicalPatchPath(path string) (string, error) {
	resolved, err := canonicalProspectivePath(path)
	parent := filepath.Dir(path)
	if !errors.Is(err, syscall.ENOTDIR) || parent == path {
		return resolved, err
	}
	// A preceding Delete File may turn an existing file into a directory's
	// future parent. Resolve the available prefix now and check it again at write time.
	resolved, err = canonicalPatchPath(parent)
	if err != nil {
		return "", err
	}
	return filepath.Join(resolved, filepath.Base(path)), nil
}

func readPatchFile(path, action string) ([]byte, os.FileMode, error) {
	const operation = ApplyPatchToolName
	detail := "Failed to read file to update " + path
	if action == "delete" {
		detail = "Failed to read " + path
	}
	info, err := os.Lstat(path)
	if err != nil {
		return nil, 0, filesystemToolError(operation, detail+": "+patchOSDetail(err), err)
	}
	if !info.Mode().IsRegular() || info.Size() > maxPatchFileBytes {
		return nil, 0, toolError(ErrorInvalidArgument, operation, detail+": target must be a regular file of at most 8 MiB", nil)
	}
	file, err := os.Open(path)
	if err != nil {
		return nil, 0, filesystemToolError(operation, detail+": "+patchOSDetail(err), err)
	}
	defer func() { _ = file.Close() }()
	raw, err := io.ReadAll(io.LimitReader(file, maxPatchFileBytes+1))
	if err != nil {
		return nil, 0, filesystemToolError(operation, detail+": "+patchOSDetail(err), err)
	}
	if len(raw) > maxPatchFileBytes || !utf8.Valid(raw) {
		return nil, 0, toolError(ErrorUnsupportedEncoding, operation, detail+": target must be UTF-8 text of at most 8 MiB", nil)
	}
	return raw, info.Mode().Perm(), nil
}

func patchOSDetail(err error) string {
	var errno syscall.Errno
	if errors.As(err, &errno) {
		text := errno.Error()
		if r, size := utf8.DecodeRuneInString(text); size > 0 {
			text = string(unicode.ToUpper(r)) + text[size:]
		}
		return fmt.Sprintf("%s (os error %d)", text, errno)
	}
	return err.Error()
}

func (s *FileService) writePatchFile(root string, file preparedPatchFile, changed map[string]bool) (patchChange, error) {
	const operation = ApplyPatchToolName
	// Recheck both the lexical path and its referent before publication.
	destRaw := file.MoveTo
	if file.Action == "add" {
		destRaw = file.Path
	}
	for _, target := range []struct {
		raw string
		old patchPath
	}{{file.Path, file.source}, {destRaw, file.destination}} {
		if target.old.path == "" {
			continue
		}
		latest, err := s.resolvePatchPath(root, target.raw)
		if err != nil {
			return patchChange{}, err
		}
		if latest != target.old {
			return patchChange{}, toolError(ErrorInvalidArgument, operation, "target path changed while preparing the patch", nil)
		}
	}
	if file.source.path != "" {
		path := file.source.resolved
		raw, mode, err := readPatchFile(path, file.Action)
		if err != nil {
			return patchChange{}, err
		}
		if changed[patchPathKey(path)] {
			// A preceding move may overwrite a later hunk's source. As in Codex,
			// verify against the initial file but apply against its current contents.
			file.mode, file.original = mode, sha256.Sum256(raw)
			if file.Action != "delete" {
				file.content, err = applyPatchChunks(string(raw), file.source.path, file.chunks)
				if err != nil {
					return patchChange{}, err
				}
			}
		} else if mode != file.mode || sha256.Sum256(raw) != file.original {
			return patchChange{}, toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q changed while preparing the patch", file.Path), nil)
		}
	}

	write := func(path string, mode os.FileMode, mkdir bool) error {
		info, err := os.Lstat(path)
		exists := err == nil
		if exists {
			if !info.Mode().IsRegular() {
				return fmt.Errorf("failed to write file %s: target is not a regular file", path)
			}
			mode = info.Mode().Perm()
		} else if !mkdir || !errors.Is(err, os.ErrNotExist) {
			return fmt.Errorf("failed to write file %s: %w", path, err)
		} else if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
			return fmt.Errorf("failed to create parent directories for %s: %w", path, err)
		}
		s.forgetAllReads(path)
		if err := atomicWriteFile(path, []byte(file.content), mode, exists); err != nil {
			return fmt.Errorf("failed to write file %s: %w", path, err)
		}
		changed[patchPathKey(path)] = true
		return nil
	}
	switch file.Action {
	case "update":
		if err := write(file.source.resolved, file.mode, false); err != nil {
			return patchChange{}, err
		}
	case "add", "move":
		if err := write(file.destination.resolved, 0o600, true); err != nil {
			return patchChange{}, err
		}
	}
	if file.Action == "delete" || file.Action == "move" {
		s.forgetAllReads(file.source.resolved)
		latest, err := s.resolvePatchPath(root, file.Path)
		if err == nil && latest != file.source {
			err = errors.New("target path changed while applying the patch")
		}
		if err == nil && file.Action == "move" && patchPathKey(file.source.resolved) != patchPathKey(file.destination.resolved) {
			var raw []byte
			var mode os.FileMode
			raw, mode, err = readPatchFile(file.source.resolved, file.Action)
			if err == nil && (mode != file.mode || sha256.Sum256(raw) != file.original) {
				err = errors.New("source changed while applying the patch")
			}
		}
		var info os.FileInfo
		if err == nil {
			info, err = os.Lstat(file.source.entry)
		}
		if err == nil {
			if info.Mode().IsRegular() || info.Mode()&os.ModeSymlink != 0 {
				err = os.Remove(file.source.entry)
			} else {
				err = errors.New("target is not a regular file or symlink")
			}
		}
		if err != nil {
			if file.Action == "move" {
				return patchChange{Action: "add", Path: file.MoveTo}, fmt.Errorf("failed to remove original %s: %w", file.source.path, err)
			}
			return patchChange{}, fmt.Errorf("failed to delete file %s: %w", file.source.path, err)
		}
	}
	return file.patchChange, nil
}
