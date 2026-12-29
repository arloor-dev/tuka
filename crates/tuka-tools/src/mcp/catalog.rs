use super::{Server, wire::Connection};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};
use tuka_runtime::{Error, Result};

#[derive(Serialize, Clone)]
pub(super) struct Spec {
    pub server: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "inputSchema", skip_serializing_if = "Value::is_null")]
    pub schema: Value,
}
// Serialize the existing MCP snapshot in its persisted field order. It
// sits in the prefix and must not include schemas or configuration.
#[derive(Serialize)]
pub(super) struct Snapshot<'a> {
    id: &'a str,
    title: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    version: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    description: &'a str,
    #[serde(skip_serializing_if = "str::is_empty")]
    instructions: &'a str,
    #[serde(rename = "toolCount")]
    count: usize,
    tools: Option<Vec<BriefTool<'a>>>,
}
#[derive(Serialize)]
struct BriefTool<'a> {
    name: &'a str,
    description: &'a str,
}
impl<'a> Snapshot<'a> {
    pub fn from_catalog(id: &'a str, catalog: Option<&'a Catalog>) -> Self {
        let text = |k: &str| catalog.and_then(|c| c.info[k].as_str()).unwrap_or_default();
        Self {
            id,
            title: catalog.map_or(id, |_| text("title")),
            version: text("version"),
            description: text("description"),
            instructions: text("instructions"),
            count: catalog.map_or(0, |c| c.tools.len()),
            tools: catalog.map(|c| {
                c.tools
                    .values()
                    .map(|tool| BriefTool {
                        name: &tool.name,
                        description: &tool.description,
                    })
                    .collect()
            }),
        }
    }
}
pub(super) struct Catalog {
    info: Value,
    pub all: Vec<Spec>,
    pub tools: BTreeMap<String, Spec>,
    until: Instant,
}

fn brief(text: &str, limit: usize) -> String {
    static LABEL: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{Cc}\p{Cf}<>`]").unwrap());
    LABEL
        .replace_all(text, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

impl Catalog {
    pub fn filtered(&self, disabled: &std::collections::BTreeSet<String>) -> Self {
        let tools = self
            .all
            .iter()
            .filter(|s| !disabled.contains(&s.name))
            .map(|s| (s.name.clone(), s.clone()))
            .collect::<BTreeMap<_, _>>();
        let mut info = self.info.clone();
        info["toolCount"] = json!(tools.len());
        Self {
            info,
            tools,
            all: self.all.clone(),
            until: self.until,
        }
    }
    pub(super) fn restore(server: &Server, raw: &Value) -> Option<Self> {
        let mut info = json!({"id":server.id});
        for (name, key) in [
            ("title", "Title"),
            ("version", "Version"),
            ("description", "Description"),
            ("instructions", "Instructions"),
        ] {
            if let Some(v) = raw[key].as_str() {
                let text = server.redact.clean(v);
                let text = match name {
                    "title" => brief(&text, 80),
                    "version" => brief(&text, 40),
                    _ => text,
                };
                if !text.is_empty() || name == "title" {
                    info[name] = json!(text);
                }
            }
        }
        let mut all = vec![];
        let rows = raw["Tools"].as_array()?;
        if rows.len() > 1000 {
            return None;
        }
        for t in rows {
            let name = t["name"].as_str()?;
            if name.is_empty() || name.len() > 256 || server.redact.clean(name) != name {
                return None;
            }
            all.push(Spec {
                server: server.id.clone(),
                name: name.into(),
                description: server
                    .redact
                    .clean(t["description"].as_str().unwrap_or_default()),
                schema: Value::Null,
            });
        }
        Some(
            Self {
                info,
                tools: BTreeMap::new(),
                all,
                until: Instant::now(),
            }
            .filtered(&server.disabled),
        )
    }
    pub fn expired(&self) -> bool {
        self.until <= Instant::now()
    }
    pub async fn load(server: &Server, c: &mut Connection) -> Result<Self> {
        c.dirty = false;
        let clean = &server.redact;
        let metadata = &c.info["serverInfo"];
        let title = [&metadata["title"], &metadata["name"]]
            .into_iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .map(|v| brief(&clean.clean(v), 80))
            .find(|v| !v.is_empty())
            .unwrap_or_else(|| server.id.clone());
        let mut info = json!({"id":server.id,"title":title});
        for (key, v) in [
            ("version", &metadata["version"]),
            ("description", &metadata["description"]),
            ("instructions", &c.info["instructions"]),
        ] {
            if let Some(s) = v.as_str().filter(|v| !v.is_empty()) {
                let text = clean.clean(s);
                let text = if key == "version" {
                    brief(&text, 40)
                } else {
                    text
                };
                if !text.is_empty() {
                    info[key] = Value::String(text)
                }
            }
        }
        let mut bytes = info["description"].as_str().unwrap_or_default().len()
            + info["instructions"].as_str().unwrap_or_default().len();
        if bytes > 8 << 20 {
            return Err(Error::Protocol);
        }
        let started = Instant::now();
        let mut seen = HashSet::new();
        let mut tools = BTreeMap::new();
        let mut all = Vec::new();
        let mut params = json!({});
        let mut lifetime = Duration::from_secs(300);
        while c.info["capabilities"]["tools"].is_object() {
            let mut page = c.rpc(&server.target, "tools/list", params).await?;
            let ttl = page["ttlMs"].as_i64().unwrap_or_default();
            if c.modern() || ttl > 0 {
                lifetime = lifetime.min(Duration::from_millis(ttl.max(0) as u64));
            }
            let more = page["nextCursor"].as_str().is_some_and(|s| !s.is_empty());
            if more && page["tools"].as_array().is_none_or(Vec::is_empty) {
                return Err(Error::Protocol);
            }
            for t in page["tools"].as_array_mut().ok_or(Error::Protocol)? {
                let name = t["name"]
                    .as_str()
                    .filter(|v| !v.is_empty() && v.len() <= 256)
                    .ok_or(Error::Protocol)?
                    .to_owned();
                if clean.clean(&name) != name {
                    return Err(Error::Protocol);
                }
                if all.iter().any(|s: &Spec| s.name == name) || all.len() >= 1000 {
                    return Err(Error::Protocol);
                }
                let mut schema = t["inputSchema"].take();
                if !Connection::valid_parameters(&schema) {
                    continue;
                }
                bytes += name.len()
                    + schema.to_string().len()
                    + t["description"].as_str().unwrap_or_default().len();
                if bytes > 8 << 20 {
                    return Err(Error::Protocol);
                }
                // Preserve the tool in the management view and the snapshot
                // without publishing, searching or executing unsafe schemas.
                if !clean.safe_schema(&schema) {
                    schema = Value::Null;
                }
                let spec = Spec {
                    server: server.id.clone(),
                    name,
                    description: clean.clean(t["description"].as_str().unwrap_or_default()),
                    schema,
                };
                if !server.disabled.contains(&spec.name) {
                    tools.insert(spec.name.clone(), spec.clone());
                }
                all.push(spec);
            }
            let Some(cursor) = page["nextCursor"].as_str().filter(|s| !s.is_empty()) else {
                break;
            };
            if cursor.len() > 8192 || seen.len() >= 99 || !seen.insert(cursor.to_string()) {
                return Err(Error::Protocol);
            }
            params = json!({"cursor":cursor})
        }
        if c.dirty {
            return Err(Error::Conflict);
        }
        all.sort_by(|a, b| a.name.cmp(&b.name));
        info["toolCount"] = json!(tools.len());
        Ok(Self {
            info,
            all,
            tools,
            until: started + lifetime,
        })
    }

    pub fn metadata(&self) -> Value {
        self.info.clone()
    }
    pub fn matches_server(&self, q: &str) -> bool {
        ["id", "title", "description"]
            .into_iter()
            .filter_map(|k| self.info[k].as_str())
            .any(|v| v.to_lowercase().contains(q))
    }
    pub fn rank(&self, spec: &Spec, q: &str) -> u8 {
        let name = spec.name.to_lowercase();
        if q.is_empty() || name == q {
            5
        } else if name.starts_with(q) {
            4
        } else if name.contains(q) || name.replace(['_', '-'], "").contains(&q.replace(' ', "")) {
            3
        } else if spec.description.to_lowercase().contains(q)
            || spec.schema["properties"]
                .as_object()
                .is_some_and(|m| m.keys().any(|k| k.to_lowercase().contains(q)))
        {
            2
        } else if self.matches_server(q) {
            1
        } else {
            0
        }
    }
}
