package processsandbox

import (
	"context"
	"fmt"
	"os"
	"os/exec"
	"runtime"
	"strconv"
	"strings"
)

const (
	probeArgument = "__tuke_landlock_probe"
	execArgument  = "__tuke_landlock_exec"
)

// Probe verifies the complete Landlock setup path in a disposable copy of the
// current executable. Probing in a child is required because a Landlock domain
// cannot be removed after it has been applied to a process.
func Probe(ctx context.Context, executable string, deniedDirectories []string) (int, error) {
	arguments := []string{probeArgument}
	for _, directory := range deniedDirectories {
		arguments = append(arguments, "--deny-dir", directory)
	}
	output, err := exec.CommandContext(ctx, executable, arguments...).CombinedOutput()
	if err != nil {
		message := strings.TrimSpace(string(output))
		if message == "" {
			message = err.Error()
		}
		return 0, fmt.Errorf("Landlock probe failed: %s", message)
	}
	abi, err := strconv.Atoi(strings.TrimSpace(string(output)))
	if err != nil || abi < minimumDatabaseProtectionABI {
		return abi, fmt.Errorf("Landlock ABI %d is below required ABI %d", abi, minimumDatabaseProtectionABI)
	}
	return abi, nil
}

// HandleInvocation handles the private modes used when the Tuka binary
// re-executes itself as a short-lived Landlock probe or shell launcher.
func HandleInvocation(arguments []string) (handled bool, err error) {
	if len(arguments) < 2 {
		return false, nil
	}
	switch arguments[1] {
	case probeArgument:
		// ABI < 8 applies a ruleset only to the calling thread. Pin this goroutine
		// through restriction and exit so the Go scheduler cannot move it to an
		// unrestricted runtime thread.
		runtime.LockOSThread()
		denied, err := parseDeniedArguments(arguments[2:])
		if err != nil {
			return true, err
		}
		abi, err := restrictLandlock(denied, nil)
		if err != nil {
			return true, err
		}
		_, err = fmt.Fprintln(os.Stdout, abi)
		return true, err
	case execArgument:
		runtime.LockOSThread()
		denied, allowed, command, commandArguments, err := parseExecArguments(arguments[2:])
		if err != nil {
			return true, err
		}
		if _, err := restrictLandlock(denied, allowed); err != nil {
			return true, err
		}
		return true, replaceProcess(command, append([]string{command}, commandArguments...), os.Environ())
	default:
		return false, nil
	}
}

func parseDeniedArguments(arguments []string) ([]string, error) {
	denied := make([]string, 0, len(arguments)/2)
	for len(arguments) > 0 {
		if arguments[0] != "--deny-dir" || len(arguments) < 2 || strings.TrimSpace(arguments[1]) == "" {
			return nil, fmt.Errorf("Landlock probe expects --deny-dir path pairs")
		}
		denied = append(denied, arguments[1])
		arguments = arguments[2:]
	}
	if len(denied) == 0 {
		return nil, fmt.Errorf("at least one denied directory is required")
	}
	return denied, nil
}

// WrapCommand builds arguments that re-execute Tuke, apply Landlock to the
// launcher, and finally replace it with command. Allowed directories re-grant
// full access to specific subtrees inside denied hierarchies, e.g. the
// invoking user's own materialized skill directory. The calling process itself
// is never sandboxed.
func WrapCommand(deniedDirectories, allowedDirectories []string, command string, arguments ...string) []string {
	wrapped := []string{execArgument}
	for _, directory := range deniedDirectories {
		wrapped = append(wrapped, "--deny-dir", directory)
	}
	for _, directory := range allowedDirectories {
		wrapped = append(wrapped, "--allow-dir", directory)
	}
	wrapped = append(wrapped, "--", command)
	return append(wrapped, arguments...)
}

func parseExecArguments(arguments []string) (denied, allowed []string, command string, commandArguments []string, err error) {
	for len(arguments) > 0 {
		switch arguments[0] {
		case "--deny-dir":
			if len(arguments) < 2 || strings.TrimSpace(arguments[1]) == "" {
				return nil, nil, "", nil, fmt.Errorf("--deny-dir requires a path")
			}
			denied = append(denied, arguments[1])
			arguments = arguments[2:]
		case "--allow-dir":
			if len(arguments) < 2 || strings.TrimSpace(arguments[1]) == "" {
				return nil, nil, "", nil, fmt.Errorf("--allow-dir requires a path")
			}
			allowed = append(allowed, arguments[1])
			arguments = arguments[2:]
		case "--":
			arguments = arguments[1:]
			if len(arguments) == 0 {
				return nil, nil, "", nil, fmt.Errorf("sandbox command is required")
			}
			return denied, allowed, arguments[0], arguments[1:], nil
		default:
			return nil, nil, "", nil, fmt.Errorf("unexpected sandbox argument %q", arguments[0])
		}
	}
	return nil, nil, "", nil, fmt.Errorf("sandbox command separator is required")
}
