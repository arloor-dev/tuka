//! Credentials are never serialized with profiles or passed as process arguments.
use anyhow::Result;
fn service() -> String {
    use sha2::{Digest, Sha256};
    format!(
        "Tuka.instances.{:x}",
        Sha256::digest(
            crate::instance::resolve_data_dir()
                .as_os_str()
                .as_encoded_bytes()
        )
    )
}
#[cfg(target_os = "macos")]
mod os {
    use super::*;
    use security_framework::passwords::*;
    pub fn load(id: &str) -> Result<String> {
        Ok(String::from_utf8(get_generic_password(&service(), id)?)
            .map_err(|_| anyhow::anyhow!("凭据格式无效"))?)
    }
    pub fn store(id: &str, value: &str) -> Result<()> {
        Ok(set_generic_password(&service(), id, value.as_bytes())?)
    }
    pub fn remove(id: &str) -> Result<()> {
        match delete_generic_password(&service(), id) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == -25300 => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
}
#[cfg(windows)]
mod os {
    use super::*;
    use windows_sys::Win32::Security::Credentials::*;
    fn key(id: &str) -> Vec<u16> {
        format!("{}:{id}\0", service()).encode_utf16().collect()
    }
    pub fn load(id: &str) -> Result<String> {
        unsafe {
            let mut entry = std::ptr::null_mut();
            if CredReadW(key(id).as_ptr(), CRED_TYPE_GENERIC, 0, &mut entry) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let bytes = if (*entry).CredentialBlobSize == 0 {
                vec![]
            } else {
                std::slice::from_raw_parts(
                    (*entry).CredentialBlob,
                    (*entry).CredentialBlobSize as usize,
                )
                .to_vec()
            };
            CredFree(entry.cast());
            String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("凭据格式无效"))
        }
    }
    pub fn store(id: &str, value: &str) -> Result<()> {
        unsafe {
            let mut target = key(id);
            let mut cred: CREDENTIALW = std::mem::zeroed();
            cred.Type = CRED_TYPE_GENERIC;
            cred.TargetName = target.as_mut_ptr();
            cred.CredentialBlob = value.as_ptr().cast_mut();
            cred.CredentialBlobSize = value.len() as u32;
            cred.Persist = CRED_PERSIST_LOCAL_MACHINE;
            if CredWriteW(&cred, 0) == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(())
        }
    }
    pub fn remove(id: &str) -> Result<()> {
        if unsafe { CredDeleteW(key(id).as_ptr(), CRED_TYPE_GENERIC, 0) } == 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() != Some(1168) {
                return Err(e.into());
            }
        }
        Ok(())
    }
}
#[cfg(not(any(windows, target_os = "macos")))]
mod os {
    use super::*;
    pub fn load(_: &str) -> Result<String> {
        anyhow::bail!("请重新输入凭据")
    }
    pub fn store(_: &str, _: &str) -> Result<()> {
        anyhow::bail!("系统凭据库不可用")
    }
    pub fn remove(_: &str) -> Result<()> {
        Ok(())
    }
}
pub use os::*;
