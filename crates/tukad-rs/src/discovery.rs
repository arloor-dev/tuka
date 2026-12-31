use super::*;
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Discovery {
    pub url: String,
    pub token: String,
    pub pid: u32,
    #[serde(default)]
    pub mode: String,
    #[serde(default, rename = "instanceId")]
    pub instance_id: String,
    #[serde(default, rename = "bootId")]
    pub boot_id: String,
}
#[cfg(unix)]
pub fn check_control_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(dir).map_err(|_| Error::Config)?;
    if !meta.is_dir() || meta.uid() != nix::unistd::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        Err(Error::Denied)
    } else {
        Ok(())
    }
}
pub struct Endpoint {
    path: PathBuf,
    contents: Zeroizing<Vec<u8>>,
}
impl Endpoint {
    pub fn publish(
        dir: &Path,
        addr: SocketAddr,
        token: &str,
        host: &Host,
        control: bool,
    ) -> Result<Self> {
        #[cfg(unix)]
        if control {
            check_control_dir(dir)?;
        }
        let path = dir.join(if control {
            "relay-endpoint.json"
        } else {
            "computer-endpoint.json"
        });
        let mut file = tempfile::Builder::new()
            .prefix(".computer-endpoint-")
            .tempfile_in(dir)
            .map_err(|_| Error::Storage)?;
        #[cfg(windows)]
        if control {
            control_acl(file.path(), true)?;
        }
        let data = Discovery {
            url: format!("http://{addr}"),
            token: token.into(),
            pid: std::process::id(),
            mode: if host.headless() {
                "headless"
            } else {
                "desktop"
            }
            .into(),
            boot_id: host.boot_id().into(),
            instance_id: host.instance_id().into(),
        };
        let contents = Zeroizing::new(serde_json::to_vec(&data).map_err(|_| Error::Storage)?);
        file.write_all(&contents)
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        file.persist(&path).map_err(|_| Error::Storage)?;
        Ok(Self { path, contents })
    }
}
impl Drop for Endpoint {
    fn drop(&mut self) {
        if fs::symlink_metadata(&self.path)
            .is_ok_and(|info| info.is_file() && info.len() == self.contents.len() as u64)
            && fs::read(&self.path).is_ok_and(|bytes| Zeroizing::new(bytes) == self.contents)
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Rust's `Permissions` exposes only the readonly bit on Windows. Give the
/// temporary control file a private DACL *before* writing the bearer, and
/// require an owner-only (plus SYSTEM/Administrators) DACL when discovering it.
/// The path is data in the environment, never interpolated into shell code.
#[cfg(windows)]
pub fn control_acl(path: &Path, create: bool) -> Result<()> {
    use std::{
        os::windows::process::CommandExt,
        process::{Command, Stdio},
    };
    let shell = PathBuf::from(std::env::var_os("SystemRoot").ok_or(Error::Config)?)
        .join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let script = r#"
$ErrorActionPreference = 'Stop'
$p = $env:TUKA_CONTROL_ACL_FILE
$sid = [System.Security.Principal.SecurityIdentifier]
$me = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
if ($env:TUKA_CONTROL_ACL_CREATE -eq '1') {
    $acl = New-Object System.Security.AccessControl.FileSecurity
    $acl.SetOwner($me)
    $acl.SetAccessRuleProtection($true, $false)
    $acl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($me, 'FullControl', 'Allow'))
    Set-Acl -LiteralPath $p -AclObject $acl
}
$a = Get-Acl -LiteralPath $p
if ($a.GetOwner($sid) -ne $me) { exit 1 }
$rules = $a.GetAccessRules($true, $true, $sid)
if (!$rules.Count) { exit 1 }
foreach ($r in $rules) {
    if ($r.AccessControlType -eq 'Allow' -and $r.IdentityReference.Value -notin @($me.Value,'S-1-5-18','S-1-5-32-544')) { exit 1 }
}
"#;
    let ok = Command::new(shell)
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            script,
        ])
        .env("TUKA_CONTROL_ACL_FILE", path)
        .env("TUKA_CONTROL_ACL_CREATE", if create { "1" } else { "0" })
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(0x08000000)
        .status();
    if ok.is_ok_and(|s| s.success()) {
        Ok(())
    } else {
        Err(Error::Denied)
    }
}
