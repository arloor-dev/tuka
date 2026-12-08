package tools

import (
	"context"
	"crypto/sha256"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"unicode/utf8"

	"google.golang.org/adk/v2/agent"
	adktool "google.golang.org/adk/v2/tool"
	"google.golang.org/adk/v2/tool/functiontool"
)

type WriteInput struct {
	Path    string `json:"path" jsonschema:"Path to create, append to, or completely overwrite. Relative paths resolve against the working directory; missing parent directories are created."`
	Content string `json:"content" jsonschema:"Raw file content to write exactly as provided."`
	Mode    string `json:"mode,omitempty" jsonschema:"Write mode: overwrite or append. Defaults to overwrite; append adds no newline."`
}

type WriteOutput struct {
	Path         string `json:"path"`
	Mode         string `json:"mode"`
	BytesWritten int    `json:"bytes_written"`
	Message      string `json:"message"`
}

type EditInput struct {
	Path       string `json:"path" jsonschema:"Path to the UTF-8 text file to edit. Relative paths resolve against the working directory."`
	OldString  string `json:"old_string" jsonschema:"Non-empty exact text to replace, without Read line-number prefixes."`
	NewString  string `json:"new_string" jsonschema:"Replacement text."`
	ReplaceAll bool   `json:"replace_all,omitempty" jsonschema:"Replace every occurrence. Defaults to false; otherwise old_string must occur exactly once."`
}

type EditOutput struct {
	Path         string `json:"path"`
	Replacements int    `json:"replacements"`
	Message      string `json:"message"`
}

func NewWriteTool(cfg FileServiceConfig) (adktool.Tool, error) {
	service, err := NewFileService(cfg)
	if err != nil {
		return nil, err
	}
	return newWriteTool(service)
}

func newWriteTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: "Write",
		Description: "Create, append to, or completely overwrite a file. Missing parent directories are created. " +
			"Mode defaults to overwrite; append writes content at EOF without adding a newline. Use Edit for incremental changes. " +
			"Sensitive files and protected directories cannot be written.",
	}, func(ctx agent.Context, input WriteInput) (WriteOutput, error) {
		return service.Write(ctx, input)
	})
}

func (s *FileService) Write(ctx context.Context, input WriteInput) (WriteOutput, error) {
	const operation = "Write"
	if err := ctx.Err(); err != nil {
		return WriteOutput{}, contextToolError(operation, err)
	}
	if !utf8.ValidString(input.Content) {
		return WriteOutput{}, toolError(ErrorInvalidArgument, operation, "content must be valid UTF-8 text", nil)
	}
	mode := input.Mode
	if mode == "" {
		mode = "overwrite"
	}
	if mode != "overwrite" && mode != "append" {
		return WriteOutput{}, toolError(ErrorInvalidArgument, operation, "mode must be overwrite or append", nil)
	}
	path, err := s.resolveWritePath(input.Path, operation)
	if err != nil {
		return WriteOutput{}, err
	}
	if isSensitiveFile(path) {
		return WriteOutput{}, toolError(ErrorPermissionDenied, operation, "sensitive files cannot be written", nil)
	}
	s.mutationMu.Lock()
	defer s.mutationMu.Unlock()
	// Any Write invalidates an earlier Read snapshot, including a partially
	// failed write. A following Edit must establish a fresh version with Read.
	s.forgetAllReads(path)
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return WriteOutput{}, filesystemToolError(operation, "parent directories could not be created", err)
	}
	flags := os.O_CREATE | os.O_WRONLY
	if mode == "append" {
		flags |= os.O_APPEND
	} else {
		flags |= os.O_TRUNC
	}
	file, err := os.OpenFile(path, flags, 0o600)
	if err != nil {
		return WriteOutput{}, filesystemToolError(operation, "file could not be opened for writing", err)
	}
	written, writeErr := file.WriteString(input.Content)
	closeErr := file.Close()
	if writeErr != nil {
		return WriteOutput{}, filesystemToolError(operation, "file could not be written", writeErr)
	}
	if closeErr != nil {
		return WriteOutput{}, filesystemToolError(operation, "file could not be closed", closeErr)
	}
	action := "Wrote"
	if mode == "append" {
		action = "Appended"
	}
	return WriteOutput{
		Path:         input.Path,
		Mode:         mode,
		BytesWritten: written,
		Message:      fmt.Sprintf("%s %d bytes to %s", action, written, input.Path),
	}, nil
}

func NewEditTool(cfg FileServiceConfig) (adktool.Tool, error) {
	service, err := NewFileService(cfg)
	if err != nil {
		return nil, err
	}
	return newEditTool(service)
}

func newEditTool(service *FileService) (adktool.Tool, error) {
	return functiontool.New(functiontool.Config{
		Name: "Edit",
		Description: "Replace exact text in a UTF-8 file. By default old_string must occur exactly once; " +
			"set replace_all=true to replace every occurrence. old_string and new_string must differ. " +
			"Call Read immediately before Edit: edits are rejected if the file changed since that read. " +
			"Sensitive files and protected directories cannot be edited.",
	}, func(ctx agent.Context, input EditInput) (EditOutput, error) {
		return service.Edit(ctx, input)
	})
}

func (s *FileService) Edit(ctx context.Context, input EditInput) (EditOutput, error) {
	const operation = "Edit"
	if err := ctx.Err(); err != nil {
		return EditOutput{}, contextToolError(operation, err)
	}
	if input.OldString == "" {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "old_string must not be empty", nil)
	}
	if input.OldString == input.NewString {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "old_string and new_string are exactly the same", nil)
	}
	if !utf8.ValidString(input.OldString) || !utf8.ValidString(input.NewString) || strings.IndexByte(input.OldString, 0) >= 0 || strings.IndexByte(input.NewString, 0) >= 0 {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "edit strings must be valid UTF-8 text without NUL bytes", nil)
	}
	path, err := s.resolveExistingPath(input.Path, operation)
	if err != nil {
		return EditOutput{}, err
	}
	if isSensitiveFile(path) {
		return EditOutput{}, toolError(ErrorPermissionDenied, operation, "sensitive files cannot be edited", nil)
	}
	s.mutationMu.Lock()
	defer s.mutationMu.Unlock()
	expectedDigest, wasRead := s.readSnapshot(ctx, path)
	if !wasRead {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "file must be read with Read immediately before editing", nil)
	}
	info, err := os.Stat(path)
	if err != nil {
		return EditOutput{}, filesystemToolError(operation, "file is unavailable", err)
	}
	if !info.Mode().IsRegular() {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, fmt.Sprintf("%q is not a regular file", input.Path), nil)
	}
	raw, err := os.ReadFile(path)
	if err != nil {
		return EditOutput{}, filesystemToolError(operation, "file could not be read", err)
	}
	if !utf8.Valid(raw) || bytesContainNUL(raw) {
		return EditOutput{}, toolError(ErrorUnsupportedEncoding, operation, "file is not readable as UTF-8 text", nil)
	}
	currentDigest := sha256.Sum256(raw)
	if currentDigest != expectedDigest {
		s.forgetRead(ctx, path)
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "file has been modified since it was read; use Read to reload it before editing", nil)
	}
	content, lineEnding := modelTextView(string(raw))
	count := strings.Count(content, input.OldString)
	if count == 0 {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "old_string was not found; use Read to reload the current file contents", nil)
	}
	if count > 1 && !input.ReplaceAll {
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, fmt.Sprintf("old_string is not unique (found %d occurrences); set replace_all=true or include more surrounding context", count), nil)
	}
	replacements := count
	if !input.ReplaceAll {
		replacements = 1
	}
	updated := strings.Replace(content, input.OldString, input.NewString, replacements)
	updated = materializeModelText(updated, lineEnding)
	// Recheck immediately before replacement to close the ordinary
	// read/compute/write staleness window. External processes do not share this
	// service lock, so the final check is intentionally adjacent to rename.
	latest, err := os.ReadFile(path)
	if err != nil {
		return EditOutput{}, filesystemToolError(operation, "file could not be rechecked", err)
	}
	if sha256.Sum256(latest) != currentDigest {
		s.forgetRead(ctx, path)
		return EditOutput{}, toolError(ErrorInvalidArgument, operation, "file was modified while the edit was being prepared; use Read to reload it", nil)
	}
	if err := atomicReplaceFile(path, []byte(updated), info.Mode().Perm()); err != nil {
		return EditOutput{}, filesystemToolError(operation, "file could not be written", err)
	}
	s.forgetAllReads(path)
	s.rememberRead(ctx, path, sha256.Sum256([]byte(updated)))
	return EditOutput{
		Path:         input.Path,
		Replacements: replacements,
		Message:      fmt.Sprintf("Replaced %d occurrence(s) in %s", replacements, input.Path),
	}, nil
}

func atomicReplaceFile(path string, content []byte, mode os.FileMode) error {
	return atomicWriteFile(path, content, mode, true)
}

func atomicWriteFile(path string, content []byte, mode os.FileMode, overwrite bool) error {
	directory := filepath.Dir(path)
	temporary, err := os.CreateTemp(directory, "."+filepath.Base(path)+".edit-*")
	if err != nil {
		return err
	}
	temporaryPath := temporary.Name()
	defer func() {
		_ = temporary.Close()
		_ = os.Remove(temporaryPath)
	}()
	if err := temporary.Chmod(mode); err != nil {
		return err
	}
	written, err := temporary.Write(content)
	if err != nil {
		return err
	}
	if written != len(content) {
		return io.ErrShortWrite
	}
	if err := temporary.Sync(); err != nil {
		return err
	}
	if err := temporary.Close(); err != nil {
		return err
	}
	if err := publishFile(temporaryPath, path, overwrite); err != nil {
		return err
	}
	return syncDirectory(directory)
}

func modelTextView(raw string) (string, string) {
	hasCRLF := strings.Contains(raw, "\r\n")
	withoutCRLF := strings.ReplaceAll(raw, "\r\n", "")
	hasLF := strings.Contains(withoutCRLF, "\n")
	hasLoneCR := strings.Contains(withoutCRLF, "\r")
	if hasCRLF && !hasLF && !hasLoneCR {
		return strings.ReplaceAll(raw, "\r\n", "\n"), "crlf"
	}
	if hasLoneCR || hasCRLF && hasLF {
		return raw, "mixed"
	}
	return raw, "lf"
}

func materializeModelText(content, lineEnding string) string {
	if lineEnding != "crlf" {
		return content
	}
	return strings.ReplaceAll(strings.ReplaceAll(content, "\r\n", "\n"), "\n", "\r\n")
}
