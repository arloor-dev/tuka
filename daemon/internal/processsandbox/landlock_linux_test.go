//go:build linux

package processsandbox

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"runtime"
	"strings"
	"testing"
)

const landlockTestHelperEnvironment = "TUKE_LANDLOCK_TEST_HELPER"

func TestLandlockDeniesProtectedDirectoryAndAllowsSibling(t *testing.T) {
	if os.Getenv(landlockTestHelperEnvironment) == "1" {
		runtime.LockOSThread()
		denied := os.Getenv("TUKE_LANDLOCK_TEST_DENIED")
		allowed := os.Getenv("TUKE_LANDLOCK_TEST_ALLOWED")
		deniedAlias := os.Getenv("TUKE_LANDLOCK_TEST_DENIED_ALIAS")
		abi, err := restrictLandlock([]string{denied}, nil)
		if err != nil {
			_, _ = fmt.Fprintln(os.Stderr, err)
			os.Exit(2)
		}
		if _, err := os.ReadFile(filepath.Join(denied, "tuka.db")); !errors.Is(err, os.ErrPermission) {
			_, _ = fmt.Fprintf(os.Stderr, "protected read error = %v\n", err)
			os.Exit(3)
		}
		if _, err := os.ReadFile("tuka.db"); !errors.Is(err, os.ErrPermission) {
			_, _ = fmt.Fprintf(os.Stderr, "protected cwd-relative read error = %v\n", err)
			os.Exit(12)
		}
		if err := os.WriteFile(filepath.Join(denied, "new.db"), []byte("bad"), 0o600); !errors.Is(err, os.ErrPermission) {
			_, _ = fmt.Fprintf(os.Stderr, "protected write error = %v\n", err)
			os.Exit(4)
		}
		if err := os.Remove(filepath.Join(denied, "tuka.db")); !errors.Is(err, os.ErrPermission) {
			_, _ = fmt.Fprintf(os.Stderr, "protected remove error = %v\n", err)
			os.Exit(5)
		}
		if contents, err := os.ReadFile(filepath.Join("/proc/self/root", denied, "tuka.db")); err == nil {
			_, _ = fmt.Fprintf(os.Stderr, "protected /proc/self/root read succeeded: %q\n", contents)
			os.Exit(8)
		}
		if contents, err := os.ReadFile(filepath.Join(deniedAlias, "tuka.db")); err == nil {
			_, _ = fmt.Fprintf(os.Stderr, "protected symlink alias read succeeded: %q\n", contents)
			os.Exit(11)
		}
		if contents, err := os.ReadFile(os.Getenv("TUKE_LANDLOCK_TEST_PARENT_FD")); err == nil {
			_, _ = fmt.Fprintf(os.Stderr, "protected parent fd read succeeded: %q\n", contents)
			os.Exit(9)
		}
		if err := os.Link(filepath.Join(denied, "tuka.db"), filepath.Join(allowed, "linked.db")); err == nil {
			_, _ = fmt.Fprintln(os.Stderr, "protected hard link unexpectedly succeeded")
			os.Exit(10)
		}
		if contents, err := os.ReadFile(filepath.Join(allowed, "visible.txt")); err != nil || string(contents) != "visible" {
			_, _ = fmt.Fprintf(os.Stderr, "allowed read = %q, error = %v\n", contents, err)
			os.Exit(6)
		}
		if err := os.WriteFile(filepath.Join(allowed, "created.txt"), []byte("created"), 0o600); err != nil {
			_, _ = fmt.Fprintf(os.Stderr, "allowed write error = %v\n", err)
			os.Exit(7)
		}
		_, _ = fmt.Fprintln(os.Stdout, abi)
		return
	}

	root := t.TempDir()
	denied := filepath.Join(root, "data")
	allowed := filepath.Join(root, "workspace")
	deniedAlias := filepath.Join(root, "data-alias")
	if err := os.MkdirAll(denied, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.MkdirAll(allowed, 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(denied, deniedAlias); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(denied, "tuka.db"), []byte("secret"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(allowed, "visible.txt"), []byte("visible"), 0o600); err != nil {
		t.Fatal(err)
	}
	protectedFile, err := os.Open(filepath.Join(denied, "tuka.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer func() { _ = protectedFile.Close() }()

	command := exec.Command(os.Args[0], "-test.run=^TestLandlockDeniesProtectedDirectoryAndAllowsSibling$")
	// Enter the protected directory before applying Landlock to verify that an
	// inherited cwd cannot be used as a relative-path bypass.
	command.Dir = denied
	command.Env = append(os.Environ(),
		landlockTestHelperEnvironment+"=1",
		"TUKE_LANDLOCK_TEST_DENIED="+denied,
		"TUKE_LANDLOCK_TEST_DENIED_ALIAS="+deniedAlias,
		"TUKE_LANDLOCK_TEST_ALLOWED="+allowed,
		fmt.Sprintf("TUKE_LANDLOCK_TEST_PARENT_FD=/proc/%d/fd/%d", os.Getpid(), protectedFile.Fd()),
	)
	output, err := command.CombinedOutput()
	if err != nil {
		if strings.Contains(string(output), "not supported") || strings.Contains(string(output), "operation not supported") {
			t.Skipf("Landlock unavailable on test kernel: %s", output)
		}
		t.Fatalf("Landlock helper: %v\n%s", err, output)
	}
	if strings.TrimSpace(string(output)) == "" {
		t.Fatal("Landlock helper did not report its ABI")
	}
	if contents, err := os.ReadFile(filepath.Join(denied, "tuka.db")); err != nil || string(contents) != "secret" {
		t.Fatalf("parent process lost host access: contents = %q, error = %v", contents, err)
	}
}

const landlockAllowTestHelperEnvironment = "TUKE_LANDLOCK_ALLOW_TEST_HELPER"

// TestLandlockReallowsUserDirectoryInsideDeniedRoot verifies that an
// --allow-dir rule re-grants access to one user's materialized skill
// directory while sibling users under the same denied root stay unreachable.
func TestLandlockReallowsUserDirectoryInsideDeniedRoot(t *testing.T) {
	if os.Getenv(landlockAllowTestHelperEnvironment) == "1" {
		runtime.LockOSThread()
		deniedRoot := os.Getenv("TUKE_LANDLOCK_TEST_DENIED_ROOT")
		allowedUser := os.Getenv("TUKE_LANDLOCK_TEST_ALLOWED_USER")
		otherUser := os.Getenv("TUKE_LANDLOCK_TEST_OTHER_USER")
		abi, err := restrictLandlock([]string{deniedRoot}, []string{allowedUser})
		if err != nil {
			_, _ = fmt.Fprintln(os.Stderr, err)
			os.Exit(2)
		}
		if contents, err := os.ReadFile(filepath.Join(allowedUser, "script.sh")); err != nil || string(contents) != "echo mine" {
			_, _ = fmt.Fprintf(os.Stderr, "own skill read = %q, error = %v\n", contents, err)
			os.Exit(3)
		}
		if err := os.WriteFile(filepath.Join(allowedUser, "output.txt"), []byte("ok"), 0o600); err != nil {
			_, _ = fmt.Fprintf(os.Stderr, "own skill write error = %v\n", err)
			os.Exit(4)
		}
		if contents, err := os.ReadFile(filepath.Join(otherUser, "script.sh")); err == nil {
			_, _ = fmt.Fprintf(os.Stderr, "other user's skill unexpectedly readable: %q\n", contents)
			os.Exit(5)
		}
		if err := os.WriteFile(filepath.Join(deniedRoot, "escape.txt"), []byte("bad"), 0o600); !errors.Is(err, os.ErrPermission) {
			_, _ = fmt.Fprintf(os.Stderr, "denied root write error = %v\n", err)
			os.Exit(6)
		}
		_, _ = fmt.Fprintln(os.Stdout, abi)
		return
	}

	root := t.TempDir()
	deniedRoot := filepath.Join(root, "skills-workspace")
	allowedUser := filepath.Join(deniedRoot, "users", "user-a")
	otherUser := filepath.Join(deniedRoot, "users", "user-b")
	for _, directory := range []string{allowedUser, otherUser} {
		if err := os.MkdirAll(directory, 0o700); err != nil {
			t.Fatal(err)
		}
		if err := os.WriteFile(filepath.Join(directory, "script.sh"), []byte("echo mine"), 0o700); err != nil {
			t.Fatal(err)
		}
	}

	command := exec.Command(os.Args[0], "-test.run=^TestLandlockReallowsUserDirectoryInsideDeniedRoot$")
	command.Env = append(os.Environ(),
		landlockAllowTestHelperEnvironment+"=1",
		"TUKE_LANDLOCK_TEST_DENIED_ROOT="+deniedRoot,
		"TUKE_LANDLOCK_TEST_ALLOWED_USER="+allowedUser,
		"TUKE_LANDLOCK_TEST_OTHER_USER="+otherUser,
	)
	output, err := command.CombinedOutput()
	if err != nil {
		if strings.Contains(string(output), "not supported") || strings.Contains(string(output), "operation not supported") {
			t.Skipf("Landlock unavailable on test kernel: %s", output)
		}
		t.Fatalf("Landlock allow helper: %v\n%s", err, output)
	}
	if strings.TrimSpace(string(output)) == "" {
		t.Fatal("Landlock allow helper did not report its ABI")
	}
}
