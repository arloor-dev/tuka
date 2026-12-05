//go:build windows

package browseragent

import (
	"context"
	"os/exec"
	"slices"
	"strconv"
	"strings"
	"syscall"
	"time"
	"unsafe"
)

func configureBrowserProcess(cmd *exec.Cmd, headed bool) {
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: !headed}
}

func launchLiveBrowser(ctx context.Context, spec BrowserSpec, env []string) error {
	if err := ctx.Err(); err != nil {
		return err
	}
	exe, err := syscall.UTF16PtrFromString(spec.ExecutablePath)
	if err != nil {
		return err
	}
	args := syscall.EscapeArg(spec.ExecutablePath)
	if strings.TrimSpace(spec.ProfileDir) != "" {
		args += " " + syscall.EscapeArg("--profile-directory="+spec.ProfileDir)
	}
	commandLine, err := syscall.UTF16PtrFromString(args)
	if err != nil {
		return err
	}

	env = slices.Clone(env)
	slices.SortFunc(env, func(a, b string) int {
		return strings.Compare(strings.ToUpper(a), strings.ToUpper(b))
	})
	var envBlock []uint16
	for _, value := range env {
		entry, err := syscall.UTF16FromString(value)
		if err != nil {
			return err
		}
		envBlock = append(envBlock, entry...)
	}
	if len(envBlock) == 0 {
		envBlock = append(envBlock, 0)
	}
	envBlock = append(envBlock, 0)

	const swShowNoActivate = 4
	startup := syscall.StartupInfo{Flags: syscall.STARTF_USESHOWWINDOW, ShowWindow: swShowNoActivate}
	startup.Cb = uint32(unsafe.Sizeof(startup))
	var process syscall.ProcessInformation
	if err := syscall.CreateProcess(exe, commandLine, nil, nil, false, syscall.CREATE_UNICODE_ENVIRONMENT, &envBlock[0], nil, &startup, &process); err != nil {
		return err
	}
	_ = syscall.CloseHandle(process.Thread)
	_ = syscall.CloseHandle(process.Process)
	return nil
}

func configureCLICommand(cmd *exec.Cmd) {
	cmd.SysProcAttr = &syscall.SysProcAttr{HideWindow: true}
}

func terminateProcessTree(cmd *exec.Cmd, done <-chan struct{}) {
	if cmd == nil || cmd.Process == nil {
		return
	}
	pid := cmd.Process.Pid
	if pid > 0 {
		tk := exec.Command("taskkill", "/T", "/F", "/PID", strconv.Itoa(pid))
		configureCLICommand(tk)
		_ = tk.Run()
	}
	_ = cmd.Process.Kill()
	select {
	case <-done:
	case <-time.After(3 * time.Second):
	}
}
