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
	"slices"
	"strings"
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

type patchFile struct {
	patchChange
	lines  []string
	chunks []patchChunk
}

type patchChunk struct {
	anchor string
	before []string
	after  []string
	eof    bool
}

func newApplyPatchTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: ApplyPatchToolName,
		Description: "Apply a multi-file Codex patch to UTF-8 text files. Start with *** Begin Patch and end with *** End Patch. " +
			"Use *** Add File: path (prefix each new line with +), *** Delete File: path, or *** Update File: path. " +
			"An update can start with *** Move to: new-path. Each change starts with @@ or @@ anchor, followed by " +
			"context lines prefixed with a space, removed lines with -, and added lines with +. A final *** End of File anchors the change to EOF. " +
			"Use enough exact context for a unique match. For repeated code, use @@ anchor with a unique preceding line. " +
			"Do not include Markdown fences or line numbers. Relative paths resolve against the active workspace. " +
			"Sensitive files and protected directories cannot be patched. Add and move never overwrite existing files.",
	}, func(ctx agent.Context, input ApplyPatchInput) (ApplyPatchOutput, error) {
		roots := workspace.SessionRoots(ctx.ReadonlyState(), service.workingDirectory)
		return service.applyPatch(ctx, roots[0], input.Patch)
	})
}

func parsePatch(text string) ([]patchFile, error) {
	if len(text) > maxPatchBytes || !utf8.ValidString(text) || strings.ContainsRune(text, 0) {
		return nil, fmt.Errorf("patch must be UTF-8 text without NUL bytes and at most %d bytes", maxPatchBytes)
	}
	lines := strings.Split(strings.TrimSpace(strings.ReplaceAll(text, "\r\n", "\n")), "\n")
	if len(lines) < 3 || strings.TrimSpace(lines[0]) != "*** Begin Patch" || lines[len(lines)-1] != "*** End Patch" {
		return nil, fmt.Errorf("expected *** Begin Patch, at least one file operation, and *** End Patch")
	}
	end := len(lines) - 1
	var files []patchFile
	for i := 1; i < end; {
		header := i
		action, path, ok := strings.Cut(lines[i], ": ")
		if !ok || strings.TrimSpace(path) == "" || len(files) >= maxPatchFiles {
			return nil, fmt.Errorf("invalid file header or too many files at line %d", i+1)
		}
		file := patchFile{patchChange: patchChange{Path: path}}
		i++
		switch action {
		case "*** Add File":
			file.Action = "add"
			for i < end && strings.HasPrefix(lines[i], "+") {
				file.lines = append(file.lines, lines[i][1:])
				i++
			}
		case "*** Delete File":
			file.Action = "delete"
		case "*** Update File":
			file.Action = "update"
			if move, ok := strings.CutPrefix(lines[i], "*** Move to: "); ok {
				if strings.TrimSpace(move) == "" {
					return nil, fmt.Errorf("empty move destination at line %d", i+1)
				}
				file.Action, file.MoveTo = "move", move
				i++
			}
			hasChanges := false
			for i < end && !strings.HasPrefix(lines[i], "*** ") {
				hunkStart := i
				chunk := patchChunk{}
				if lines[i] == "@@" || strings.HasPrefix(lines[i], "@@ ") {
					chunk.anchor = strings.TrimPrefix(lines[i], "@@")
					chunk.anchor = strings.TrimPrefix(chunk.anchor, " ")
					i++
				} else if len(file.chunks) != 0 {
					return nil, fmt.Errorf("expected @@ at line %d", i+1)
				}
				for i < end && len(lines[i]) > 0 && strings.ContainsRune(" +-", rune(lines[i][0])) {
					prefix, line := lines[i][0], lines[i][1:]
					if prefix != '+' {
						chunk.before = append(chunk.before, line)
					}
					if prefix != '-' {
						chunk.after = append(chunk.after, line)
					}
					hasChanges = hasChanges || prefix != ' '
					i++
				}
				if len(chunk.before) == 0 && len(chunk.after) == 0 {
					return nil, fmt.Errorf("%q: hunk %d at patch line %d needs context or changed lines", path, len(file.chunks)+1, hunkStart+1)
				}
				if lines[i] == "*** End of File" {
					chunk.eof = true
					i++
					if i < end && strings.HasPrefix(lines[i], "@@") {
						return nil, fmt.Errorf("EOF marker must follow the last hunk for the file at line %d", i)
					}
				}
				file.chunks = append(file.chunks, chunk)
			}
			if !hasChanges && file.MoveTo == "" {
				return nil, fmt.Errorf("%q: update at patch line %d has no additions or deletions", path, header+1)
			}
		default:
			return nil, fmt.Errorf("unknown file operation at line %d", header+1)
		}
		files = append(files, file)
	}
	return files, nil
}

// Match hunks in original-file order, so newly added lines cannot become the
// context for a later hunk. Context-only hunks narrow the search for subsequent
// hunks. Require exact context and a unique match.
func applyPatchChunks(original string, chunks []patchChunk) (string, error) {
	if len(chunks) == 0 {
		return original, nil
	}
	text, ending := modelTextView(original)
	if ending == "mixed" {
		return "", fmt.Errorf("mixed line endings; use Edit for a targeted replacement")
	}
	hasFinalNewline := strings.HasSuffix(text, "\n") || text == ""
	var lines []string
	if text != "" {
		lines = strings.Split(strings.TrimSuffix(text, "\n"), "\n")
	}
	result := make([]string, 0, len(lines))
	cursor, copied := 0, 0
	// Bound work on repeated lines with long, near-matching contexts.
	comparisonBudget := 64 << 20
	for n, chunk := range chunks {
		if chunk.anchor != "" {
			anchor := slices.Index(lines[cursor:], chunk.anchor)
			if anchor < 0 {
				return "", fmt.Errorf("anchor not found for hunk %d", n+1)
			}
			cursor += anchor + 1
		}
		start, last := cursor, len(lines)-len(chunk.before)
		if chunk.eof || len(chunk.before) == 0 {
			start = max(start, last)
		}
		match := -1
	search:
		for i := start; i <= last; i++ {
			for j, expected := range chunk.before {
				actual := lines[i+j]
				comparisonBudget--
				if len(actual) == len(expected) {
					comparisonBudget -= len(expected)
				}
				if comparisonBudget < 0 {
					return "", fmt.Errorf("context search exceeded its limit for hunk %d; use an anchor or split the patch", n+1)
				}
				if actual != expected {
					continue search
				}
			}
			if match >= 0 {
				return "", fmt.Errorf("context is ambiguous for hunk %d (matches at file lines %d and %d); "+
					"add more exact surrounding lines or put a unique preceding line after @@", n+1, match+1, i+1)
			}
			match = i
		}
		if match < 0 {
			return "", fmt.Errorf("context not found for hunk %d; check the current file contents", n+1)
		}
		result = append(result, lines[copied:match]...)
		result = append(result, chunk.after...)
		cursor = match + len(chunk.before)
		copied = cursor
	}
	result = append(result, lines[copied:]...)
	updated := strings.Join(result, "\n")
	if len(result) > 0 && hasFinalNewline {
		updated += "\n"
	}
	return materializeModelText(updated, ending), nil
}

type preparedPatchFile struct {
	patchChange
	source, destination string
	content             string
	mode                os.FileMode
	original            [sha256.Size]byte
}

func (s *FileService) applyPatch(ctx context.Context, root, patch string) (ApplyPatchOutput, error) {
	const operation = ApplyPatchToolName
	if err := ctx.Err(); err != nil {
		return ApplyPatchOutput{}, contextToolError(operation, err)
	}
	files, err := parsePatch(patch)
	if err != nil {
		return ApplyPatchOutput{}, toolError(ErrorInvalidArgument, operation, err.Error(), nil)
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

	// Validate the complete patch before making any changes. I/O failures during
	// publication can still leave an applied prefix; report it to the model.
	plan := make([]preparedPatchFile, 0, len(files))
	seen := make(map[string]bool)
	preparedBytes := 0
	for _, file := range files {
		if err := ctx.Err(); err != nil {
			return ApplyPatchOutput{}, contextToolError(operation, err)
		}
		entry := preparedPatchFile{patchChange: file.patchChange, mode: 0o600}
		path, err := s.resolvePatchPath(root, file.Path, file.Action == "add", seen)
		if err != nil {
			return ApplyPatchOutput{}, err
		}
		if file.Action == "add" {
			entry.destination = path
			if len(file.lines) > 0 {
				entry.content = strings.Join(file.lines, "\n") + "\n"
			}
		} else {
			entry.source = path
			raw, mode, err := readPatchFile(path)
			if err != nil {
				return ApplyPatchOutput{}, err
			}
			entry.original, entry.mode = sha256.Sum256(raw), mode
			if file.Action != "delete" {
				entry.content, err = applyPatchChunks(string(raw), file.chunks)
				if err != nil {
					return ApplyPatchOutput{}, toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q: %s", file.Path, err), nil)
				}
			}
			if file.Action == "move" {
				entry.destination, err = s.resolvePatchPath(root, file.MoveTo, true, seen)
				if err != nil {
					return ApplyPatchOutput{}, err
				}
			}
		}
		preparedBytes += len(entry.content)
		if preparedBytes > maxPatchPreparedBytes {
			return ApplyPatchOutput{}, toolError(ErrorInvalidArgument, operation, "patched contents are too large; split the patch", nil)
		}
		plan = append(plan, entry)
	}
	output := ApplyPatchOutput{Changes: make([]patchChange, 0, len(plan))}
	for _, file := range plan {
		if err := ctx.Err(); err != nil {
			return output, contextToolError(operation, err)
		}
		if err := s.writePatchFile(file); err != nil {
			if len(output.Changes) == 0 {
				return output, err
			}
			output.Message = fmt.Sprintf("Partially applied patch (%d of %d file operations)", len(output.Changes), len(plan))
			output.Error = err.Error()
			return output, nil
		}
		output.Changes = append(output.Changes, file.patchChange)
	}
	output.Message = fmt.Sprintf("Applied patch (%d file operations)", len(output.Changes))
	return output, nil
}

func (s *FileService) resolvePatchPath(root, raw string, create bool, seen map[string]bool) (string, error) {
	const operation = ApplyPatchToolName
	path, err := expandHomePath(raw)
	if err != nil {
		return "", toolError(ErrorInvalidArgument, operation, "invalid path", err)
	}
	if runtime.GOOS == "windows" {
		// Reject spellings that Windows can interpret as streams, device
		// paths, or aliases of names checked by the sensitive-file policy.
		native := filepath.FromSlash(path)
		volume := filepath.VolumeName(native)
		if strings.HasPrefix(native, `\\?\`) || strings.HasPrefix(native, `\\.\`) || volume != "" && !filepath.IsAbs(native) {
			return "", toolError(ErrorInvalidArgument, operation, "invalid Windows file path", nil)
		}
		for _, part := range strings.Split(native[len(volume):], `\`) {
			if part != "" && part != "." && part != ".." && (!filepath.IsLocal(part) || strings.TrimRight(part, " .") != part) {
				return "", toolError(ErrorInvalidArgument, operation, "invalid Windows file path", nil)
			}
		}
	}
	absolute := filepath.IsAbs(path)
	if !absolute {
		path = filepath.Join(root, path)
		if !pathWithin(path, root) {
			return "", toolError(ErrorPermissionDenied, operation, "relative path escapes the working directory", nil)
		}
	}
	if s.isDeniedPath(path) || isSensitiveFile(path) {
		return "", toolError(ErrorPermissionDenied, operation, "cannot patch a sensitive file or protected directory", nil)
	}
	info, err := os.Lstat(path)
	switch {
	case err == nil && (create || !info.Mode().IsRegular()):
		return "", toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q already exists or is not a regular file", raw), nil)
	case err != nil && !(create && errors.Is(err, os.ErrNotExist)):
		return "", filesystemToolError(operation, fmt.Sprintf("%q is unavailable", raw), err)
	}
	path, err = s.resolveWritePath(path, operation)
	if err != nil {
		return "", err
	}
	if !absolute && !pathWithin(path, root) {
		return "", toolError(ErrorPermissionDenied, operation, "relative path escapes the working directory", nil)
	}
	if isSensitiveFile(path) {
		return "", toolError(ErrorPermissionDenied, operation, "sensitive files cannot be patched", nil)
	}
	key := path
	if runtime.GOOS == "windows" || runtime.GOOS == "darwin" {
		key = strings.ToLower(key)
	}
	if seen[key] {
		return "", toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q is used more than once in the patch", raw), nil)
	}
	for other := range seen {
		if pathWithin(key, other) || pathWithin(other, key) {
			return "", toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q conflicts with another file in the patch", raw), nil)
		}
	}
	seen[key] = true
	return path, nil
}

func readPatchFile(path string) ([]byte, os.FileMode, error) {
	const operation = ApplyPatchToolName
	info, err := os.Lstat(path)
	if err != nil {
		return nil, 0, filesystemToolError(operation, "file is unavailable", err)
	}
	if !info.Mode().IsRegular() || info.Size() > maxPatchFileBytes {
		return nil, 0, toolError(ErrorInvalidArgument, operation, "target must be a regular file of at most 8 MiB", nil)
	}
	file, err := os.Open(path)
	if err != nil {
		return nil, 0, filesystemToolError(operation, "file could not be opened", err)
	}
	defer file.Close()
	raw, err := io.ReadAll(io.LimitReader(file, maxPatchFileBytes+1))
	if err != nil {
		return nil, 0, filesystemToolError(operation, "file could not be read", err)
	}
	if len(raw) > maxPatchFileBytes || !utf8.Valid(raw) || bytesContainNUL(raw) {
		return nil, 0, toolError(ErrorUnsupportedEncoding, operation, "target must be UTF-8 text without NUL bytes and at most 8 MiB", nil)
	}
	return raw, info.Mode().Perm(), nil
}

func (file preparedPatchFile) checkSource() error {
	latest, mode, err := readPatchFile(file.source)
	if err != nil {
		return err
	}
	if sha256.Sum256(latest) != file.original || mode != file.mode {
		return toolError(ErrorInvalidArgument, ApplyPatchToolName, fmt.Sprintf("%q changed while preparing the patch", file.Path), nil)
	}
	return nil
}

func (s *FileService) writePatchFile(file preparedPatchFile) error {
	const operation = ApplyPatchToolName
	// A directory may have been replaced by a symlink since preflight.
	// Do not publish into a different path from the one we validated.
	for _, path := range []string{file.source, file.destination} {
		if path == "" {
			continue
		}
		latest, err := s.resolveWritePath(path, operation)
		if err != nil {
			return err
		}
		if latest != path {
			return toolError(ErrorInvalidArgument, operation, "target path changed while preparing the patch", nil)
		}
	}
	if file.source != "" {
		if err := file.checkSource(); err != nil {
			return err
		}
	}
	var err error
	switch file.Action {
	case "update":
		s.forgetAllReads(file.source)
		err = atomicReplaceFile(file.source, []byte(file.content), file.mode)
	case "delete":
		s.forgetAllReads(file.source)
		err = os.Remove(file.source)
	case "add", "move":
		s.forgetAllReads(file.destination)
		err = os.MkdirAll(filepath.Dir(file.destination), 0o700)
		if err == nil {
			err = atomicWriteFile(file.destination, []byte(file.content), file.mode, false)
		}
		if err == nil && file.Action == "move" {
			if err = file.checkSource(); err == nil {
				s.forgetAllReads(file.source)
				err = os.Remove(file.source)
			}
			if err != nil {
				err = errors.Join(err, os.Remove(file.destination))
			}
		}
	}
	if err != nil {
		return filesystemToolError(operation, fmt.Sprintf("could not %s %q", file.Action, file.Path), err)
	}
	return nil
}
