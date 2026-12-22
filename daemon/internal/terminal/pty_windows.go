//go:build windows

package terminal

import (
	"os"
	"path/filepath"
	"unsafe"

	"golang.org/x/sys/windows"
)

func defaultCommand() ([]string, error) {
	var candidates []string
	for _, dir := range filepath.SplitList(os.Getenv("PATH")) {
		if filepath.IsAbs(dir) {
			candidates = append(candidates, filepath.Join(dir, "pwsh.exe"))
		}
	}
	fallback := filepath.Join(os.Getenv("SystemRoot"), `System32\WindowsPowerShell\v1.0\powershell.exe`)
	for _, exe := range append(candidates, fallback) {
		if info, err := os.Stat(exe); err == nil && filepath.IsAbs(exe) && info.Mode().IsRegular() {
			return []string{exe, "-NoLogo"}, nil
		}
	}
	return nil, os.ErrNotExist
}

type process struct {
	reader, writer      *os.File
	console, job, child windows.Handle
}

// ConPTY requires synchronous pipes. Neither end may be inherited by
// unrelated processes launched by the daemon.
func consolePipe() (*os.File, *os.File, error) {
	var read, write windows.Handle
	if err := windows.CreatePipe(&read, &write, nil, 0); err != nil {
		return nil, nil, err
	}
	return os.NewFile(uintptr(read), "conpty-read"), os.NewFile(uintptr(write), "conpty-write"), nil
}

func spawn(dir string, command []string, size Size) (*process, error) {
	if err := windows.NewLazySystemDLL("kernel32.dll").NewProc("CreatePseudoConsole").Find(); err != nil {
		return nil, err
	}
	exe, err := windows.UTF16PtrFromString(command[0])
	if err != nil {
		return nil, err
	}
	line, err := windows.UTF16PtrFromString(windows.ComposeCommandLine(command))
	if err != nil {
		return nil, err
	}
	cwd, err := windows.UTF16PtrFromString(dir)
	if err != nil {
		return nil, err
	}
	var env []uint16
	for _, entry := range environment(command[0]) {
		v, err := windows.UTF16FromString(entry)
		if err != nil {
			return nil, err
		}
		env = append(env, v...)
	}
	env = append(env, 0)

	p := &process{}
	defer func() {
		if p.child == 0 {
			if p.reader != nil {
				p.reader.Close()
			}
			if p.writer != nil {
				p.writer.Close()
			}
			if p.console != 0 {
				windows.ClosePseudoConsole(p.console)
			}
			if p.job != 0 {
				windows.CloseHandle(p.job)
			}
		}
	}()
	p.job, err = windows.CreateJobObject(nil, nil)
	if err != nil {
		return nil, err
	}
	var limits windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION
	limits.BasicLimitInformation.LimitFlags = windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
	if _, err := windows.SetInformationJobObject(p.job, windows.JobObjectExtendedLimitInformation,
		uintptr(unsafe.Pointer(&limits)), uint32(unsafe.Sizeof(limits))); err != nil {
		return nil, err
	}
	var in, out *os.File
	in, p.writer, err = consolePipe()
	if err != nil {
		return nil, err
	}
	defer in.Close()
	p.reader, out, err = consolePipe()
	if err != nil {
		return nil, err
	}
	defer out.Close()
	coord := windows.Coord{X: int16(size.Cols), Y: int16(size.Rows)}
	if err := windows.CreatePseudoConsole(coord, windows.Handle(in.Fd()), windows.Handle(out.Fd()), 0, &p.console); err != nil {
		return nil, err
	}
	attrs, err := windows.NewProcThreadAttributeList(2)
	if err != nil {
		return nil, err
	}
	defer attrs.Delete()
	// HPCON is passed by value, whereas JOB_LIST expects an array address.
	// Bind the job atomically before any PowerShell profile code can run.
	const procThreadAttributeJobList = 0x0002000d // PROC_THREAD_ATTRIBUTE_JOB_LIST
	if err := attrs.Update(windows.PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, *(*unsafe.Pointer)(unsafe.Pointer(&p.console)), unsafe.Sizeof(p.console)); err != nil {
		return nil, err
	}
	if err := attrs.Update(procThreadAttributeJobList, unsafe.Pointer(&p.job), unsafe.Sizeof(p.job)); err != nil {
		return nil, err
	}
	var si windows.StartupInfoEx
	si.Cb = uint32(unsafe.Sizeof(si))
	si.Flags = windows.STARTF_USESTDHANDLES
	si.StdInput, si.StdOutput, si.StdErr = windows.InvalidHandle, windows.InvalidHandle, windows.InvalidHandle
	si.ProcThreadAttributeList = attrs.List()
	var pi windows.ProcessInformation
	if err := windows.CreateProcess(exe, line, nil, nil, false,
		windows.EXTENDED_STARTUPINFO_PRESENT|windows.CREATE_UNICODE_ENVIRONMENT,
		&env[0], cwd, &si.StartupInfo, &pi); err != nil {
		return nil, err
	}
	windows.CloseHandle(pi.Thread)
	p.child = pi.Process
	return p, nil
}

func (p *process) Resize(cols, rows, _, _ uint16) error {
	return windows.ResizePseudoConsole(p.console, windows.Coord{X: int16(cols), Y: int16(rows)})
}

func (p *process) HasForegroundJob() bool {
	// JOBOBJECT_BASIC_ACCOUNTING_INFORMATION is absent from x/sys/windows.
	var info struct {
		TotalUserTime, TotalKernelTime, PeriodUserTime, PeriodKernelTime int64
		PageFaults, TotalProcesses, ActiveProcesses, TerminatedProcesses uint32
	}
	err := windows.QueryInformationJobObject(p.job, windows.JobObjectBasicAccountingInformation,
		uintptr(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info)), nil)
	return err == nil && info.ActiveProcesses > 1
}

func (p *process) Terminate(bool) { _ = windows.TerminateJobObject(p.job, 1) }

func (p *process) wait() uint32 {
	_, _ = windows.WaitForSingleObject(p.child, windows.INFINITE)
	var code uint32
	_ = windows.GetExitCodeProcess(p.child, &code)
	return code
}

func (p *process) drain() {
	windows.CloseHandle(p.child)
	windows.CloseHandle(p.job)
	// The reader must stay active while ConPTY flushes its final output.
	windows.ClosePseudoConsole(p.console)
	p.writer.Close()
}
