//! Local sidecar key custody. No HTTP endpoint or connection profile sees a key.
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Stdio},
};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Metadata {
    format: String,
    #[serde(default)]
    database_id: String,
}

pub struct Key {
    id: String,
    bytes: Zeroizing<Vec<u8>>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Action {
    Encrypt,
    Decrypt,
    Export,
}

fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|v| v.is_ascii_hexdigit() && !v.is_ascii_uppercase())
}

fn metadata(dir: &Path) -> Result<Option<Metadata>> {
    let path = dir.join("sessions/encryption.json");
    match fs::read(path) {
        Ok(b) => {
            let m: Metadata = serde_json::from_slice(&b).context("数据库加密信息损坏")?;
            ensure!(
                m.format == "plain" || (m.format == "sqlcipher4" && valid_id(&m.database_id)),
                "无法识别数据库加密信息"
            );
            Ok(Some(m))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(target_os = "macos")]
mod vault {
    use super::*;
    pub const PROVIDER: &str = "macos-keychain";
    pub fn load(_: &Path, id: &str, interactive: bool) -> Result<Vec<u8>> {
        crate::target_secrets::database_load(id, interactive)
    }
    pub fn save(_: &Path, id: &str, key: &[u8]) -> Result<()> {
        crate::target_secrets::database_store(id, key)
    }
}

#[cfg(windows)]
mod vault {
    use super::*;
    use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
    pub const PROVIDER: &str = "windows-dpapi";
    pub(super) fn protect(input: &[u8], id: &str, encrypt: bool) -> Result<Vec<u8>> {
        let data = CRYPT_INTEGER_BLOB {
            cbData: input.len().try_into()?,
            pbData: input.as_ptr().cast_mut(),
        };
        let entropy = CRYPT_INTEGER_BLOB {
            cbData: id.len() as u32,
            pbData: id.as_ptr().cast_mut(),
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        // DPAPI allocates the return blob. The account scope is intentional.
        unsafe {
            let ok = if encrypt {
                CryptProtectData(
                    &data,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &data,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
            let result = bytes.to_vec();
            zeroize::Zeroize::zeroize(bytes);
            LocalFree(out.pbData.cast());
            Ok(result)
        }
    }
    pub fn load(dir: &Path, id: &str, _: bool) -> Result<Vec<u8>> {
        protect(
            &fs::read(dir.join("sessions").join(format!("key-{id}.dpapi")))?,
            id,
            false,
        )
    }
    pub fn save(dir: &Path, id: &str, key: &[u8]) -> Result<()> {
        let file = dir.join("sessions").join(format!("key-{id}.dpapi"));
        let tmp = file.with_extension(format!("{}.tmp", rand::random::<u64>()));
        write_private(&tmp, &protect(key, id, true)?)?;
        fs::rename(tmp, file)?;
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod vault {
    use super::*;
    pub const PROVIDER: &str = "external";
    pub fn load(_: &Path, _: &str, _: bool) -> Result<Vec<u8>> {
        anyhow::bail!("当前平台请使用独立 tukad")
    }
    pub fn save(_: &Path, _: &str, _: &[u8]) -> Result<()> {
        anyhow::bail!("当前平台请使用独立 tukad")
    }
}

#[cfg(windows)]
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::windows::{ffi::OsStrExt, io::FromRawHandle};
    use windows_sys::Win32::{
        Foundation::*,
        Security::{Authorization::*, SECURITY_ATTRIBUTES},
        Storage::FileSystem::*,
    };
    let name: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let sddl: Vec<_> = "D:P(A;;FA;;;OW)\0".encode_utf16().collect();
    let mut sd = std::ptr::null_mut();
    // Protect the file from its first byte. OW grants rights only to its owner.
    unsafe {
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        ) == 0
        {
            return Err(std::io::Error::last_os_error());
        }
        let attr = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        let h = CreateFileW(
            name.as_ptr(),
            GENERIC_WRITE,
            0,
            &attr,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        let result = if h == INVALID_HANDLE_VALUE {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(fs::File::from_raw_handle(h))
        };
        LocalFree(sd);
        result
    }
}

#[cfg(unix)]
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = create_private(path).context("请选择新的文件名，不能覆盖已有文件")?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

impl Key {
    fn load(dir: &Path, id: String, interactive: bool) -> Result<Self> {
        let bytes = Zeroizing::new(
            vault::load(dir, &id, interactive)
                .context("无法获取数据库密钥，请解锁系统凭据或导入恢复密钥")?,
        );
        ensure!(bytes.len() == 32, "数据库密钥长度错误");
        Ok(Self { id, bytes })
    }
    fn save(&self, dir: &Path) -> Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(dir.join("sessions"))?;
        vault::save(dir, &self.id, &self.bytes)?;
        let stored = Self::load(dir, self.id.clone(), true)?;
        ensure!(stored.bytes == self.bytes, "系统凭据回读校验失败");
        Ok(())
    }
    fn new(dir: &Path) -> Result<Self> {
        let key = Self {
            id: format!("{:032x}", rand::random::<u128>()),
            bytes: Zeroizing::new(rand::random::<[u8; 32]>().to_vec()),
        };
        key.save(dir)?;
        Ok(key)
    }
    fn recovery(&self) -> Zeroizing<String> {
        let data = Zeroizing::new(format!(
            "TUKA-DB-1.{}.{}",
            self.id,
            Zeroizing::new(STANDARD.encode(&self.bytes)).as_str()
        ));
        let sum = Sha256::digest(data.as_bytes());
        Zeroizing::new(format!("{}.{:x}\n", data.as_str(), sum))
    }
    fn parse(text: &str, id: &str) -> Result<Self> {
        let mut fields = text.trim_end().split('.');
        ensure!(
            fields.next() == Some("TUKA-DB-1") && fields.next() == Some(id) && valid_id(id),
            "恢复密钥与当前数据库不匹配"
        );
        let bytes = Zeroizing::new(
            STANDARD
                .decode(fields.next().unwrap_or_default())
                .context("恢复密钥格式错误")?,
        );
        let key = Self {
            id: id.to_owned(),
            bytes,
        };
        ensure!(
            key.bytes.len() == 32 && text.trim_end() == key.recovery().trim_end(),
            "恢复密钥校验失败"
        );
        Ok(key)
    }
}

pub fn send(mut pipe: impl Write, key: Option<&Key>) -> Result<()> {
    if let Some(key) = key {
        let bytes = Zeroizing::new(STANDARD.encode(&key.bytes));
        writeln!(
            pipe,
            r#"{{"version":1,"mode":"encrypted","databaseId":"{}","keyProvider":"{}","key":"{}"}}"#,
            key.id,
            vault::PROVIDER,
            bytes.as_str()
        )?;
    } else {
        writeln!(pipe, r#"{{"version":1,"mode":"plain"}}"#)?;
    }
    pipe.flush()?;
    Ok(())
}

fn command(bin: &Path, dir: &Path, op: &str, key: Option<&Key>) -> Result<()> {
    let mut cmd = Command::new(bin);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .args(["db", op, "--json", "--db-key-stdin", "--data-dir"])
        .arg(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(k) = key {
        send(child.stdin.take().unwrap(), Some(k))?;
    }
    let result = child.wait_with_output()?;
    ensure!(
        result.status.success(),
        "数据库操作失败，{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

pub fn startup(bin: &Path, dir: &Path, interactive: bool) -> Result<Option<Key>> {
    if dir.join("sessions/migration.json").try_exists()? {
        command(bin, dir, "recover", None)?;
    }
    match metadata(dir)? {
        Some(m) if m.format == "sqlcipher4" => Key::load(dir, m.database_id, interactive).map(Some),
        None if !dir.join("sessions/tuka.db").try_exists()?
            && cfg!(any(windows, target_os = "macos")) =>
        {
            Key::new(dir).map(Some)
        }
        _ => Ok(None),
    }
}

pub fn restore(bin: &Path, dir: &Path) -> Result<bool> {
    let Some(m) = metadata(dir)? else {
        return Ok(false);
    };
    if m.format != "sqlcipher4" {
        return Ok(false);
    }
    let Some(path) = rfd::FileDialog::new()
        .set_title("选择 Tuka 数据库恢复密钥")
        .pick_file()
    else {
        return Ok(false);
    };
    ensure!(fs::metadata(&path)?.len() <= 1024, "恢复密钥文件过大");
    let text = Zeroizing::new(fs::read_to_string(path)?);
    let key = Key::parse(&text, &m.database_id)?;
    command(bin, dir, "verify", Some(&key))?;
    key.save(dir)?;
    Ok(true)
}

fn export(dir: &Path, key: &Key) -> Result<bool> {
    let Some(path) = rfd::FileDialog::new()
        .set_title("单独保存恢复密钥，持有此文件即可解密数据库")
        .set_file_name(format!("tuka-{}.key", key.id))
        .save_file()
    else {
        return Ok(false);
    };
    let parent = path.parent().context("无效导出目录")?.canonicalize()?;
    ensure!(
        !parent.starts_with(dir.canonicalize()?),
        "请将恢复密钥保存在 Tuka 数据目录以外"
    );
    write_private(&path, key.recovery().as_bytes())?;
    Ok(true)
}

pub fn maintain(bin: &Path, dir: &Path, action: Action) -> Result<&'static str> {
    let key = match action {
        Action::Encrypt => {
            ensure!(
                !metadata(dir)?.is_some_and(|m| m.format == "sqlcipher4"),
                "数据库已加密"
            );
            Key::new(dir)?
        }
        _ => startup(bin, dir, true)?.context("找不到数据库密钥")?,
    };
    match action {
        Action::Export => Ok(if export(dir, &key)? {
            "恢复密钥已导出，请与数据库分开保管"
        } else {
            "已取消导出"
        }),
        Action::Encrypt => {
            command(bin, dir, "encrypt", Some(&key))?;
            Ok("已启用数据库加密，请单独导出恢复密钥")
        }
        Action::Decrypt => {
            command(bin, dir, "decrypt", Some(&key))?;
            Ok("已关闭加密，数据库可直接读取")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_and_wrong_database() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("tuka-key-{}", rand::random::<u64>()));
        let key = Key::new(&dir)?;
        let file = dir.join("sessions").join(format!("key-{}.dpapi", key.id));
        let sealed = fs::read(&file)?;
        assert!(!sealed.windows(32).any(|v| v == key.bytes.as_slice()));
        assert!(vault::protect(&sealed, &"b".repeat(32), false).is_err());
        // A failed competing startup must leave the original key usable.
        let other = Key::new(&dir)?;
        assert_ne!(other.id, key.id);
        assert!(Key::load(&dir, key.id.clone(), false)?.bytes == key.bytes);
        key.save(&dir)?;
        let restored = Key::load(&dir, key.id.clone(), false)?;
        assert!(restored.bytes == key.bytes);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
    #[test]
    fn recovery_binds_key_and_id() {
        let k = Key {
            id: "a".repeat(32),
            bytes: Zeroizing::new(vec![9; 32]),
        };
        let mut data = k.recovery();
        assert!(Key::parse(&data, &k.id).unwrap().bytes == k.bytes);
        assert!(Key::parse(&data, &"b".repeat(32)).is_err());
        data.replace_range(43..44, "Z");
        assert!(Key::parse(&data, &k.id).is_err());
    }
}

pub fn encrypted(dir: &Path) -> bool {
    metadata(dir)
        .ok()
        .flatten()
        .is_some_and(|m| m.format == "sqlcipher4")
}

#[derive(Debug)]
pub struct Locked;
impl std::fmt::Display for Locked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("本地数据库未解锁")
    }
}
impl std::error::Error for Locked {}

pub fn prompt_recovery(bin: &Path, dir: &Path) -> Result<bool> {
    use rfd::{MessageButtons, MessageDialog, MessageDialogResult};
    let choice = MessageDialog::new()
        .set_title("Tuka 数据库未解锁")
        .set_description("请先解锁系统凭据。选择“是”重新授权并重试，选择“否”导入恢复密钥。取消会保留原始数据库。")
        .set_buttons(MessageButtons::YesNoCancel)
        .show();
    match choice {
        MessageDialogResult::Yes => Ok(true),
        MessageDialogResult::No => restore(bin, dir),
        _ => Ok(false),
    }
}

pub fn migration_status(dir: &Path) -> Option<&'static str> {
    let data = fs::read(dir.join("sessions/migration.json")).ok()?;
    let obj: serde_json::Value = serde_json::from_slice(&data).ok()?;
    match obj.get("phase")?.as_str()? {
        "preparing" => Some("正在准备密钥和数据库…"),
        "exporting" => Some("正在转换数据库…"),
        "checking" | "verified" => Some("正在校验数据和索引…"),
        "switching" | "validating" | "committed" => Some("正在切换数据库并验证新连接…"),
        _ => None,
    }
}
