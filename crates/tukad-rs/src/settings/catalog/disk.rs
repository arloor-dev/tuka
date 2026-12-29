//! The desktop's v4 model-catalogs files contain a credential fingerprint
//! and selected provider metadata. Draft queries never enter this store.
use super::*;
use chrono::{DateTime, Utc};
use std::io::Write;

#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Identity {
    pub source: String,
    pub hash: String,
    pub official: bool,
    pub custom: bool,
}

fn hash(parts: Value) -> String {
    let data = parts
        .to_string()
        .replace('&', "\\u0026")
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029");
    format!("{:x}", Sha256::digest(data.as_bytes()))
}
fn version(path: &Path) -> Option<String> {
    let updated = fs::metadata(path).ok()?.modified().ok()?;
    let zone = std::env::var("TZ")
        .ok()
        .or_else(|| iana_time_zone::get_timezone().ok())?
        .parse::<chrono_tz::Tz>()
        .ok()?;
    let t = DateTime::<Utc>::from(updated).with_timezone(&zone);
    let ns = format!("{:09}", t.timestamp_subsec_nanos());
    let ns = ns.trim_end_matches('0');
    let dot = if ns.is_empty() { "" } else { "." };
    Some(format!(
        "{}{dot}{ns} {}",
        t.format("%Y-%m-%d %H:%M:%S"),
        t.format("%z %Z")
    ))
}
impl Settings {
    pub(super) fn catalog_identity(&self, name: &str) -> Identity {
        let source = self.source(name);
        let mut result = Identity {
            source: source.to_owned(),
            ..Default::default()
        };
        let config = self
            .third(name)
            .cloned()
            .unwrap_or_else(|| self.provider_config(source));
        let builtin = BUILTIN.iter().find(|(id, ..)| *id == source);
        let mut project = "";
        let mut location = "";
        let mut credentials = "";
        let mut modified = String::new();
        let mut credential = text(&config, "apiKey").to_owned();
        let mut base =
            setting(&config, "baseUrl", builtin.map_or("", |b| b.2)).trim_end_matches('/');
        match source {
            "openaiOAuth" => {
                let Ok(status) = self.oauth.status() else {
                    return result;
                };
                let id = text(&status, "activeAccountId");
                if id.is_empty() || status["planUsageGranted"] != true {
                    return result;
                }
                credential = id.to_owned();
                if let Some(a) = status["accounts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|a| a["id"] == id)
                {
                    credential.push_str(&format!(
                        "\0{}\0{}",
                        text(a, "sub"),
                        text(a, "chatgptAccountId")
                    ));
                }
                base = "https://api.openai.com/v1";
            }
            "gemini" => {
                project = text(&config, "project");
                location = setting(&config, "location", "global");
                base = text(&config, "baseUrl").trim_end_matches('/');
                let host = match location.to_ascii_lowercase().as_str() {
                    "global" => "https://aiplatform.googleapis.com".to_owned(),
                    l @ ("us" | "eu") => format!("https://aiplatform.{l}.rep.googleapis.com"),
                    l => format!("https://{l}-aiplatform.googleapis.com"),
                };
                result.official = base.is_empty() || base == host;
                credentials = text(&config, "credentialsFile");
                if !credentials.is_empty() {
                    let path = credentials
                        .strip_prefix("~/")
                        .map(|rest| self.home.join(rest))
                        .unwrap_or_else(|| PathBuf::from(credentials));
                    let Some(mtime) = version(&path) else {
                        return result;
                    };
                    modified = mtime
                } else if credential.is_empty() {
                    return result;
                }
            }
            "googleAiStudio" | "deepseek" | "openai" => {
                result.official = builtin.is_some_and(|b| b.2 == base)
            }
            "opencode-go" | "grok" => {}
            _ if source.starts_with("responses-")
                && source.len() <= 128
                && source
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') => {}
            _ => return result,
        }
        result.hash = hash(json!([
            source,
            credential.trim(),
            base,
            project,
            location,
            credentials,
            modified
        ]));
        let catalog = text(&config, "catalogUrl");
        if source.starts_with("responses-") && !catalog.is_empty() {
            result.custom = true;
            result.hash = hash(json!([
                result.hash,
                catalog,
                config["catalogSendKey"] == true,
                "hosted_tools_v1"
            ]));
        }
        result
    }
}

impl Identity {
    pub(super) fn read(&self, dir: &Path) -> Option<List> {
        if self.hash.is_empty() {
            return None;
        }
        let path = dir.join(format!("{}.json", self.source));
        if !dir.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 8 << 20 {
            return None;
        }
        let v: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
        let catalog = &v["Catalog"];
        if v["Identity"] != self.hash || catalog["source"] != self.source {
            return None;
        }
        let updated = v["Updated"].as_str()?.parse::<DateTime<Utc>>().ok()?;
        let updated = if v["Version"] == 4 {
            updated.into()
        } else {
            std::time::UNIX_EPOCH
        };
        let mut models = vec![];
        for opt in catalog["models"].as_array()? {
            let mut d: Descriptor = serde_json::from_value(opt.clone()).ok()?;
            if d.id.is_empty()
                || d.id.len() > 256
                || d.id.chars().any(|c| c.is_whitespace() || c.is_control())
            {
                return None;
            }
            if !self.custom {
                d.hosted_tools.clear()
            }
            tuka_provider::validate_hosted(&d.hosted_tools).ok()?;
            let limits = &opt["tokenLimits"];
            d.display_name = text(opt, "name").to_owned();
            d.input_token_limit = limits["inputTokenLimit"].as_u64().filter(|v| *v > 0);
            d.output_token_limit = limits["outputTokenLimit"].as_u64().filter(|v| *v > 0);
            d.context_window = limits["contextWindow"].as_u64().filter(|v| *v > 0);
            models.push(d);
        }
        (!models.is_empty()).then(|| List {
            updated,
            models: Arc::new(models),
        })
    }

    pub(super) fn write(&self, dir: &Path, default: &str, list: &List) -> std::io::Result<()> {
        if self.hash.is_empty() {
            return Ok(());
        }
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.recursive(true).create(dir)?;
        if !dir.symlink_metadata()?.is_dir() {
            return Ok(());
        }
        let values = list
            .models
            .iter()
            .map(|m| option(m, true))
            .collect::<Vec<_>>();
        let entry = json!({"Version":4,"Identity":self.hash,
            "Updated":DateTime::<Utc>::from(list.updated).to_rfc3339_opts(chrono::SecondsFormat::AutoSi,true),
            "Catalog":{"source":self.source,"defaultModel":default,"refreshAfterSeconds":TTL.as_secs(),"models":values}});
        let mut f = tempfile::NamedTempFile::new_in(dir)?;
        f.write_all(&serde_json::to_vec(&entry)?)?;
        f.persist(dir.join(format!("{}.json", self.source)))?;
        Ok(())
    }
}
