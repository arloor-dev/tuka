//! Cross-platform login auto-start support for Windows and macOS.
//!
//! - **Windows**: Registers/removes `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Tuka`
//!   pointing to `"<tuka.exe>" --autostart` via Win32 Registry APIs (no admin privileges
//!   required), and respects / clears Windows Task Manager's `StartupApproved\Run` override.
//! - **macOS**: Writes/removes a user LaunchAgent plist at
//!   `~/Library/LaunchAgents/com.arloor.tuka.plist` with `RunAtLoad=true`,
//!   `ProcessType=Interactive`, `LimitLoadToSessionType=Aqua`, and
//!   `AssociatedBundleIdentifiers=["com.arloor.tuka"]`.

use anyhow::{Context, Result, anyhow};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// CLI flag passed by OS login auto-start entries so Tuka starts quietly in the system tray.
pub const AUTOSTART_ARG: &str = "--autostart";

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const WINDOWS_RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const WINDOWS_STARTUP_APPROVED_SUBKEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
const WINDOWS_VALUE_NAME: &str = "Tuka";

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MACOS_LAUNCH_AGENT_LABEL: &str = "com.arloor.tuka";
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MACOS_PLIST_FILENAME: &str = "com.arloor.tuka.plist";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutostartStatus {
    pub supported: bool,
    pub enabled: bool,
    pub target_display: String,
    pub detail: String,
}

impl AutostartStatus {
    #[allow(dead_code)]
    pub fn unsupported() -> Self {
        Self {
            supported: false,
            enabled: false,
            target_display: String::new(),
            detail: "当前平台暂不支持自动注册开机自启动。".to_string(),
        }
    }
}

/// Returns whether the current OS supports Tuka's built-in auto-start integration.
#[allow(dead_code)]
pub fn is_supported() -> bool {
    cfg!(any(target_os = "windows", target_os = "macos"))
}

/// Returns whether the current process was started with `--autostart`.
pub fn is_autostart_launch() -> bool {
    has_autostart_arg(std::env::args_os())
}

fn has_autostart_arg<I, S>(args: I) -> bool
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    args.into_iter()
        .skip(1)
        .any(|arg| arg.as_ref() == OsStr::new(AUTOSTART_ARG))
}

/// Queries the actual OS auto-start registration state.
pub fn status() -> AutostartStatus {
    #[cfg(target_os = "windows")]
    {
        windows_impl::status()
    }
    #[cfg(target_os = "macos")]
    {
        macos_impl::status()
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        AutostartStatus::unsupported()
    }
}

/// Convenience helper returning whether OS auto-start is currently active.
pub fn is_enabled() -> bool {
    status().enabled
}

/// Enables or disables login auto-start for the current executable and returns the refreshed status.
pub fn set_enabled(enabled: bool) -> Result<AutostartStatus> {
    #[cfg(target_os = "windows")]
    {
        windows_impl::set_enabled(enabled)
    }
    #[cfg(target_os = "macos")]
    {
        macos_impl::set_enabled(enabled)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        let _ = enabled;
        Err(anyhow!("当前操作系统暂不支持开机自启动"))
    }
}

/// Resolves the current executable path, stripping any Windows `\\?\` verbatim prefix.
#[allow(dead_code)]
fn current_executable_path() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("获取当前 Tuka 可执行文件路径失败")?;
    Ok(strip_windows_verbatim_prefix(&exe))
}

#[allow(dead_code)]
fn strip_windows_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{rest}"))
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(rest)
    } else {
        path.to_path_buf()
    }
}

#[allow(dead_code)]
fn validate_executable_path(exe_path: &Path) -> Result<String> {
    let path_str = exe_path
        .to_str()
        .ok_or_else(|| anyhow!("可执行文件路径包含非法 Unicode 字符"))?;
    if path_str.trim().is_empty() {
        return Err(anyhow!("可执行文件路径为空"));
    }
    if path_str.chars().any(|c| matches!(c, '\0' | '\r' | '\n')) {
        return Err(anyhow!("可执行文件路径包含非法控制字符"));
    }
    Ok(path_str.to_string())
}

#[allow(dead_code)]
fn format_windows_run_command(exe_path: &Path) -> Result<String> {
    let cleaned = strip_windows_verbatim_prefix(exe_path);
    let path_str = validate_executable_path(&cleaned)?;
    if path_str.contains('"') {
        return Err(anyhow!("Windows 可执行文件路径不能包含双引号"));
    }
    Ok(format!("\"{path_str}\" {AUTOSTART_ARG}"))
}

#[allow(dead_code)]
fn parse_windows_run_command(command: &str) -> Option<String> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        if exe.is_empty() {
            None
        } else {
            Some(exe.to_string())
        }
    } else {
        trimmed.split_whitespace().next().map(str::to_string)
    }
}

/// Decodes Windows Explorer's `StartupApproved\Run` binary state.
///
/// Windows marks an entry disabled when the first byte has bit 0 set (e.g. `0x03`, `0x01`)
/// and enabled when bit 0 is clear (e.g. `0x02`, `0x00`).
#[allow(dead_code)]
fn is_windows_startup_approved_disabled(data: &[u8]) -> bool {
    data.first().is_some_and(|first| (first & 0x01) != 0)
}

#[allow(dead_code)]
fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[allow(dead_code)]
fn xml_unescape(raw: &str) -> String {
    raw.replace("&apos;", "'")
        .replace("&quot;", "\"")
        .replace("&gt;", ">")
        .replace("&lt;", "<")
        .replace("&amp;", "&")
}

#[allow(dead_code)]
fn render_macos_launch_agent_plist(exe_path: &Path) -> Result<String> {
    let path_str = validate_executable_path(exe_path)?;
    let escaped_exe = xml_escape(&path_str);
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{MACOS_LAUNCH_AGENT_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{escaped_exe}</string>
    <string>{AUTOSTART_ARG}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <false/>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>LimitLoadToSessionType</key>
  <string>Aqua</string>
  <key>AssociatedBundleIdentifiers</key>
  <array>
    <string>{MACOS_LAUNCH_AGENT_LABEL}</string>
  </array>
</dict>
</plist>
"#
    ))
}

#[allow(dead_code)]
fn parse_macos_plist_program(plist_xml: &str) -> Option<String> {
    let key_marker = "<key>ProgramArguments</key>";
    let after_key = plist_xml.split_once(key_marker)?.1;
    let after_array = after_key.split_once("<array>")?.1;
    let array_body = after_array.split_once("</array>")?.0;
    let after_open = array_body.split_once("<string>")?.1;
    let raw = after_open.split_once("</string>")?.0.trim();
    if raw.is_empty() {
        None
    } else {
        Some(xml_unescape(raw))
    }
}

#[allow(dead_code)]
fn write_launch_agent_plist(plist_path: &Path, exe_path: &Path) -> Result<()> {
    let parent = plist_path
        .parent()
        .ok_or_else(|| anyhow!("无效的 LaunchAgent 路径: {}", plist_path.display()))?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("创建 LaunchAgents 目录失败: {}", parent.display()))?;
    let content = render_macos_launch_agent_plist(exe_path)?;
    let tmp_path = parent.join(format!(
        ".{MACOS_PLIST_FILENAME}.{}.tmp",
        std::process::id()
    ));
    std::fs::write(&tmp_path, content.as_bytes())
        .with_context(|| format!("写入临时 LaunchAgent 配置失败: {}", tmp_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp_path, std::fs::Permissions::from_mode(0o644));
    }
    if let Err(err) = std::fs::rename(&tmp_path, plist_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "替换 LaunchAgent 配置文件失败: {}",
                plist_path.display()
            )
        });
    }
    Ok(())
}

#[allow(dead_code)]
fn remove_launch_agent_plist(plist_path: &Path) -> Result<()> {
    match std::fs::remove_file(plist_path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err)
            .with_context(|| format!("移除 LaunchAgent 配置文件失败: {}", plist_path.display())),
    }
}

#[cfg(target_os = "windows")]
mod windows_impl {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{
        ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_BINARY, REG_EXPAND_SZ,
        REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteValueW,
        RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    };

    fn to_wide_null(s: &str) -> Vec<u16> {
        OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    struct RegKeyGuard(HKEY);

    impl Drop for RegKeyGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    RegCloseKey(self.0);
                }
            }
        }
    }

    fn open_hkcu(subkey: &str, access: u32) -> Result<Option<RegKeyGuard>> {
        let wide_subkey = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                wide_subkey.as_ptr(),
                0,
                access,
                &mut hkey,
            )
        };
        if status == ERROR_SUCCESS {
            Ok(Some(RegKeyGuard(hkey)))
        } else if status == ERROR_FILE_NOT_FOUND {
            Ok(None)
        } else {
            Err(anyhow!("打开 Windows 注册表键 {subkey} 失败 (错误码 {status})"))
        }
    }

    fn create_hkcu(subkey: &str, access: u32) -> Result<RegKeyGuard> {
        let wide_subkey = to_wide_null(subkey);
        let mut hkey: HKEY = std::ptr::null_mut();
        let status = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide_subkey.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                access,
                std::ptr::null(),
                &mut hkey,
                std::ptr::null_mut(),
            )
        };
        if status == ERROR_SUCCESS {
            Ok(RegKeyGuard(hkey))
        } else {
            Err(anyhow!("创建或打开 Windows 注册表键 {subkey} 失败 (错误码 {status})"))
        }
    }

    fn query_string_value(key: &RegKeyGuard, value_name: &str) -> Result<Option<String>> {
        let wide_name = to_wide_null(value_name);
        let mut value_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
            return Err(anyhow!("读取注册表项 {value_name} 失败 (错误码 {status})"));
        }
        if value_type != REG_SZ && value_type != REG_EXPAND_SZ {
            return Ok(None);
        }
        let mut buf = vec![0u8; byte_len as usize];
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(anyhow!("读取注册表值 {value_name} 失败 (错误码 {status})"));
        }
        let u16_len = (byte_len as usize) / 2;
        let mut units = Vec::with_capacity(u16_len);
        for chunk in buf[..u16_len * 2].chunks_exact(2) {
            units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
        }
        while units.last() == Some(&0) {
            units.pop();
        }
        Ok(Some(String::from_utf16_lossy(&units)))
    }

    fn query_binary_value(key: &RegKeyGuard, value_name: &str) -> Result<Option<Vec<u8>>> {
        let wide_name = to_wide_null(value_name);
        let mut value_type: u32 = 0;
        let mut byte_len: u32 = 0;
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                std::ptr::null_mut(),
                &mut byte_len,
            )
        };
        if status == ERROR_FILE_NOT_FOUND {
            return Ok(None);
        }
        if status != ERROR_SUCCESS && status != ERROR_MORE_DATA {
            return Err(anyhow!("读取注册表二进制项 {value_name} 失败 (错误码 {status})"));
        }
        if value_type != REG_BINARY {
            return Ok(None);
        }
        let mut buf = vec![0u8; byte_len as usize];
        let status = unsafe {
            RegQueryValueExW(
                key.0,
                wide_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                buf.as_mut_ptr(),
                &mut byte_len,
            )
        };
        if status != ERROR_SUCCESS {
            return Err(anyhow!("读取注册表二进制值 {value_name} 失败 (错误码 {status})"));
        }
        buf.truncate(byte_len as usize);
        Ok(Some(buf))
    }

    fn delete_value_if_exists(subkey: &str, value_name: &str) -> Result<()> {
        let Some(key) = open_hkcu(subkey, KEY_SET_VALUE)? else {
            return Ok(());
        };
        let wide_name = to_wide_null(value_name);
        let status = unsafe { RegDeleteValueW(key.0, wide_name.as_ptr()) };
        if status == ERROR_SUCCESS || status == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(anyhow!(
                "删除 Windows 注册表项 {subkey}\\{value_name} 失败 (错误码 {status})"
            ))
        }
    }

    fn is_disabled_in_task_manager() -> bool {
        let Ok(Some(key)) = open_hkcu(WINDOWS_STARTUP_APPROVED_SUBKEY, KEY_QUERY_VALUE) else {
            return false;
        };
        matches!(
            query_binary_value(&key, WINDOWS_VALUE_NAME),
            Ok(Some(data)) if is_windows_startup_approved_disabled(&data)
        )
    }

    pub fn status() -> AutostartStatus {
        let run_value = open_hkcu(WINDOWS_RUN_SUBKEY, KEY_QUERY_VALUE)
            .ok()
            .flatten()
            .and_then(|key| query_string_value(&key, WINDOWS_VALUE_NAME).ok().flatten());

        match run_value {
            Some(cmd) if !cmd.trim().is_empty() => {
                let target = parse_windows_run_command(&cmd).unwrap_or_else(|| cmd.clone());
                if is_disabled_in_task_manager() {
                    AutostartStatus {
                        supported: true,
                        enabled: false,
                        target_display: target,
                        detail: "注册表项存在，但已在 Windows 任务管理器启动项中被禁用；重新开启即可恢复。"
                            .to_string(),
                    }
                } else {
                    AutostartStatus {
                        supported: true,
                        enabled: true,
                        target_display: target,
                        detail: "已注册到当前用户 Windows 登录启动项（HKCU\\...\\Run），开机后将静默启动到系统托盘。"
                            .to_string(),
                    }
                }
            }
            _ => AutostartStatus {
                supported: true,
                enabled: false,
                target_display: String::new(),
                detail: "关闭状态。开启后登录 Windows 将自动静默启动到系统托盘，保持飞书长连接与定时任务后台运行。"
                    .to_string(),
            },
        }
    }

    pub fn set_enabled(enabled: bool) -> Result<AutostartStatus> {
        if enabled {
            let exe = current_executable_path()?;
            let command = format_windows_run_command(&exe)?;
            let key = create_hkcu(WINDOWS_RUN_SUBKEY, KEY_SET_VALUE)?;
            let wide_name = to_wide_null(WINDOWS_VALUE_NAME);
            let wide_val = to_wide_null(&command);
            let byte_len = (wide_val.len() * std::mem::size_of::<u16>()) as u32;
            let status = unsafe {
                RegSetValueExW(
                    key.0,
                    wide_name.as_ptr(),
                    0,
                    REG_SZ,
                    wide_val.as_ptr() as *const u8,
                    byte_len,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(anyhow!(
                    "写入 Windows 开机自启动注册表项失败 (错误码 {status})"
                ));
            }
            // Clear any prior "Disabled" flag set from Windows Task Manager so re-enabling works.
            let _ = delete_value_if_exists(WINDOWS_STARTUP_APPROVED_SUBKEY, WINDOWS_VALUE_NAME);
        } else {
            delete_value_if_exists(WINDOWS_RUN_SUBKEY, WINDOWS_VALUE_NAME)?;
            let _ = delete_value_if_exists(WINDOWS_STARTUP_APPROVED_SUBKEY, WINDOWS_VALUE_NAME);
        }
        Ok(status())
    }
}

#[cfg(target_os = "macos")]
mod macos_impl {
    use super::*;
    use std::process::{Command, Stdio};

    fn launch_agent_path() -> Result<PathBuf> {
        let home = dirs::home_dir().ok_or_else(|| anyhow!("无法确定当前用户主目录"))?;
        Ok(home
            .join("Library")
            .join("LaunchAgents")
            .join(MACOS_PLIST_FILENAME))
    }

    fn current_uid() -> Option<String> {
        let out = Command::new("id")
            .arg("-u")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let uid = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if uid.is_empty() || !uid.chars().all(|c| c.is_ascii_digit()) {
            None
        } else {
            Some(uid)
        }
    }

    /// Best-effort clears any prior `launchctl disable` override without launching immediately.
    fn clear_launchd_disabled_override() {
        let Some(uid) = current_uid() else {
            return;
        };
        let target = format!("gui/{uid}/{MACOS_LAUNCH_AGENT_LABEL}");
        let _ = Command::new("launchctl")
            .args(["enable", &target])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    pub fn status() -> AutostartStatus {
        let Ok(plist_path) = launch_agent_path() else {
            return AutostartStatus::unsupported();
        };
        match std::fs::read_to_string(&plist_path) {
            Ok(xml) => {
                let target = parse_macos_plist_program(&xml)
                    .unwrap_or_else(|| plist_path.display().to_string());
                AutostartStatus {
                    supported: true,
                    enabled: true,
                    target_display: target,
                    detail: format!(
                        "已通过 LaunchAgent（{}）启用开机自启动，登录后将静默启动到菜单栏托盘。",
                        plist_path.display()
                    ),
                }
            }
            Err(_) => AutostartStatus {
                supported: true,
                enabled: false,
                target_display: String::new(),
                detail: "关闭状态。开启后将创建用户 LaunchAgent，登录 macOS 时自动静默启动到菜单栏托盘，保持飞书长连接与定时任务后台运行。"
                    .to_string(),
            },
        }
    }

    pub fn set_enabled(enabled: bool) -> Result<AutostartStatus> {
        let plist_path = launch_agent_path()?;
        if enabled {
            let exe = current_executable_path()?;
            write_launch_agent_plist(&plist_path, &exe)?;
            clear_launchd_disabled_override();
        } else {
            // Only remove the plist so disabling from a login-launched instance does not
            // send SIGTERM to the currently running Tuka session via `launchctl bootout`.
            remove_launch_agent_plist(&plist_path)?;
        }
        Ok(status())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::RngCore;

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let mut bytes = [0u8; 6];
        rand::rng().fill_bytes(&mut bytes);
        let suffix: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        std::env::temp_dir().join(format!("{prefix}-{suffix}"))
    }

    #[test]
    fn detects_autostart_cli_flag_in_argv() {
        assert!(has_autostart_arg(["tuka", "--autostart"]));
        assert!(has_autostart_arg(["tuka", "--foo", "--autostart"]));
        assert!(!has_autostart_arg(["tuka"]));
        assert!(!has_autostart_arg(["--autostart"]));
        assert!(!has_autostart_arg(["tuka", "--autostart=false"]));
    }

    #[test]
    fn formats_and_parses_windows_run_command_with_spaces_and_verbatim_prefix() {
        let exe = Path::new(r"\\?\C:\Users\Alice Smith\AppData\Local\Programs\Tuka\tuka.exe");
        let cmd = format_windows_run_command(exe).expect("format run command");
        assert_eq!(
            cmd,
            r#""C:\Users\Alice Smith\AppData\Local\Programs\Tuka\tuka.exe" --autostart"#
        );
        assert_eq!(
            parse_windows_run_command(&cmd).as_deref(),
            Some(r"C:\Users\Alice Smith\AppData\Local\Programs\Tuka\tuka.exe")
        );

        let unc = Path::new(r"\\?\UNC\server\share\Tuka\tuka.exe");
        assert_eq!(
            strip_windows_verbatim_prefix(unc),
            PathBuf::from(r"\\server\share\Tuka\tuka.exe")
        );
    }

    #[test]
    fn decodes_windows_startup_approved_disabled_flag() {
        assert!(!is_windows_startup_approved_disabled(&[]));
        assert!(!is_windows_startup_approved_disabled(&[0x02, 0x00, 0x00, 0x00]));
        assert!(!is_windows_startup_approved_disabled(&[0x06, 0x00, 0x00, 0x00]));
        assert!(is_windows_startup_approved_disabled(&[0x03, 0x00, 0x00, 0x00]));
        assert!(is_windows_startup_approved_disabled(&[0x01, 0x00, 0x00, 0x00]));
    }

    #[test]
    fn renders_and_roundtrips_macos_launch_agent_plist_with_xml_escaping() {
        let exe = Path::new("/Applications/Tuka & Dev's <App>/Tuka.app/Contents/MacOS/tuka");
        let plist = render_macos_launch_agent_plist(exe).expect("render plist");
        assert!(plist.contains("<string>com.arloor.tuka</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n  <true/>"));
        assert!(plist.contains("<key>AssociatedBundleIdentifiers</key>"));
        assert!(plist.contains("<string>--autostart</string>"));
        assert!(plist.contains("&amp;"));
        assert!(plist.contains("&apos;"));
        assert!(plist.contains("&lt;App&gt;"));

        let parsed = parse_macos_plist_program(&plist).expect("parse program");
        assert_eq!(
            parsed,
            "/Applications/Tuka & Dev's <App>/Tuka.app/Contents/MacOS/tuka"
        );
    }

    #[test]
    fn writes_and_removes_macos_plist_file_atomically() {
        let dir = unique_temp_dir("tuka-autostart-plist");
        let plist_path = dir.join("LaunchAgents").join(MACOS_PLIST_FILENAME);
        let exe = Path::new("/Applications/Tuka.app/Contents/MacOS/tuka");

        write_launch_agent_plist(&plist_path, exe).expect("write plist");
        let content = std::fs::read_to_string(&plist_path).expect("read plist");
        assert_eq!(
            parse_macos_plist_program(&content).as_deref(),
            Some("/Applications/Tuka.app/Contents/MacOS/tuka")
        );

        remove_launch_agent_plist(&plist_path).expect("remove plist");
        assert!(!plist_path.exists());
        // Removing a second time is idempotent.
        remove_launch_agent_plist(&plist_path).expect("idempotent remove");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
