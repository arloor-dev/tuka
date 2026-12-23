//go:build unix

package terminal

import (
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"runtime"
	"strings"
	"time"

	"github.com/creack/pty"
	"golang.org/x/sys/unix"
)

func defaultCommand() ([]string, error) {
	var candidates []string
	if u, err := user.Current(); err == nil {
		if data, err := os.ReadFile("/etc/passwd"); err == nil {
			for line := range strings.SplitSeq(string(data), "\n") {
				fields := strings.Split(line, ":")
				if len(fields) == 7 && fields[2] == u.Uid {
					candidates = append(candidates, fields[6])
					break
				}
			}
		}
	}
	candidates = append(candidates, os.Getenv("SHELL"))
	if runtime.GOOS == "darwin" {
		candidates = append(candidates, "/bin/zsh")
	}
	for _, exe := range append(candidates, "/bin/bash", "/bin/sh") {
		if filepath.IsAbs(exe) {
			if info, err := os.Stat(exe); err == nil && info.Mode().IsRegular() && unix.Access(exe, unix.X_OK) == nil {
				return []string{exe, "-il"}, nil
			}
		}
	}
	return nil, os.ErrNotExist
}

type process struct {
	cmd            *exec.Cmd
	reader, writer *os.File
	foreground     int
	killAt         time.Time
}

func spawn(dir string, command []string, size Size) (*process, error) {
	const guard = `[ . -ef "$1" ] || exit 125; shift; exec "$@"`
	cmd := exec.Command("/bin/sh", append([]string{"-c", guard, "tuka-cwd", dir}, command...)...)
	cmd.Dir, cmd.Env = dir, environment(command[0])
	master, err := pty.StartWithSize(cmd, &pty.Winsize{Cols: size.Cols, Rows: size.Rows, X: size.PixelWidth, Y: size.PixelHeight})
	if err != nil {
		return nil, err
	}
	defer master.Close()
	// Register a nonblocking duplicate with Go's poller so Close and deadlines
	// can interrupt IO even when a descendant keeps the slave open.
	fd, err := unix.FcntlInt(master.Fd(), unix.F_DUPFD_CLOEXEC, 0)
	if err == nil {
		if err = unix.SetNonblock(fd, true); err == nil {
			f := os.NewFile(uintptr(fd), master.Name())
			if err = f.SetDeadline(time.Time{}); err == nil {
				return &process{cmd: cmd, reader: f, writer: f}, nil
			}
			f.Close()
		} else {
			unix.Close(fd)
		}
	}
	cmd.Process.Kill()
	cmd.Wait()
	return nil, err
}

func (p *process) Resize(cols, rows, pixelW, pixelH uint16) error {
	return pty.Setsize(p.reader, &pty.Winsize{Cols: cols, Rows: rows, X: pixelW, Y: pixelH})
}

func (p *process) foregroundGroup() int {
	group, err := unix.IoctlGetInt(int(p.reader.Fd()), unix.TIOCGPGRP)
	if err != nil || group <= 1 || group == unix.Getpgrp() {
		return 0
	}
	return group
}

func (p *process) HasForegroundJob() bool {
	group := p.foregroundGroup()
	// Unknown foreground ownership must not make a shell eligible for idle closure.
	return group == 0 || group != p.cmd.Process.Pid
}

func (p *process) Terminate(force bool) {
	sig := unix.SIGHUP
	if force {
		sig = unix.SIGKILL
	}
	group := p.foregroundGroup()
	if group != 0 {
		_ = unix.Kill(-group, sig)
	}
	// tcgetpgrp can lose the job when the session leader handles HUP first.
	if force && p.foreground != 0 && group != p.foreground {
		_ = unix.Kill(-p.foreground, sig)
	}
	if !force {
		p.foreground = group
		p.killAt = time.Now().Add(gracePeriod)
	} else {
		p.foreground = 0
	}
	if group != p.cmd.Process.Pid {
		_ = p.cmd.Process.Signal(sig)
	}
}

func (p *process) wait() uint32 {
	_ = p.cmd.Wait()
	if p.cmd.ProcessState == nil {
		return 1
	}
	if code := p.cmd.ProcessState.ExitCode(); code >= 0 {
		return uint32(code)
	}
	if status, ok := p.cmd.ProcessState.Sys().(unix.WaitStatus); ok {
		return 128 + uint32(status.Signal())
	}
	return 1
}

func (p *process) drain() {
	// The shell may have exited before the escalation timer. A foreground
	// job that ignored HUP still owns its process group.
	if p.foreground != 0 && unix.Kill(-p.foreground, 0) == nil {
		time.Sleep(time.Until(p.killAt))
		_ = unix.Kill(-p.foreground, unix.SIGKILL)
	}
	// A background process may still own the slave. Bound the final read.
	_ = p.reader.SetReadDeadline(time.Now().Add(150 * time.Millisecond))
}
