use super::*;
use cap_std::fs::{Dir, OpenOptions};
use rusqlite::Connection;
use std::{
    io::{Read, Write},
    path::Path,
    sync::Mutex,
};
use uuid::Uuid;
pub mod cache;

pub(crate) struct Disk {
    root: Dir,
    cache: Mutex<()>,
}
impl Disk {
    pub(crate) fn open(profile: &Path, conn: &Connection) -> Result<Self> {
        let base = Dir::open_ambient_dir(profile, cap_std::ambient_authority())
            .map_err(|_| Error::Storage)?;
        if let Ok(meta) = base.symlink_metadata("media")
            && !meta.is_dir()
        {
            return Err(Error::Denied);
        }
        if !base.exists("media") {
            let mut builder = cap_std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use cap_std::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            base.create_dir_with("media", &builder)
                .map_err(|_| Error::Storage)?;
        }
        let root = base.open_dir("media").map_err(|_| Error::Storage)?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS tuka_media_objects(
            sha256 TEXT PRIMARY KEY,mime_type TEXT NOT NULL,size_bytes INTEGER NOT NULL,
            width INTEGER NOT NULL DEFAULT 0,height INTEGER NOT NULL DEFAULT 0,
            original_name TEXT NOT NULL DEFAULT '',created_at TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS tuka_remote_image_cache (
            url_hash TEXT PRIMARY KEY,url TEXT NOT NULL,mime_type TEXT NOT NULL,size_bytes INTEGER NOT NULL,
            width INTEGER NOT NULL DEFAULT 0,height INTEGER NOT NULL DEFAULT 0,
            content_sha256 TEXT NOT NULL DEFAULT '',fetched_at TEXT NOT NULL,last_accessed_at TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS idx_tuka_remote_image_cache_lru ON tuka_remote_image_cache(last_accessed_at);").map_err(database)?;
        Ok(Self {
            root,
            cache: Mutex::new(()),
        })
    }
    fn read(&self, path: &str, max: usize) -> Result<Vec<u8>> {
        let m = self
            .root
            .symlink_metadata(path)
            .map_err(|_| Error::Storage)?;
        if !m.is_file() || m.len() == 0 || m.len() > max as u64 {
            return Err(Error::Storage);
        }
        let mut data = Vec::with_capacity(m.len() as usize);
        self.root
            .open(path)
            .map_err(|_| Error::Storage)?
            .take(max as u64 + 1)
            .read_to_end(&mut data)
            .map_err(|_| Error::Storage)?;
        if data.len() != m.len() as usize {
            return Err(Error::Storage);
        }
        Ok(data)
    }
    fn put(&self, path: &str, bytes: &[u8]) -> Result<()> {
        let (dir, name) = path.rsplit_once('/').ok_or(Error::Input)?;
        self.root.create_dir_all(dir).map_err(|_| Error::Storage)?;
        let dir = self.root.open_dir(dir).map_err(|_| Error::Storage)?;
        let tmp = format!(".media-{}", Uuid::new_v4());
        let mut opts = OpenOptions::new();
        opts.create_new(true).write(true);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = dir.open_with(&tmp, &opts).map_err(|_| Error::Storage)?;
        let result = file.write_all(bytes).and_then(|_| file.sync_all());
        drop(file);
        if result.and_then(|_| dir.rename(&tmp, &dir, name)).is_err() {
            let _ = dir.remove_file(&tmp);
            return Err(Error::Storage);
        }
        Ok(())
    }
    pub(super) fn store(&self, store: &Store, mut info: Object, bytes: &[u8]) -> Result<Object> {
        let path = format!("blobs/{}/{}", &info.id[..2], info.id);
        if self.root.exists(&path) {
            self.blob(&info)?;
        } else {
            self.put(&path, bytes)?;
        }
        store.write(|tx|{
            tx.execute("INSERT OR IGNORE INTO tuka_media_objects(sha256,mime_type,size_bytes,width,height,original_name,created_at) VALUES(?,?,?,?,?,?,?)",
             params![info.id,info.mime,info.size,info.width,info.height,info.name,info.created_at]).map_err(database)?;
            Ok(())
        })?;
        let mut stored = self.stat(store, &info.id)?.ok_or(Error::Storage)?;
        if !info.name.is_empty() {
            stored.name = std::mem::take(&mut info.name);
        }
        Ok(stored)
    }
    pub(super) fn stat(&self, store: &Store, id: &str) -> Result<Option<Object>> {
        let conn = store.conn.lock().map_err(|_| Error::Storage)?;
        let obj=conn.query_row("SELECT mime_type,size_bytes,width,height,original_name,created_at FROM tuka_media_objects WHERE sha256=?",[id],|r|Ok(Object{
            id:id.into(),uri:format!("tuka-media://{id}"),url:format!("/api/chat/media/{id}"),mime:r.get(0)?,size:r.get(1)?,width:r.get(2)?,height:r.get(3)?,name:r.get(4)?,created_at:r.get(5)?
        })).optional().map_err(database)?;
        drop(conn);
        if obj.as_ref().is_some_and(|o| !(1..=MAX).contains(&o.size)) {
            return Err(Error::Storage);
        }
        // A queued attachment may outlive its file. Detect that before
        // committing a user message that cannot be supplied to the model.
        if let Some(info) = &obj {
            let path = format!("blobs/{}/{}", &id[..2], id);
            match self.root.symlink_metadata(path) {
                Ok(meta) if meta.is_file() && meta.len() == info.size as u64 => (),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    return Err(Error::MediaMissing);
                }
                _ => return Err(Error::Storage),
            }
        }
        Ok(obj)
    }
    pub(super) fn blob(&self, info: &Object) -> Result<Vec<u8>> {
        let data = self.read(&format!("blobs/{}/{}", &info.id[..2], info.id), info.size)?;
        if data.len() != info.size || format!("{:x}", Sha256::digest(&data)) != info.id {
            return Err(Error::Storage);
        }
        Ok(data)
    }
}
// The existing Desktop store indexes original files only. Derived images
// are replaceable and use the v2 long-edge cache layout shared by both hosts.
fn thumbnail_path(id: &str, bucket: u32, mime: &str) -> Result<String> {
    if reference(id) != Some(id) || !matches!(bucket, 320 | 640 | 1024) {
        return Err(Error::Input);
    }
    let ext = match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => return Err(Error::Input),
    };
    Ok(format!("thumbs/{}/{id}_v2_w{bucket}.{ext}", &id[..2]))
}

impl Store {
    pub fn cached_thumbnail(&self, info: &Object, bucket: u32) -> Option<Vec<u8>> {
        let disk = self.files.as_ref()?;
        let formats: &[&str] = match info.mime.as_str() {
            "image/png" => &["image/png"],
            "image/jpeg" => &["image/jpeg"],
            "image/webp" => &["image/png", "image/jpeg"],
            _ => return None,
        };
        formats.iter().find_map(|format| {
            disk.read(&thumbnail_path(&info.id, bucket, format).ok()?, MAX)
                .ok()
        })
    }
    pub fn save_thumbnail(&self, id: &str, bucket: u32, mime: &str, data: &[u8]) -> Result<()> {
        if let Some(disk) = &self.files {
            disk.put(&thumbnail_path(id, bucket, mime)?, data)?;
        }
        Ok(())
    }
    /// Never open a path from an event. Only a validated content ID from
    /// the media index can name a blob, including during legacy replay.
    pub fn media_header(&self, id: &str) -> Result<Vec<u8>> {
        if reference(id) != Some(id) {
            return Err(Error::Input);
        }
        let disk = self.files.as_ref().ok_or(Error::Unsupported)?;
        let path = format!("blobs/{}/{id}", &id[..2]);
        let metadata = disk
            .root
            .symlink_metadata(&path)
            .map_err(|_| Error::Storage)?;
        if !metadata.is_file() {
            return Err(Error::Storage);
        }
        let mut data = Vec::new();
        disk.root
            .open(&path)
            .map_err(|_| Error::Storage)?
            .take(1 << 20)
            .read_to_end(&mut data)
            .map_err(|_| Error::Storage)?;
        Ok(data)
    }
    pub fn save_media_dimensions(&self, id: &str, w: u32, h: u32) -> Result<()> {
        if self.files.is_none() || w == 0 || h == 0 {
            return Ok(());
        }
        let conn = self.conn.lock().map_err(|_| Error::Storage)?;
        conn.execute("UPDATE tuka_media_objects SET width=?,height=? WHERE sha256=? AND (width=0 OR height=0 OR mime_type='image/jpeg')",params![w,h,id]).map_err(database)?;
        Ok(())
    }
}
