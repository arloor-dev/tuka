use super::*;
use tuka_tools::web::WebSearch;

const SOURCES: [&str; 4] = ["deepseek_native", "openai", "gemini", "grok"];

pub(super) fn priority(cfg: &Value) -> Vec<String> {
    let mut out = vec![];
    for v in cfg["webSearchPriority"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .chain(SOURCES[1..].iter().copied())
    {
        let name = v.trim().to_ascii_lowercase();
        if SOURCES[1..].contains(&name.as_str()) && !out.contains(&name) {
            out.push(name)
        }
    }
    out
}
pub(super) fn mode(cfg: &Value) -> &'static str {
    if text(cfg, "webSearchMode").eq_ignore_ascii_case("hosted_model") {
        "hosted_model"
    } else {
        "deepseek_native"
    }
}
fn legacy(cfg: &Value) -> Option<Value> {
    if text(cfg, "webSearchMode").is_empty()
        && cfg["webSearchPriority"]
            .as_array()
            .is_none_or(Vec::is_empty)
    {
        return None;
    }
    let native = mode(cfg) == "deepseek_native";
    let mut sources = vec![json!({"id":SOURCES[0],"enabled":native})];
    for name in priority(cfg) {
        sources.push(json!({"id":name,"enabled":!native}))
    }
    Some(json!({"sources":sources}))
}
fn selected<'a>(policy: &'a Value, available: &[&str]) -> &'a str {
    policy["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|v| v["enabled"] == true && available.contains(&text(v, "id")))
        .map(|v| text(v, "id"))
        .unwrap_or_default()
}
impl Settings {
    pub(super) fn search_view(&self) -> Value {
        let unified = !self.file["webSearch"].is_null();
        let mut view = if unified {
            json!({"sources":self.file["webSearch"]["sources"]})
        } else {
            let deep = legacy(&self.provider_config("deepseek"));
            let open = legacy(&self.provider_config("opencode-go"));
            let mut default = json!({"sources":SOURCES.iter().map(|id|json!({"id":id,"enabled":true})).collect::<Vec<_>>()});
            match (deep, open) {
                (Some(d), Some(o))
                    if d != o
                        && !(d["sources"][0]["enabled"] == true
                            && o["sources"][0]["enabled"] == true) =>
                {
                    default["legacy"] = json!({"deepseek":d,"opencode-go":o});
                    default
                }
                (Some(d), _) => d,
                (_, Some(o)) => o,
                _ => default,
            }
        };
        let available = SOURCES
            .into_iter()
            .filter(|id| {
                self.transports.contains_key(if *id == "deepseek_native" {
                    "deepseek"
                } else {
                    id
                })
            })
            .collect::<Vec<_>>();
        view["active"] = json!(selected(&view, &available));
        view["available"] = json!(available);
        view["unified"] = json!(unified);
        view
    }
    pub(super) fn assign_search(&self, entries: &mut BTreeMap<String, Connection>) -> Result<()> {
        let view = self.search_view();
        let available = view["available"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        for (name, item) in entries {
            if item.local.hosted.iter().any(|v| v["type"] == "web_search") {
                continue;
            }
            let source = if name == "gemini" {
                "gemini"
            } else if !view["legacy"][name].is_null() {
                selected(&view["legacy"][name], &available)
            } else {
                text(&view, "active")
            };
            let search = match source {
                "deepseek_native" => {
                    let p = self.provider_config("deepseek");
                    WebSearch::managed_deepseek(
                        setting(&p, "baseUrl", "https://api.deepseek.com"),
                        text(&p, "apiKey").to_owned(),
                    )?
                }
                "" => WebSearch::default(),
                id => {
                    let search = self.transports.get(id).ok_or(Error::Config)?.for_search()?;
                    WebSearch::hosted(Arc::new(search))
                }
            };
            item.local.search = Some(Arc::new(search));
        }
        Ok(())
    }
}
