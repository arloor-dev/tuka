use super::*;
use chrono::{DateTime, Duration, SecondsFormat, Utc};

pub struct RemoteImage {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub sha: String,
    pub stale: bool,
    pub bucket: u32,
}
const WIDTHS: [u32; 3] = [320, 640, 1024];
const LIMIT: usize = 10 << 20;
fn path(hash: &str, bucket: u32) -> String {
    if bucket == 0 {
        format!("remote-cache/{}/{hash}", &hash[..2])
    } else {
        format!("remote-cache/thumbs/{}/{}_w{bucket}", &hash[..2], hash)
    }
}
fn older(ts: &str, age: Duration) -> bool {
    DateTime::parse_from_rfc3339(ts).map_or(true, |t| Utc::now() - t.to_utc() >= age)
}
fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}
fn hash(raw: &str) -> String {
    format!("{:x}", Sha256::digest(raw.as_bytes()))
}
impl Store {
    pub fn cached_image(&self, url: &str, bucket: u32) -> Result<Option<RemoteImage>> {
        let Some(disk) = &self.files else {
            return Ok(None);
        };
        let h = hash(url);
        let _guard = disk.cache.lock().map_err(|_| Error::Storage)?;
        let conn = self.conn.lock().map_err(|_| Error::Storage)?;
        let entry=conn.query_row("SELECT mime_type,width,height,content_sha256,fetched_at,last_accessed_at FROM tuka_remote_image_cache WHERE url_hash=? AND url=?",params![h,url],|r|{
            Ok((r.get::<_,String>(0)?,r.get(1)?,r.get(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?))
        }).optional().map_err(database)?;
        let Some((mut mime, width, height, sha, fetched, accessed)) = entry else {
            return Ok(None);
        };
        if older(&accessed, Duration::minutes(5)) {
            conn.execute(
                "UPDATE tuka_remote_image_cache SET last_accessed_at=? WHERE url_hash=?",
                params![now(), h],
            )
            .map_err(database)?;
        }
        drop(conn);
        let stale = older(&fetched, Duration::days(14));
        let mut selected = 0;
        let mut bytes = None;
        if !stale
            && WIDTHS.contains(&bucket)
            && let Ok(data) = disk.read(&path(&h, bucket), LIMIT)
        {
            if data.starts_with(b"\x89PNG\r\n\x1a\n") {
                mime = "image/png".into();
            } else if data.starts_with(b"\xff\xd8\xff") {
                mime = "image/jpeg".into();
            } else {
                return Ok(None);
            }
            selected = bucket;
            bytes = Some(data);
        }
        let bytes = match bytes {
            Some(data) => data,
            None => {
                let Ok(data) = disk.read(&path(&h, 0), LIMIT) else {
                    return Ok(None);
                };
                if format!("{:x}", Sha256::digest(&data)) != sha {
                    return Ok(None);
                }
                data
            }
        };
        Ok(Some(RemoteImage {
            bytes,
            mime,
            width,
            height,
            sha,
            bucket: selected,
            stale,
        }))
    }
    pub fn cache_image(&self, url: &str, img: &RemoteImage) -> Result<()> {
        let Some(disk) = &self.files else {
            return Ok(());
        };
        let h = hash(url);
        let _guard = disk.cache.lock().map_err(|_| Error::Storage)?;
        if img.bytes.len() > LIMIT
            || img.bytes.is_empty()
            || reference(&img.sha) != Some(img.sha.as_str())
        {
            return Err(Error::Input);
        }
        if img.bucket == 0 {
            if format!("{:x}", Sha256::digest(&img.bytes)) != img.sha {
                return Err(Error::Input);
            }
            for w in WIDTHS {
                let _ = disk.root.remove_file(path(&h, w));
            }
            disk.put(&path(&h, 0), &img.bytes)?;
            let stamp = now();
            self.write(|tx|{
                tx.execute("INSERT OR REPLACE INTO tuka_remote_image_cache(url_hash,url,mime_type,size_bytes,width,height,content_sha256,fetched_at,last_accessed_at) VALUES(?,?,?,?,?,?,?,?,?)",
                 params![h,url,img.mime,img.bytes.len(),img.width,img.height,img.sha,stamp,stamp]).map_err(database)?;
                Ok(())
            })?;
        } else {
            if !WIDTHS.contains(&img.bucket) {
                return Err(Error::Input);
            }
            let p = path(&h, img.bucket);
            self.write(|tx| {
                let current = tx
                    .query_row(
                        "SELECT content_sha256 FROM tuka_remote_image_cache WHERE url_hash=?",
                        [&h],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()
                    .map_err(database)?;
                if current.as_deref() != Some(&img.sha) {
                    return Ok(());
                }
                let prev = disk.root.symlink_metadata(&p).ok().map_or(0, |m| m.len());
                disk.put(&p, &img.bytes)?;
                tx.execute(
                    "UPDATE tuka_remote_image_cache SET size_bytes=size_bytes+?-? WHERE url_hash=?",
                    params![img.bytes.len(), prev, h],
                )
                .map_err(database)?;
                Ok(())
            })?;
        }
        let removed=self.write(|tx|{
            let mut removed=vec![];
            let (mut size,mut count):(i64,i64)=tx.query_row("SELECT COALESCE(SUM(size_bytes),0),COUNT(*) FROM tuka_remote_image_cache",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(database)?;
            while size>256<<20 || count>2000{
                let (id,n):(String,i64)=tx.query_row("SELECT url_hash,size_bytes FROM tuka_remote_image_cache ORDER BY last_accessed_at LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?))).map_err(database)?;
                tx.execute("DELETE FROM tuka_remote_image_cache WHERE url_hash=?",[&id]).map_err(database)?;
                removed.push(id);
                size=size.saturating_sub(n);
                count-=1;
            }
            Ok(removed)
        })?;
        for id in removed {
            if reference(&id) == Some(id.as_str()) {
                for w in [0, 320, 640, 1024] {
                    let _ = disk.root.remove_file(path(&id, w));
                }
            }
        }
        Ok(())
    }
}
impl Store {
    /// Dimensions are hints for history rendering. Never fetch a URL while projecting a session.
    pub fn image_dimensions(&self, urls: &[String]) -> Result<serde_json::Value> {
        let mut map = serde_json::Map::new();
        if self.files.is_some() && !urls.is_empty() {
            let conn = self.conn.lock().map_err(|_| Error::Storage)?;
            let mut stmt=conn.prepare_cached("SELECT width,height FROM tuka_remote_image_cache WHERE url_hash=? AND url=? AND width>0 AND height>0").map_err(database)?;
            for url in urls.iter().take(256) {
                if let Some((width, height)) = stmt
                    .query_row(params![hash(url), url], |r| {
                        Ok((r.get::<_, u32>(0)?, r.get::<_, u32>(1)?))
                    })
                    .optional()
                    .map_err(database)?
                {
                    map.insert(
                        url.clone(),
                        serde_json::json!({"width":width,"height":height}),
                    );
                }
            }
        }
        Ok(serde_json::Value::Object(map))
    }
}
