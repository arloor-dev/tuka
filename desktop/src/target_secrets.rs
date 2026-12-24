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
    use security_framework::base::Error;
    use security_framework::passwords::*;
    use std::ffi::{CStr, CString, c_char, c_void};

    unsafe extern "C" {
        fn tuka_credential(
            op: *const c_char,
            service: *const c_char,
            account: *const c_char,
            value: *const u8,
            length: usize,
            out: *mut *mut c_void,
            out_length: *mut usize,
        ) -> i32;
    }

    // Unbundled cargo builds have no embedded XPC service. Never fall back
    // on a failed XPC request in the signed app (including a missing helper).
    fn bundled() -> Result<bool> {
        Ok(std::env::current_exe()?
            .parent()
            .is_some_and(|p| p.ends_with("Contents/MacOS")))
    }

    fn request(op: &CStr, id: &str, value: &[u8]) -> Result<Vec<u8>> {
        request_for(&service(), op, id, value)
    }

    fn request_for(service: &str, op: &CStr, id: &str, value: &[u8]) -> Result<Vec<u8>> {
        let service = CString::new(service)?;
        let account = CString::new(id)?;
        let mut data = std::ptr::null_mut();
        let mut len = 0;
        // SAFETY: client.m consumes the input synchronously. Only a successful
        // read returns a non-null malloc buffer, owned by this caller.
        let status = unsafe {
            tuka_credential(
                op.as_ptr(),
                service.as_ptr(),
                account.as_ptr(),
                value.as_ptr(),
                value.len(),
                &mut data,
                &mut len,
            )
        };
        if status != 0 {
            return Err(Error::from_code(status).into());
        }
        if data.is_null() {
            return Ok(Vec::new());
        }
        unsafe {
            let buf = std::slice::from_raw_parts_mut(data.cast::<u8>(), len);
            let bytes = buf.to_vec();
            zeroize::Zeroize::zeroize(buf);
            libc::free(data);
            Ok(bytes)
        }
    }

    const DATABASE: &str = "Tuka.database";

    pub fn database_load(id: &str, interactive: bool) -> Result<Vec<u8>> {
        if bundled()? {
            request_for(
                DATABASE,
                if interactive { c"load" } else { c"probe" },
                id,
                &[],
            )
        } else {
            Ok(get_generic_password(DATABASE, id)?)
        }
    }
    pub fn database_store(id: &str, value: &[u8]) -> Result<()> {
        if bundled()? {
            return request_for(DATABASE, c"store", id, value).map(drop);
        }
        Ok(set_generic_password(DATABASE, id, value)?)
    }

    pub fn load_for_probe(id: &str) -> Result<String> {
        if !bundled()? {
            return load(id);
        }
        String::from_utf8(request(c"probe", id, &[])?).map_err(|_| anyhow::anyhow!("凭据格式无效"))
    }

    pub fn load(id: &str) -> Result<String> {
        let bytes = if bundled()? {
            request(c"load", id, &[])?
        } else {
            get_generic_password(&service(), id)?
        };
        String::from_utf8(bytes).map_err(|_| anyhow::anyhow!("凭据格式无效"))
    }
    pub fn store(id: &str, value: &str) -> Result<()> {
        if bundled()? {
            return request(c"store", id, value.as_bytes()).map(drop);
        }
        Ok(set_generic_password(&service(), id, value.as_bytes())?)
    }
    pub fn remove(id: &str) -> Result<()> {
        if bundled()? {
            return request(c"remove", id, &[]).map(drop);
        }
        match delete_generic_password(&service(), id) {
            Ok(()) => Ok(()),
            Err(e) if e.code() == -25300 => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    #[test]
    #[ignore = "use scripts/test-credential-helper.sh with a temporary signed app"]
    fn signed_xpc_round_trip() -> Result<()> {
        use anyhow::Context;
        assert!(bundled()?);
        assert!(crate::instance::resolve_data_dir().ends_with("synthetic-instance"));
        let id = format!("{}-{}", "0".repeat(32), "1".repeat(64));
        let test_db = std::env::var("TUKA_CREDENTIAL_TEST_DB_ID")?;
        let status = |err: anyhow::Error| err.downcast::<Error>().unwrap().code();
        match std::env::var("TUKA_CREDENTIAL_TEST")?.as_str() {
            "create" => {
                assert_eq!(status(load_for_probe(&id).err().unwrap()), -25300);
                assert_eq!(status(load_for_probe("invalid").err().unwrap()), -50);
                // A legacy record belongs to the main binary. The new helper
                // must not trigger an authorization dialog while probing it.
                set_generic_password(&service(), &id, b"fixture").context("legacy add")?;
                let probe = load_for_probe(&id);
                delete_generic_password(&service(), &id).context("legacy delete")?;
                assert!(matches!(status(probe.err().unwrap()), -25308 | -25293));
                store(&id, "first").context("XPC store")?;
                let db_id = test_db.as_str();
                assert!(database_store(db_id, b"short").is_err());
                database_store(db_id, &[7; 32])?;
            }
            "upgrade" => {
                let result = (|| -> Result<()> {
                    assert!(load_for_probe(&id)? == "first");
                    assert!(database_load(&test_db, false)? == [7; 32]);
                    request_for(DATABASE, c"remove", &test_db, &[])?;
                    store(&id, "second")?;
                    assert!(load(&id)? == "second");
                    Ok(())
                })();
                remove(&id)?;
                remove(&id)?;
                result?;
                assert_eq!(status(load_for_probe(&id).err().unwrap()), -25300);
            }
            "denied" | "wrong-service" | "missing" => {
                assert_eq!(status(load_for_probe(&id).err().unwrap()), -25291)
            }
            _ => panic!("unknown fixture"),
        }
        Ok(())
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

#[cfg(not(target_os = "macos"))]
pub use os::load as load_for_probe;

pub fn load_message(_error: &anyhow::Error, missing: &'static str) -> &'static str {
    #[cfg(target_os = "macos")]
    if let Some(error) = _error.downcast_ref::<security_framework::base::Error>() {
        return match error.code() {
            -25300 => missing,
            -25308 | -25293 | -128 => "钥匙串尚未授权，请点击连接并允许 Tuka 凭据助手访问",
            -25291 => "凭据助手或钥匙串不可用，请检查应用安装和签名",
            _ => "无法读取实例凭据，请检查钥匙串访问权限",
        };
    }
    missing
}
