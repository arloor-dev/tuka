//! A pairing admits one device credential. Store only its root-bound digest.
//! An established device lease outlives an individual TLS stream.
use super::*;
use std::{
    collections::BTreeMap,
    io::Write,
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;

#[derive(Default)]
pub(super) struct Devices {
    pending: Option<(String, Instant)>,
    grants: Option<BTreeMap<String, Device>>,
    active: HashMap<String, Lease>,
}
#[derive(serde::Deserialize, serde::Serialize)]
struct Device {
    client: String,
    created: String,
}
fn hex64(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Devices {
    fn load(&mut self, dir: &Path) -> Result<&mut BTreeMap<String, Device>> {
        if self.grants.is_none() {
            let path = dir.join("relay-devices-v3.json");
            self.grants = Some(match path.symlink_metadata() {
                Ok(m) if m.is_file() && m.len() <= 4 << 20 => {
                    let bytes = std::fs::read(path).map_err(|_| Error::Storage)?;
                    let data: Option<BTreeMap<String, Device>> =
                        serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
                    data.unwrap_or_default()
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
                _ => return Err(Error::Storage),
            });
        }
        self.grants.as_mut().ok_or(Error::Storage)
    }
    fn save(&self, dir: &Path) -> Result<()> {
        let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(|_| Error::Storage)?;
        let data = serde_json::to_vec(&self.grants).map_err(|_| Error::Storage)?;
        tmp.write_all(&data)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        tmp.persist(dir.join("relay-devices-v3.json"))
            .map_err(|_| Error::Storage)?;
        Ok(())
    }
    pub(super) fn stop(&mut self) {
        self.pending = None;
        for (_, lease) in self.active.drain() {
            lease.cancel.cancel();
        }
    }
    pub(super) fn active(&self, id: [u8; 16]) -> Option<CancellationToken> {
        self.active
            .values()
            .find(|v| v.id == id && !v.cancel.is_cancelled())
            .map(|lease| lease.cancel.child_token())
    }
}
impl Remote {
    pub(crate) fn discard_pair(&self) {
        self.devices.lock().unwrap().pending = None;
    }
    pub fn pair(&self, pin: &str, ttl: Duration) -> Result<String> {
        let pair = token()?;
        self.devices.lock().map_err(|_| Error::Storage)?.pending =
            Some((format!("{pin}.{pair}"), Instant::now() + ttl));
        Ok(pair)
    }
    pub fn device(&self, dir: &Path, pin: &str, credential: &str, client: &str) -> Result<Lease> {
        let body = credential.strip_prefix("t3.").ok_or(Error::Denied)?;
        let [claimed, pair, nonce]: [&str; 3] = body
            .split('.')
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| Error::Denied)?;
        if claimed != pin || ![claimed, pair, nonce].into_iter().all(hex64) {
            return Err(Error::Denied);
        }
        // Hold the same read lock from digest calculation through grant publication.
        let auth = self.auth.read().map_err(|_| Error::Storage)?;
        let root = auth.hash.ok_or(Error::Denied)?;
        if auth.lease.cancel.is_cancelled() {
            return Err(Error::Denied);
        }
        let id = format!(
            "{:x}",
            Sha256::new()
                .chain_update(root)
                .chain_update(body)
                .finalize()
        );
        let mut devices = self.devices.lock().map_err(|_| Error::Storage)?;
        let grants = devices.load(dir)?;
        if !grants.contains_key(&id) {
            if grants.len() >= 128
                || !devices.pending.as_ref().is_some_and(|(pending, expires)| {
                    Instant::now() < *expires
                        && bool::from(pending.as_bytes().ct_eq(&body.as_bytes()[..129]))
                })
            {
                return Err(Error::Denied);
            }
            let label = match client {
                "Web" | "Android" | "Desktop" => client,
                _ => "Tuka",
            };
            devices.load(dir)?.insert(
                id.clone(),
                Device {
                    client: label.into(),
                    created: chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
                },
            );
            if let Err(e) = devices.save(dir) {
                devices.load(dir)?.remove(&id);
                return Err(e);
            }
            devices.pending = None;
        }
        Ok(devices.active.entry(id).or_insert_with(Lease::new).clone())
    }
    pub fn list(&self, dir: &Path, revoke: Option<&str>) -> Result<Value> {
        let mut devices = self.devices.lock().map_err(|_| Error::Storage)?;
        if let Some(id) = revoke {
            let removed = devices.load(dir)?.remove(id);
            if let Err(e) = devices.save(dir) {
                if let Some(d) = removed {
                    devices.load(dir)?.insert(id.into(), d);
                }
                return Err(e);
            }
            if let Some(lease) = devices.active.remove(id) {
                lease.cancel.cancel();
            }
        }
        serde_json::to_value(devices.load(dir)?).map_err(|_| Error::Storage)
    }
    pub fn clear(&self, dir: &Path) -> Result<()> {
        let mut devices = self.devices.lock().map_err(|_| Error::Storage)?;
        devices.stop();
        devices.grants = Some(BTreeMap::new());
        devices.save(dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pair_expiry_replacement_and_lease_isolation() {
        let r = Remote::new(None);
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let root = json!({"token":"t".repeat(40)});
        r.update_auth(&root);
        let pin = "b".repeat(64);
        let credential = |code: String| format!("t3.{pin}.{code}.{}", "c".repeat(64));
        let issue = |ttl| credential(r.pair(&pin, ttl).unwrap());
        let auth = |s: &str| r.device(dir, &pin, s, "unknown");
        std::fs::write(dir.join("relay-devices.json"), b"not a V3 grant store").unwrap();
        assert!(auth(&issue(Duration::ZERO)).is_err());
        let ttl = Duration::from_secs(10);
        let old = issue(ttl);
        let a = issue(ttl);
        assert!(auth(&old).is_err());
        // An old token cannot consume a pending V3 grant.
        assert!(auth(&a.replacen("t3.", "t2.", 1)).is_err());
        let first = auth(&a).unwrap();
        let id = r
            .list(dir, None)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .next()
            .unwrap()
            .clone();
        let b = issue(ttl);
        let second = auth(&b).unwrap();
        let next = issue(ttl);
        r.discard_pair();
        assert!(auth(&next).is_err());
        r.list(dir, Some(&id)).unwrap();
        assert!(first.cancel.is_cancelled());
        assert!(!second.cancel.is_cancelled());
        assert!(auth(&a).is_err());
        assert!(auth(&b).is_ok());
        let pending = issue(ttl);
        let restarted = Remote::new(None);
        restarted.update_auth(&root);
        assert!(restarted.device(dir, &pin, &b, "Android").is_ok());
        assert!(restarted.device(dir, &pin, &pending, "Android").is_err());
    }
}
