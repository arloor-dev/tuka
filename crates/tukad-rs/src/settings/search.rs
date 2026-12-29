use super::*;
use tuka_runtime::{Generation, Request, Route, Stream, async_trait};
use tuka_tools::web::WebSearch;

const SOURCES: [&str; 4] = ["deepseek_native", "openai", "gemini", "grok"];

// Search tools outlive catalog refreshes. Pin the configured connection and
// model, but resolve its advertised effort from memory for each new query.
struct SearchModel {
    source: String,
    provider: Arc<Provider>,
    catalogs: Arc<catalog::Cache>,
}

#[async_trait]
impl Model for SearchModel {
    fn route(&self) -> &Route {
        self.provider.route()
    }

    async fn generate(
        &self,
        request: &Request<'_>,
        preview: &mut Stream<'_>,
    ) -> Result<Generation> {
        let descriptor = self.catalogs.lookup(&self.source, &self.route().model);
        self.provider
            .for_search(descriptor.as_ref())?
            .generate(request, preview)
            .await
    }
}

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
                id => WebSearch::hosted(Arc::new(SearchModel {
                    source: id.to_owned(),
                    provider: self.transports.get(id).ok_or(Error::Config)?.clone(),
                    catalogs: self.catalogs.clone(),
                })),
            };
            item.local.search = Some(Arc::new(search));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        routing::{get, post},
    };
    use tuka_runtime::{RunContext, Tool, ToolContext, message::Call};

    #[tokio::test]
    async fn borrowed_search_follows_source_catalog_refresh_without_rebinding() {
        let probes = Arc::new(AtomicU64::new(0));
        let count = probes.clone();
        let (tx, mut started) = tokio::sync::mpsc::unbounded_channel();
        let app = Router::new()
            .route(
                "/v1/models",
                get(move || {
                    let revision = count.fetch_add(1, Ordering::Relaxed);
                    async move {
                        let levels = if revision == 0 {
                            ["high", "medium"]
                        } else {
                            ["none", "low"]
                        };
                        Json(json!({"data":[{"id":"search-model","reasoning_efforts":levels}]}))
                    }
                }),
            )
            .route(
                "/v1/responses",
                post(move |Json(body): Json<Value>| {
                    let tx = tx.clone();
                    async move {
                        assert_eq!(body["model"], "search-model");
                        assert_eq!(body["tools"][0]["type"], "web_search");
                        assert!(body["reasoning"]["summary"].is_null());
                        let effort = body["reasoning"]["effort"].as_str().unwrap_or("auto");
                        if effort == "medium" {
                            tx.send(()).unwrap();
                            std::future::pending::<()>().await;
                        }
                        Json(json!({
                            "status": "completed",
                            "output": [{
                                "type": "message", "role": "assistant",
                                "content": [{"type": "output_text", "text": effort}]
                            }]
                        }))
                    }
                }),
            );
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}/v1", socket.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
        let data = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let mut cfg =
            Settings::service(data.path(), Some(work.path().into()), None, true, false).unwrap();
        cfg.env = json!({});
        cfg.file = json!({
            "openai":{"apiKey":"fixture","baseUrl":base,"model":"search-model"},
            "deepseek":{"apiKey":"fixture","baseUrl":base},
            "webSearch":{"sources":[{"id":"openai","enabled":true}]}
        });
        let profiles = cfg.prepare(&Local::new(Sources::default())).unwrap();
        let search = profiles.entries["deepseek"].local.search.as_ref().unwrap();
        let settings = profiles.settings.as_ref().unwrap();
        let ctx = ToolContext {
            anchor: &"anchor".into(),
            input: &"input".into(),
            run: &RunContext {
                origin: Default::default(),
                scope: &Scope {
                    app: "app".into(),
                    user: "user".into(),
                    session: "sid".into(),
                    agent: "main".into(),
                },
                run: &"run".into(),
                cancel: &CancellationToken::new(),
                turn_cancel: None,
            },
            call: &Call {
                id: "call".into(),
                name: "web_search".into(),
                arguments: json!({"query":"fixture"}).to_string(),
            },
        };
        assert_eq!(search.invoke(&ctx).await.body["summary"], "auto");
        assert_eq!(probes.load(Ordering::Relaxed), 0);
        settings.listed("openai", false).await.unwrap();
        // Hold the medium request across a refresh. The same tool must let
        // the new low request finish independently, then cancel only the old one.
        let next = ToolContext {
            run: &RunContext {
                run: &"next".into(),
                cancel: &CancellationToken::new(),
                ..*ctx.run
            },
            ..ctx
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (old, ()) = tokio::join!(search.invoke(&ctx), async {
                started.recv().await.unwrap();
                settings.listed("openai", false).await.unwrap();
                assert_eq!(search.invoke(&next).await.body["summary"], "low");
                ctx.run.cancel.cancel();
            });
            assert_eq!(old.body["error"], "cancelled");
        })
        .await
        .unwrap();
        assert_eq!(probes.load(Ordering::Relaxed), 2);
        server.abort();
    }
}
