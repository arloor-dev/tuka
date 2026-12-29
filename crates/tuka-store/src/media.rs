//! Content-addressed durable user uploads. The queue and event journal hold
//! only references. Desktop uses the existing media directory and SQL index.
//! The isolated CLI stores both parts inside its own database.
mod disk;
use super::{Store, database};
pub(crate) use disk::Disk;
pub use disk::cache::RemoteImage;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tuka_runtime::{Error, Result};

pub const MAX: usize = 50 << 20;
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(rename_all = "camelCase")]
pub struct Object {
    pub id: String,
    pub uri: String,
    pub url: String,
    #[serde(rename = "mimeType")]
    pub mime: String,
    pub size: usize,
    pub width: u32,
    pub height: u32,
    pub name: String,
    pub created_at: String,
}
pub fn reference(raw: &str) -> Option<&str> {
    let id = raw
        .strip_prefix("tuka-media://")
        .or_else(|| raw.strip_prefix("/api/chat/media/"))
        .unwrap_or(raw);
    (id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')))
    .then_some(id)
}
impl Store {
    pub fn save_media(
        &self,
        app: &str,
        user: &str,
        mut info: Object,
        bytes: &[u8],
    ) -> Result<Object> {
        if app.is_empty()
            || user.is_empty()
            || info.mime.is_empty()
            || info.name.len() > 200
            || !(1..=MAX).contains(&bytes.len())
        {
            return Err(Error::Input);
        }
        info.size = bytes.len();
        info.id = format!("{:x}", Sha256::digest(bytes));
        info.uri = format!("tuka-media://{}", info.id);
        info.url = format!("/api/chat/media/{}", info.id);
        if let Some(disk) = &self.files
            && !user.starts_with("feishu:")
        {
            if app != "tuka" || user != "local" {
                return Err(Error::Denied);
            }
            return disk.store(self, info, bytes);
        }
        let meta = serde_json::to_vec(&info).map_err(|_| Error::Storage)?;
        self.write(|tx|{
            let count=tx.execute("INSERT INTO media(app,user,id,metadata,content) VALUES(?,?,?,?,?) ON CONFLICT DO NOTHING",
                params![app,user,info.id,meta,bytes]).map_err(database)?;
            if count==0{
                let old:Vec<u8>=tx.query_row("SELECT metadata FROM media WHERE app=? AND user=? AND id=?",params![app,user,info.id],|row|row.get(0)).map_err(database)?;
                let old:Object=serde_json::from_slice(&old).map_err(|_|Error::Storage)?;
                if old.mime!=info.mime || old.size!=info.size {return Err(Error::Conflict)}
                info.created_at=old.created_at;
            }
            Ok(info)
        })
    }
    pub fn media_info(&self, app: &str, user: &str, id: &str) -> Result<Object> {
        if reference(id) != Some(id) {
            return Err(Error::Input);
        }
        if let Some(disk) = &self.files
            && !user.starts_with("feishu:")
        {
            if app != "tuka" || user != "local" {
                return Err(Error::Denied);
            }
            if let Some(metadata) = disk.stat(self, id)? {
                return Ok(metadata);
            }
        }
        let conn = self.conn.lock().map_err(|_| Error::Storage)?;
        let raw: Vec<u8> = conn
            .query_row(
                "SELECT metadata FROM media WHERE app=? AND user=? AND id=?",
                params![app, user, id],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?
            .ok_or(Error::MediaMissing)?;
        let obj: Object = serde_json::from_slice(&raw).map_err(|_| Error::Storage)?;
        if obj.id != id || !(1..=MAX).contains(&obj.size) || reference(&obj.uri) != Some(id) {
            return Err(Error::Storage);
        }
        Ok(obj)
    }
    pub fn media_bytes(&self, app: &str, user: &str, info: &Object) -> Result<Vec<u8>> {
        if reference(&info.id) != Some(info.id.as_str()) || !(1..=MAX).contains(&info.size) {
            return Err(Error::Input);
        }
        if let Some(disk) = &self.files
            && !user.starts_with("feishu:")
        {
            if app != "tuka" || user != "local" {
                return Err(Error::Denied);
            }
            if disk.stat(self, &info.id)?.is_some() {
                return disk.blob(info);
            }
        }
        let data: Vec<u8> = self
            .conn
            .lock()
            .map_err(|_| Error::Storage)?
            .query_row(
                "SELECT content FROM media WHERE app=? AND user=? AND id=? AND length(content)=?",
                params![app, user, info.id, info.size],
                |r| r.get(0),
            )
            .map_err(database)?;
        if format!("{:x}", Sha256::digest(&data)) != info.id {
            return Err(Error::Storage);
        }
        Ok(data)
    }
}
