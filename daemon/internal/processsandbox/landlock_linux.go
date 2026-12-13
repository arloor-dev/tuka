//go:build linux

package processsandbox

import (
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"unsafe"

	"golang.org/x/sys/unix"
)

const minimumDatabaseProtectionABI = 3

const (
	landlockABI2Rights = uint64(unix.LANDLOCK_ACCESS_FS_REFER)
	landlockABI3Rights = uint64(unix.LANDLOCK_ACCESS_FS_TRUNCATE)
	landlockABI5Rights = uint64(unix.LANDLOCK_ACCESS_FS_IOCTL_DEV)
)

var landlockABI1Rights = uint64(
	unix.LANDLOCK_ACCESS_FS_EXECUTE |
		unix.LANDLOCK_ACCESS_FS_WRITE_FILE |
		unix.LANDLOCK_ACCESS_FS_READ_FILE |
		unix.LANDLOCK_ACCESS_FS_READ_DIR |
		unix.LANDLOCK_ACCESS_FS_REMOVE_DIR |
		unix.LANDLOCK_ACCESS_FS_REMOVE_FILE |
		unix.LANDLOCK_ACCESS_FS_MAKE_CHAR |
		unix.LANDLOCK_ACCESS_FS_MAKE_DIR |
		unix.LANDLOCK_ACCESS_FS_MAKE_REG |
		unix.LANDLOCK_ACCESS_FS_MAKE_SOCK |
		unix.LANDLOCK_ACCESS_FS_MAKE_FIFO |
		unix.LANDLOCK_ACCESS_FS_MAKE_BLOCK |
		unix.LANDLOCK_ACCESS_FS_MAKE_SYM)

var landlockFileRights = uint64(
	unix.LANDLOCK_ACCESS_FS_EXECUTE |
		unix.LANDLOCK_ACCESS_FS_WRITE_FILE |
		unix.LANDLOCK_ACCESS_FS_READ_FILE |
		unix.LANDLOCK_ACCESS_FS_TRUNCATE |
		unix.LANDLOCK_ACCESS_FS_IOCTL_DEV)

func restrictLandlock(deniedDirectories, allowedDirectories []string) (int, error) {
	if len(deniedDirectories) == 0 {
		return 0, fmt.Errorf("at least one denied directory is required")
	}
	abi, err := landlockABI()
	if err != nil {
		return 0, err
	}
	if abi < minimumDatabaseProtectionABI {
		return abi, fmt.Errorf("landlock ABI %d is below required ABI %d", abi, minimumDatabaseProtectionABI)
	}
	denied, err := canonicalDeniedDirectories(deniedDirectories)
	if err != nil {
		return abi, err
	}
	rights := supportedFilesystemRights(abi)
	ruleset, err := createRuleset(rights)
	if err != nil {
		return abi, err
	}
	defer func() { _ = unix.Close(ruleset) }()
	if err := addAllowedHierarchy(ruleset, string(filepath.Separator), denied, rights); err != nil {
		return abi, err
	}
	// Landlock rules are additive allows: an explicit rule re-grants access to
	// a subtree inside a denied hierarchy, e.g. the invoking user's own
	// materialized skill directory while the shared skills root stays denied.
	for _, directory := range allowedDirectories {
		resolved, resolveErr := canonicalAllowedDirectory(directory)
		if resolveErr != nil {
			// A vanished per-user directory grants nothing; do not fail the
			// whole command over it.
			continue
		}
		if err := addPathRule(ruleset, resolved, rights, rights); err != nil {
			return abi, fmt.Errorf("allow Landlock directory %q: %w", resolved, err)
		}
	}
	if err := enforceRuleset(ruleset, abi); err != nil {
		return abi, err
	}
	return abi, nil
}

func canonicalAllowedDirectory(path string) (string, error) {
	absolute, err := filepath.Abs(strings.TrimSpace(path))
	if err != nil {
		return "", err
	}
	resolved, err := filepath.EvalSymlinks(absolute)
	if err != nil {
		return "", err
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return "", err
	}
	if !info.IsDir() {
		return "", fmt.Errorf("allowed path %q is not a directory", resolved)
	}
	if resolved == string(filepath.Separator) {
		return "", fmt.Errorf("filesystem root cannot be an allowed directory")
	}
	return filepath.Clean(resolved), nil
}

func landlockABI() (int, error) {
	result, _, errno := unix.Syscall(
		unix.SYS_LANDLOCK_CREATE_RULESET,
		0,
		0,
		uintptr(unix.LANDLOCK_CREATE_RULESET_VERSION),
	)
	if errno != 0 {
		return 0, fmt.Errorf("query Landlock ABI: %w", errno)
	}
	return int(result), nil
}

func supportedFilesystemRights(abi int) uint64 {
	rights := landlockABI1Rights
	if abi >= 2 {
		rights |= landlockABI2Rights
	}
	if abi >= 3 {
		rights |= landlockABI3Rights
	}
	if abi >= 5 {
		rights |= landlockABI5Rights
	}
	return rights
}

func createRuleset(rights uint64) (int, error) {
	attribute := unix.LandlockRulesetAttr{Handled_access_fs: rights}
	result, _, errno := unix.Syscall(
		unix.SYS_LANDLOCK_CREATE_RULESET,
		uintptr(unsafe.Pointer(&attribute)),
		unsafe.Sizeof(attribute),
		0,
	)
	if errno != 0 {
		return -1, fmt.Errorf("create Landlock ruleset: %w", errno)
	}
	return int(result), nil
}

func enforceRuleset(ruleset, abi int) error {
	if err := unix.Prctl(unix.PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0); err != nil {
		return fmt.Errorf("set no_new_privs: %w", err)
	}
	flags := uintptr(0)
	if abi >= 8 {
		flags = uintptr(unix.LANDLOCK_RESTRICT_SELF_TSYNC)
	}
	_, _, errno := unix.Syscall(unix.SYS_LANDLOCK_RESTRICT_SELF, uintptr(ruleset), flags, 0)
	if errno != 0 {
		return fmt.Errorf("enforce Landlock ruleset: %w", errno)
	}
	return nil
}

func canonicalDeniedDirectories(paths []string) ([]string, error) {
	canonical := make([]string, 0, len(paths))
	for _, path := range paths {
		absolute, err := filepath.Abs(strings.TrimSpace(path))
		if err != nil {
			return nil, fmt.Errorf("resolve denied directory %q: %w", path, err)
		}
		resolved, err := filepath.EvalSymlinks(absolute)
		if err != nil {
			return nil, fmt.Errorf("resolve denied directory symlinks %q: %w", absolute, err)
		}
		info, err := os.Stat(resolved)
		if err != nil {
			return nil, fmt.Errorf("stat denied directory %q: %w", resolved, err)
		}
		if !info.IsDir() {
			return nil, fmt.Errorf("denied path %q is not a directory", resolved)
		}
		if resolved == string(filepath.Separator) {
			return nil, fmt.Errorf("filesystem root cannot be the denied directory")
		}
		canonical = append(canonical, filepath.Clean(resolved))
	}
	slices.Sort(canonical)
	canonical = slices.Compact(canonical)
	filtered := canonical[:0]
	for _, candidate := range canonical {
		covered := false
		for _, parent := range filtered {
			if pathWithin(candidate, parent) {
				covered = true
				break
			}
		}
		if !covered {
			filtered = append(filtered, candidate)
		}
	}
	return filtered, nil
}

// addAllowedHierarchy grants all supported filesystem rights everywhere except
// denied directory hierarchies. Directory enumeration remains available on
// their ancestors, but file reads, writes, creates, removal and execution below
// a denied directory have no matching allow rule and are therefore denied.
func addAllowedHierarchy(ruleset int, current string, denied []string, rights uint64) error {
	if err := addPathRule(ruleset, current, uint64(unix.LANDLOCK_ACCESS_FS_READ_DIR), rights); err != nil {
		return fmt.Errorf("allow directory enumeration for %q: %w", current, err)
	}
	entries, err := os.ReadDir(current)
	if err != nil {
		return fmt.Errorf("enumerate %q for Landlock rules: %w", current, err)
	}
	for _, entry := range entries {
		child := filepath.Join(current, entry.Name())
		resolvedChild, err := filepath.EvalSymlinks(child)
		if err != nil {
			return fmt.Errorf("resolve Landlock path %q: %w", child, err)
		}
		if pathCoveredByDenied(resolvedChild, denied) {
			continue
		}
		childDenied := deniedDescendants(resolvedChild, denied)
		if len(childDenied) > 0 {
			// A symlink to an ancestor of a denied directory would otherwise add
			// a broad alias rule that re-allows the protected hierarchy. The
			// canonical hierarchy is handled through its non-symlink path.
			if filepath.Clean(resolvedChild) != filepath.Clean(child) {
				continue
			}
			if err := addAllowedHierarchy(ruleset, child, childDenied, rights); err != nil {
				return err
			}
			continue
		}
		if err := addPathRule(ruleset, child, rights, rights); err != nil {
			return fmt.Errorf("allow Landlock path %q: %w", child, err)
		}
	}
	return nil
}

func pathCoveredByDenied(path string, denied []string) bool {
	for _, protected := range denied {
		if pathWithin(path, protected) {
			return true
		}
	}
	return false
}

func deniedDescendants(parent string, denied []string) []string {
	result := make([]string, 0, len(denied))
	for _, candidate := range denied {
		if pathWithin(candidate, parent) && candidate != parent {
			result = append(result, candidate)
		}
	}
	return result
}

func pathWithin(candidate, parent string) bool {
	relative, err := filepath.Rel(parent, candidate)
	return err == nil && relative != ".." && !strings.HasPrefix(relative, ".."+string(filepath.Separator))
}

func addPathRule(ruleset int, path string, requestedRights, supportedRights uint64) error {
	info, err := os.Stat(path)
	if err != nil {
		return err
	}
	rights := requestedRights & supportedRights
	if !info.IsDir() {
		rights &= landlockFileRights
	}
	if rights == 0 {
		return nil
	}
	pathFD, err := unix.Open(path, unix.O_PATH|unix.O_CLOEXEC, 0)
	if err != nil {
		return err
	}
	defer func() { _ = unix.Close(pathFD) }()
	attribute := unix.LandlockPathBeneathAttr{
		Allowed_access: rights,
		Parent_fd:      int32(pathFD),
	}
	_, _, errno := unix.Syscall6(
		unix.SYS_LANDLOCK_ADD_RULE,
		uintptr(ruleset),
		uintptr(unix.LANDLOCK_RULE_PATH_BENEATH),
		uintptr(unsafe.Pointer(&attribute)),
		0,
		0,
		0,
	)
	if errno != 0 {
		return errno
	}
	return nil
}

func replaceProcess(command string, arguments, environment []string) error {
	resolved, err := execLookPath(command)
	if err != nil {
		return err
	}
	return unix.Exec(resolved, arguments, environment)
}

func execLookPath(command string) (string, error) {
	if strings.ContainsRune(command, filepath.Separator) {
		return command, nil
	}
	for _, directory := range filepath.SplitList(os.Getenv("PATH")) {
		candidate := filepath.Join(directory, command)
		if err := unix.Access(candidate, unix.X_OK); err == nil {
			return candidate, nil
		}
	}
	return "", errors.New("executable file not found in PATH")
}
