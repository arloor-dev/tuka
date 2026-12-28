//! portable-pty starts the child before exposing its handle. Attach the kill-on-close job
//! atomically at CreateProcessW instead, before even a profile script can start children.
use super::*;
use std::{
    ffi::OsStr,
    fs::File,
    mem::{size_of, size_of_val},
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    System::{Console::*, JobObjects::*, Pipes::CreatePipe, Threading::*},
};
fn check(ok: i32) -> Result<()> {
    if ok == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
fn wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain([0]).collect()
}
fn coord(s: Size) -> COORD {
    COORD {
        X: s.cols as i16,
        Y: s.rows as i16,
    }
}
struct ConPty {
    create: unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut HPCON) -> i32,
    resize: unsafe extern "system" fn(HPCON, COORD) -> i32,
    close: unsafe extern "system" fn(HPCON),
}
pub fn check_runtime() -> Result<()> {
    let path = std::env::current_exe()?;
    conpty(
        path.parent()
            .ok_or_else(|| anyhow::anyhow!("ConPTY path"))?,
    )?;
    Ok(())
}
fn conpty(dir: &Path) -> Result<&'static ConPty> {
    use windows_sys::Win32::System::LibraryLoader::*;
    static API: std::sync::OnceLock<Option<ConPty>> = std::sync::OnceLock::new();
    API.get_or_init(|| {
        if !dir.join("OpenConsole.exe").is_file() {
            return None;
        }
        let path = wide(dir.join("conpty.dll").as_os_str());
        // The module lives for the process lifetime. All HPCON operations
        // must come from this exact DLL, including error-path cleanup.
        unsafe {
            let dll = LoadLibraryExW(
                path.as_ptr(),
                null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            );
            if dll.is_null() {
                return None;
            }
            Some(ConPty {
                create: std::mem::transmute(GetProcAddress(
                    dll,
                    c"ConptyCreatePseudoConsole".as_ptr().cast(),
                )?),
                resize: std::mem::transmute(GetProcAddress(
                    dll,
                    c"ConptyResizePseudoConsole".as_ptr().cast(),
                )?),
                close: std::mem::transmute(GetProcAddress(
                    dll,
                    c"ConptyClosePseudoConsole".as_ptr().cast(),
                )?),
            })
        }
    })
    .as_ref()
    .ok_or_else(|| anyhow::anyhow!("请修复 Windows 终端组件 conpty.dll 和 OpenConsole.exe"))
}
struct Console(HPCON, &'static ConPty);
impl Drop for Console {
    fn drop(&mut self) {
        unsafe { (self.1.close)(self.0) }
    }
}
struct Attributes(Vec<usize>);
impl Drop for Attributes {
    fn drop(&mut self) {
        unsafe { DeleteProcThreadAttributeList(self.0.as_mut_ptr().cast()) }
    }
}
fn pipe() -> Result<(File, File)> {
    let (mut r, mut w) = (null_mut(), null_mut());
    unsafe {
        check(CreatePipe(&mut r, &mut w, null(), 0))?;
        Ok((File::from_raw_handle(r), File::from_raw_handle(w)))
    }
}
pub struct Process {
    job: OwnedHandle,
    child: OwnedHandle,
    console: Console,
}
impl Process {
    pub fn spawn(dir: &Path, exe: &Path, args: &[&str], s: Size) -> Result<Pipes> {
        let exe_path = std::env::current_exe()?;
        Self::spawn_with_runtime(
            dir,
            exe,
            args,
            s,
            exe_path
                .parent()
                .ok_or_else(|| anyhow::anyhow!("ConPTY path"))?,
        )
    }
    pub fn spawn_with_runtime(
        dir: &Path,
        exe: &Path,
        args: &[&str],
        s: Size,
        runtime: &Path,
    ) -> Result<Pipes> {
        ensure!(shell::directory(dir)? == dir, "启动目录已改变");
        let (input, writer) = pipe()?;
        let (reader, output) = pipe()?;
        let mut env = Vec::new();
        for (mut k, v) in shell::environment(exe) {
            k.push("=");
            k.push(v);
            env.extend(wide(&k))
        }
        env.push(0);
        let exe = wide(exe.as_os_str());
        let mut cmd = vec![34];
        cmd.extend_from_slice(&exe[..exe.len() - 1]);
        cmd.push(34);
        // Only fixed arguments; no command text or project path in the command line.
        for a in args {
            cmd.push(32);
            cmd.extend(a.encode_utf16())
        }
        cmd.push(0);
        let cwd = wide(dir.as_os_str());
        // Handles, backing buffers and attribute values stay live through CreateProcessW.
        unsafe {
            let job = CreateJobObjectW(null(), null());
            ensure!(!job.is_null(), "Job 创建失败");
            let owner = OwnedHandle::from_raw_handle(job);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            check(SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as _,
            ))?;
            let api = conpty(runtime)?;
            let mut con = 0;
            ensure!(
                (api.create)(
                    coord(s),
                    input.as_raw_handle(),
                    output.as_raw_handle(),
                    0,
                    &mut con
                ) >= 0,
                "ConPTY 创建失败"
            );
            let console = Console(con, api);
            drop((input, output));
            let mut n = 0;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut n);
            let mut buf = vec![0usize; n.div_ceil(size_of::<usize>())];
            let attrs = buf.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(attrs, 2, 0, &mut n))?;
            let _attrs = Attributes(buf);
            check(UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as _,
                con as _,
                size_of::<HPCON>(),
                null_mut(),
                null(),
            ))?;
            check(UpdateProcThreadAttribute(
                attrs,
                0,
                PROC_THREAD_ATTRIBUTE_JOB_LIST as _,
                (&raw const job).cast(),
                size_of::<HANDLE>(),
                null_mut(),
                null(),
            ))?;
            let mut start = STARTUPINFOEXW::default();
            start.StartupInfo.cb = size_of_val(&start) as _;
            // Do not leak output to inherited redirected parent streams.
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            start.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            start.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            start.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            start.lpAttributeList = attrs;
            let mut pi = PROCESS_INFORMATION::default();
            check(CreateProcessW(
                exe.as_ptr(),
                cmd.as_mut_ptr(),
                null(),
                null(),
                0,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                env.as_ptr().cast(),
                cwd.as_ptr(),
                &start.StartupInfo,
                &mut pi,
            ))?;
            CloseHandle(pi.hThread);
            Ok(Pipes {
                reader: Box::new(reader),
                writer: Box::new(writer),
                process: Self {
                    job: owner,
                    child: OwnedHandle::from_raw_handle(pi.hProcess),
                    console,
                },
            })
        }
    }
    pub fn resize(&self, s: Size) -> Result<()> {
        ensure!(
            unsafe { (self.console.1.resize)(self.console.0, coord(s)) } >= 0,
            "resize"
        );
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Option<u32>> {
        unsafe {
            let h = self.child.as_raw_handle();
            if WaitForSingleObject(h, 0) == WAIT_TIMEOUT {
                return Ok(None);
            }
            let mut code = 0;
            check(GetExitCodeProcess(h, &mut code))?;
            Ok(Some(code))
        }
    }
    pub fn has_foreground_job(&self) -> bool {
        unsafe {
            let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            QueryInformationJobObject(
                self.job.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of_val(&info) as _,
                null_mut(),
            ) == 0
                || info.ActiveProcesses != 1
        }
    }
    pub fn terminate(&mut self, _: bool) {
        unsafe {
            TerminateJobObject(self.job.as_raw_handle(), 1);
        }
    }
}
