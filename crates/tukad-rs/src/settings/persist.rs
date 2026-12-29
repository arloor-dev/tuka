//! The file owns endpoints and secrets. SQLite owns user selections. Publish
//! only validated candidates and finish an interrupted rename on the next boot.
use super::*;
use std::io::Write;

const PENDING: &str = "settings_pending_v1";
fn digest(file: &Value) -> String {
    format!("{:x}", Sha256::digest(file.to_string()))
}
fn finish(store: &Store, data: &Value) -> Result<()> {
    let choices = data
        .get("choices")
        .filter(|v| v.is_object())
        .ok_or(Error::Storage)?;
    let roles = data
        .get("roles")
        .filter(|v| v.is_object())
        .ok_or(Error::Storage)?;
    store.save_settings(&[
        ("model_choices", &choices.to_string()),
        ("default_model", text(data, "default")),
        ("subagent_models", &roles.to_string()),
        (PENDING, ""),
    ])
}
impl Settings {
    pub(super) fn read(path: &Path) -> Result<Value> {
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_file() && m.len() <= 4 << 20 => {
                let value: Value =
                    serde_json::from_slice(&fs::read(path).map_err(|_| Error::Storage)?)
                        .map_err(|_| Error::Config)?;
                if value.is_object() {
                    Ok(value)
                } else {
                    Err(Error::Config)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
            _ => Err(Error::Config),
        }
    }
    pub(super) fn restore_edits(&mut self, store: &Store) -> Result<()> {
        if let Some(raw) = store.app_setting(PENDING)?.filter(|s| !s.is_empty()) {
            let pending: Value = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
            if digest(&self.file) == text(&pending, "file") {
                finish(store, &pending)?;
            } else {
                store.save_settings(&[(PENDING, "")])?
            }
        }
        self.roles = if let Some(raw) = store
            .app_setting("subagent_models")?
            .filter(|s| !s.is_empty())
        {
            let value: Value = serde_json::from_str(&raw).map_err(|_| Error::Storage)?;
            if !value.is_object() {
                return Err(Error::Storage);
            }
            value
        } else {
            self.file
                .get("subagentModels")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}))
        };
        Ok(())
    }
    pub(super) fn revision(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(self.revision_seed.as_bytes());
        digest.update(json!([self.file, self.roles, self.preferred, self.choices]).to_string());
        format!("{:x}", digest.finalize())
    }
    pub(super) fn save(&self, previous: &Self, store: &Store) -> Result<()> {
        let path = self.dir.join("config.json");
        if Self::read(&path)? != previous.file {
            return Err(Error::Conflict);
        }
        let data = json!({"file":digest(&self.file),"choices":self.choices,"default":self.preferred,"roles":self.roles});
        if previous.file == self.file {
            return finish(store, &data);
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir).map_err(|_| Error::Storage)?;
        let mut payload = serde_json::to_vec_pretty(&self.file).map_err(|_| Error::Storage)?;
        payload.push(b'\n');
        if payload.len() > 4 << 20 {
            return Err(Error::Input);
        }
        tmp.write_all(&payload)
            .and_then(|_| tmp.as_file().sync_all())
            .map_err(|_| Error::Storage)?;
        store.save_settings(&[(PENDING, &data.to_string())])?;
        tmp.persist(&path).map_err(|_| Error::Storage)?;
        #[cfg(unix)]
        fs::File::open(&self.dir)
            .and_then(|file| file.sync_all())
            .map_err(|_| Error::Storage)?;
        finish(store, &data)
    }
    pub(super) fn merge_choice(&self, item: &mut Value, source: &str) {
        let choice = &self.choices[source];
        let (model, level) = if source == "openaiOAuth" {
            ("oauthModel", "oauthThinkingLevel")
        } else {
            ("model", "thinkingLevel")
        };
        if !text(choice, "model").is_empty() {
            if text(choice, "model") != text(item, model) {
                item[level] = json!("");
            }
            item[model] = choice["model"].clone();
        }
        if !text(choice, "thinkingLevel").is_empty() {
            item[level] = choice["thinkingLevel"].clone()
        }
    }
}
