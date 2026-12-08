package tools

import (
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"sync"
	"time"
)

const (
	MaxReadLines       = 1000
	MaxReadBytes       = 100 << 10
	MaxReadLineLength  = 2000
	MaxGlobMatches     = 100
	DefaultGrepLimit   = 250
	defaultFileTimeout = 20 * time.Second
	defaultSearchBytes = 20 << 20
	maxReadSnapshots   = 4096
)

// FileServiceConfig controls the filesystem visible to the built-in file
// tools. Relative paths are rooted at WorkingDirectory. Explicit absolute
// paths remain available, matching Kimi Code, except for DeniedDirectories.
type FileServiceConfig struct {
	EnableApplyPatch  bool
	WorkingDirectory  string
	DeniedDirectories []string
	RipgrepExecutable string
	SearchTimeout     time.Duration
	MaxSearchBytes    int
}

// FileService owns the shared path policy and ripgrep process limits used by
// Read, Write, Edit, Grep, and Glob.
type FileService struct {
	workingDirectory  string
	deniedDirectories []string
	ripgrepExecutable string
	searchTimeout     time.Duration
	maxSearchBytes    int
	mutationMu        sync.RWMutex
	snapshotsMu       sync.RWMutex
	readSnapshots     map[fileSnapshotKey][sha256.Size]byte
	snapshotOrder     []fileSnapshotKey
}

type fileSnapshotKey struct {
	scope string
	path  string
}

type fileContextIdentity interface {
	UserID() string
	SessionID() string
}

func NewFileService(cfg FileServiceConfig) (*FileService, error) {
	workingDirectory := strings.TrimSpace(cfg.WorkingDirectory)
	if workingDirectory == "" {
		workingDirectory = "."
	}
	workingDirectory, err := canonicalExistingPath(workingDirectory)
	if err != nil {
		return nil, toolError(ErrorInvalidArgument, "file", "working directory is unavailable", err)
	}
	info, err := os.Stat(workingDirectory)
	if err != nil || !info.IsDir() {
		return nil, toolError(ErrorInvalidArgument, "file", "working directory is not a directory", err)
	}

	denied := make([]string, 0, len(cfg.DeniedDirectories))
	for _, directory := range cfg.DeniedDirectories {
		if strings.TrimSpace(directory) == "" {
			return nil, toolError(ErrorInvalidArgument, "file", "denied directory is empty", nil)
		}
		resolved, resolveErr := canonicalExistingPath(directory)
		if resolveErr != nil {
			return nil, toolError(ErrorInvalidArgument, "file", "denied directory is unavailable", resolveErr)
		}
		info, statErr := os.Stat(resolved)
		if statErr != nil || !info.IsDir() {
			return nil, toolError(ErrorInvalidArgument, "file", "denied directory is not a directory", statErr)
		}
		denied = append(denied, resolved)
	}

	rgName := strings.TrimSpace(cfg.RipgrepExecutable)
	if rgName == "" {
		rgName = "rg"
		if runtime.GOOS == "windows" {
			rgName += ".exe"
		}
		// Finder launches apps with a minimal PATH. Prefer the bundled binary
		// next to tukad; source/development runs can still use PATH.
		if executable, executableErr := os.Executable(); executableErr == nil {
			bundled := filepath.Join(filepath.Dir(executable), rgName)
			if resolved, bundledErr := exec.LookPath(bundled); bundledErr == nil {
				rgName = resolved
			}
		}
	}
	rgPath, err := exec.LookPath(rgName)
	if err != nil {
		return nil, toolError(ErrorUnavailable, "file", "ripgrep executable is not available", err)
	}

	timeout := cfg.SearchTimeout
	if timeout <= 0 {
		timeout = defaultFileTimeout
	}
	maxSearchBytes := cfg.MaxSearchBytes
	if maxSearchBytes <= 0 {
		maxSearchBytes = defaultSearchBytes
	}
	if maxSearchBytes > defaultSearchBytes {
		return nil, toolError(ErrorInvalidArgument, "file", "search output limit exceeds 20 MB", nil)
	}

	return &FileService{
		workingDirectory:  workingDirectory,
		deniedDirectories: denied,
		ripgrepExecutable: rgPath,
		searchTimeout:     timeout,
		maxSearchBytes:    maxSearchBytes,
		readSnapshots:     make(map[fileSnapshotKey][sha256.Size]byte),
	}, nil
}

func (s *FileService) isDeniedPath(path string) bool {
	for _, denied := range s.deniedDirectories {
		if pathWithin(path, denied) {
			return true
		}
	}
	return false
}

func (s *FileService) rememberRead(ctx context.Context, path string, digest [sha256.Size]byte) {
	s.snapshotsMu.Lock()
	defer s.snapshotsMu.Unlock()
	key := snapshotKey(ctx, path)
	if _, exists := s.readSnapshots[key]; !exists {
		if len(s.snapshotOrder) >= maxReadSnapshots {
			oldest := s.snapshotOrder[0]
			delete(s.readSnapshots, oldest)
			copy(s.snapshotOrder, s.snapshotOrder[1:])
			s.snapshotOrder = s.snapshotOrder[:len(s.snapshotOrder)-1]
		}
		s.snapshotOrder = append(s.snapshotOrder, key)
	}
	s.readSnapshots[key] = digest
}

func (s *FileService) forgetRead(ctx context.Context, path string) {
	s.snapshotsMu.Lock()
	defer s.snapshotsMu.Unlock()
	key := snapshotKey(ctx, path)
	delete(s.readSnapshots, key)
	s.snapshotOrder = removeSnapshotKeys(s.snapshotOrder, func(candidate fileSnapshotKey) bool {
		return candidate == key
	})
}

func (s *FileService) forgetAllReads(path string) {
	s.snapshotsMu.Lock()
	defer s.snapshotsMu.Unlock()
	for key := range s.readSnapshots {
		if key.path == path {
			delete(s.readSnapshots, key)
		}
	}
	s.snapshotOrder = removeSnapshotKeys(s.snapshotOrder, func(candidate fileSnapshotKey) bool {
		return candidate.path == path
	})
}

func (s *FileService) readSnapshot(ctx context.Context, path string) ([sha256.Size]byte, bool) {
	s.snapshotsMu.RLock()
	defer s.snapshotsMu.RUnlock()
	digest, ok := s.readSnapshots[snapshotKey(ctx, path)]
	return digest, ok
}

func snapshotKey(ctx context.Context, path string) fileSnapshotKey {
	scope := "local"
	if identity, ok := ctx.(fileContextIdentity); ok {
		scope = identity.UserID() + "\x00" + identity.SessionID()
	}
	return fileSnapshotKey{scope: scope, path: path}
}

func removeSnapshotKeys(keys []fileSnapshotKey, remove func(fileSnapshotKey) bool) []fileSnapshotKey {
	kept := keys[:0]
	for _, key := range keys {
		if !remove(key) {
			kept = append(kept, key)
		}
	}
	return kept
}

func (s *FileService) resolveExistingPath(path, operation string) (string, error) {
	resolved, wasAbsolute, err := s.resolveUserPath(path)
	if err != nil {
		return "", err
	}
	canonical, err := canonicalExistingPath(resolved)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			return "", toolError(ErrorNotFound, operation, fmt.Sprintf("%q does not exist", path), err)
		}
		return "", filesystemToolError(operation, "path is unavailable", err)
	}
	if err := s.validateResolvedPath(canonical, wasAbsolute, operation); err != nil {
		return "", err
	}
	return canonical, nil
}

func (s *FileService) resolveWritePath(path, operation string) (string, error) {
	resolved, wasAbsolute, err := s.resolveUserPath(path)
	if err != nil {
		return "", err
	}
	canonical, err := canonicalProspectivePath(resolved)
	if err != nil {
		return "", filesystemToolError(operation, "path is unavailable", err)
	}
	if err := s.validateResolvedPath(canonical, wasAbsolute, operation); err != nil {
		return "", err
	}
	return canonical, nil
}

func (s *FileService) resolveUserPath(path string) (resolved string, wasAbsolute bool, err error) {
	if strings.TrimSpace(path) == "" {
		return "", false, toolError(ErrorInvalidArgument, "file", "path must not be empty", nil)
	}
	if strings.IndexByte(path, 0) >= 0 {
		return "", false, toolError(ErrorInvalidArgument, "file", "path contains a NUL byte", nil)
	}
	expanded, err := expandHomePath(path)
	if err != nil {
		return "", false, toolError(ErrorInvalidArgument, "file", "path is invalid", err)
	}
	wasAbsolute = filepath.IsAbs(expanded)
	if !wasAbsolute {
		expanded = filepath.Join(s.workingDirectory, expanded)
	}
	resolved, err = filepath.Abs(filepath.Clean(expanded))
	if err != nil {
		return "", false, toolError(ErrorInvalidArgument, "file", "path is invalid", err)
	}
	return resolved, wasAbsolute, nil
}

func (s *FileService) validateResolvedPath(path string, wasAbsolute bool, operation string) error {
	if !wasAbsolute && !pathWithin(path, s.workingDirectory) {
		return toolError(ErrorPermissionDenied, operation, "relative path escapes the working directory; use an explicit absolute path", nil)
	}
	for _, denied := range s.deniedDirectories {
		if pathWithin(path, denied) {
			return toolError(ErrorPermissionDenied, operation, "path is inside a protected directory", nil)
		}
	}
	return nil
}

func canonicalExistingPath(path string) (string, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	return filepath.EvalSymlinks(filepath.Clean(abs))
}

// canonicalProspectivePath resolves symlinks in the deepest existing ancestor
// while retaining a not-yet-created suffix. This prevents a relative write
// through a workspace symlink from bypassing the workspace or deny policy.
func canonicalProspectivePath(path string) (string, error) {
	abs, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	abs = filepath.Clean(abs)
	current := abs
	var suffix []string
	for {
		resolved, evalErr := filepath.EvalSymlinks(current)
		if evalErr == nil {
			for index := len(suffix) - 1; index >= 0; index-- {
				resolved = filepath.Join(resolved, suffix[index])
			}
			return filepath.Clean(resolved), nil
		}
		if !errors.Is(evalErr, os.ErrNotExist) {
			return "", evalErr
		}
		parent := filepath.Dir(current)
		if parent == current {
			return "", evalErr
		}
		suffix = append(suffix, filepath.Base(current))
		current = parent
	}
}

func expandHomePath(path string) (string, error) {
	if path != "~" && !strings.HasPrefix(path, "~/") && !(runtime.GOOS == "windows" && strings.HasPrefix(path, `~\`)) {
		return path, nil
	}
	home, err := os.UserHomeDir()
	if err != nil {
		return "", err
	}
	if path == "~" {
		return home, nil
	}
	return filepath.Join(home, path[2:]), nil
}

func pathWithin(path, root string) bool {
	relative, err := filepath.Rel(root, path)
	if err != nil {
		return false
	}
	return relative == "." || (relative != ".." && !strings.HasPrefix(relative, ".."+string(filepath.Separator)))
}

func filesystemToolError(operation, detail string, err error) error {
	switch {
	case errors.Is(err, os.ErrNotExist):
		return toolError(ErrorNotFound, operation, detail, err)
	case errors.Is(err, os.ErrPermission):
		return toolError(ErrorPermissionDenied, operation, detail, err)
	default:
		return toolError(ErrorUnavailable, operation, detail, err)
	}
}

func (s *FileService) searchContext(ctx context.Context, operation string) (context.Context, context.CancelFunc, error) {
	if err := ctx.Err(); err != nil {
		return nil, nil, contextToolError(operation, err)
	}
	searchCtx, cancel := context.WithTimeout(ctx, s.searchTimeout)
	return searchCtx, cancel, nil
}

func isSensitiveFile(path string) bool {
	normalized := filepath.ToSlash(filepath.Clean(path))
	name := filepath.Base(normalized)
	lowerName := strings.ToLower(name)
	switch lowerName {
	case ".env.example", ".env.sample", ".env.template":
		return false
	case "id_rsa.pub", "id_ed25519.pub", "id_ecdsa.pub":
		return false
	case ".env", "id_rsa", "id_ed25519", "id_ecdsa", "credentials":
		return true
	}
	if strings.HasPrefix(lowerName, ".env.") {
		return true
	}
	for _, prefix := range []string{"id_rsa", "id_ed25519", "id_ecdsa", "credentials"} {
		if !strings.HasPrefix(lowerName, prefix) || len(lowerName) == len(prefix) {
			continue
		}
		suffix := lowerName[len(prefix):]
		if suffix[0] == '-' || suffix[0] == '_' {
			return true
		}
		switch suffix {
		case ".bak", ".backup", ".copy", ".disabled", ".key", ".old", ".orig", ".pem", ".save", ".tmp":
			return true
		}
	}
	lower := strings.ToLower(normalized)
	return strings.HasSuffix(lower, "/.aws/credentials") || strings.Contains(lower, "/.aws/credentials/") ||
		strings.HasSuffix(lower, "/.gcp/credentials") || strings.Contains(lower, "/.gcp/credentials/")
}
