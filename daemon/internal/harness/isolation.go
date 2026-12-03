package harness

import (
	"fmt"
	"os"
	"path/filepath"
	"runtime"
	"strings"
)

func pathsEqual(a, b string) bool {
	if runtime.GOOS == "windows" {
		return strings.EqualFold(filepath.Clean(a), filepath.Clean(b))
	}
	return filepath.Clean(a) == filepath.Clean(b)
}

// ValidateMemoryIsolation requires the memory root to be strictly beneath the
// protected database directory. Check lexical and resolved containment so a
// symlink cannot place memory outside the file-tool/Landlock deny rule.
func ValidateMemoryIsolation(databasePath, memoryDir string) error {
	parent, err := canonicalDirectory(filepath.Dir(databasePath))
	if err != nil {
		return err
	}
	absolute, err := filepath.Abs(memoryDir)
	if err != nil {
		return err
	}
	lexicalParent, err := filepath.Abs(filepath.Dir(databasePath))
	if err != nil {
		return err
	}
	if pathsEqual(absolute, lexicalParent) || !pathContains(lexicalParent, absolute) {
		return fmt.Errorf("memory directory must be strictly inside the session database directory")
	}
	// Reject symlinks before creating anything at the configured path.
	for p := absolute; !pathsEqual(p, lexicalParent); {
		info, err := os.Lstat(p)
		if os.IsNotExist(err) {
			next := filepath.Dir(p)
			if next == p {
				break
			}
			p = next
			continue
		}
		if err != nil {
			return err
		}
		if info.Mode()&os.ModeSymlink != 0 {
			return fmt.Errorf("memory directory must not contain symlinks")
		}
		next := filepath.Dir(p)
		if next == p {
			break
		}
		p = next
	}
	if err := os.MkdirAll(absolute, 0o700); err != nil {
		return err
	}
	resolved, err := canonicalDirectory(absolute)
	if err != nil {
		return err
	}
	if pathsEqual(resolved, parent) || !pathContains(parent, resolved) {
		return fmt.Errorf("memory directory escapes the protected database directory")
	}
	return nil
}

// ValidateWorkspaceIsolation rejects workspace paths that equal or contain
// the session database directory, or that are contained by it.
func ValidateWorkspaceIsolation(databasePath, workspaceDir string) error {
	databaseDirectory, err := canonicalDirectory(filepath.Dir(databasePath))
	if err != nil {
		return fmt.Errorf("resolve session database directory: %w", err)
	}
	workspaceDirectory, err := canonicalDirectory(workspaceDir)
	if err != nil {
		return fmt.Errorf("resolve workspace directory: %w", err)
	}
	if pathContains(databaseDirectory, workspaceDirectory) || pathContains(workspaceDirectory, databaseDirectory) {
		return fmt.Errorf("workspace directory %q and the session database directory %q must not overlap",
			workspaceDirectory, databaseDirectory)
	}
	return nil
}

// ValidateSkillsIsolation rejects overlap between the skills workspace and
// the two directories it must stay disjoint from: the denied database
// directory and the shell workspace.
func ValidateSkillsIsolation(databasePath, workspaceDir, skillsWorkdir string) error {
	databaseDirectory, err := canonicalDirectory(filepath.Dir(databasePath))
	if err != nil {
		return fmt.Errorf("resolve session database directory: %w", err)
	}
	workspaceDirectory, err := canonicalDirectory(workspaceDir)
	if err != nil {
		return fmt.Errorf("resolve workspace directory: %w", err)
	}
	skillsDirectory, err := canonicalDirectory(skillsWorkdir)
	if err != nil {
		return fmt.Errorf("resolve skills workspace directory: %w", err)
	}
	for _, other := range []struct {
		name string
		path string
	}{
		{"session database directory", databaseDirectory},
		{"workspace directory", workspaceDirectory},
	} {
		if pathContains(other.path, skillsDirectory) || pathContains(skillsDirectory, other.path) {
			return fmt.Errorf("skills workspace %q and the %s %q must not overlap",
				skillsDirectory, other.name, other.path)
		}
	}
	return nil
}

func canonicalDirectory(path string) (string, error) {
	absolute, err := filepath.Abs(path)
	if err != nil {
		return "", err
	}
	resolved, err := filepath.EvalSymlinks(absolute)
	if err != nil {
		return "", err
	}
	return filepath.Clean(resolved), nil
}

func pathContains(parent, candidate string) bool {
	relative, err := filepath.Rel(parent, candidate)
	return err == nil && relative != ".." && !strings.HasPrefix(relative, ".."+string(filepath.Separator))
}
