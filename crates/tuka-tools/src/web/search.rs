use super::{
    Client, Duration, Result, Tool, ToolContext, ToolResult, Url, Value, async_trait, bounded,
    header_text, json, redirect, validate,
};
use serde::Deserialize;
use std::{collections::HashSet, sync::Arc};
use tokio::sync::Semaphore;
use tuka_runtime::{
    Finish, Model, Prefix, Purpose, Request,
    message::{Content, Message, Role},
};

/// An explicit search credential and endpoint. Disabled still has the same
/// declaration and never forwards data to the chat model as a fallback.
#[derive(Default)]
pub struct WebSearch(Option<Backend>);
enum Backend {
    Native(DeepSeek),
    Hosted {
        model: Arc<dyn Model>,
        slots: Semaphore,
    },
}
struct DeepSeek {
    endpoint: Url,
    token: String,
    client: tuka_host::proxy::Pool,
    slots: Semaphore,
}
impl WebSearch {
    pub fn hosted(model: Arc<dyn Model>) -> Self {
        Self(Some(Backend::Hosted {
            model,
            slots: Semaphore::new(8),
        }))
    }
    pub fn deepseek(base: &str, token: String) -> tuka_runtime::Result<Self> {
        if !base.to_ascii_lowercase().starts_with("https://") {
            return Err(tuka_runtime::Error::Config);
        }
        Self::managed_deepseek(base, token)
    }
    pub fn managed_deepseek(base: &str, token: String) -> tuka_runtime::Result<Self> {
        let mut url = Url::parse(base).map_err(|_| tuka_runtime::Error::Config)?;
        if !matches!(url.scheme(), "https" | "http")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || token.trim().is_empty()
        {
            return Err(tuka_runtime::Error::Config);
        }
        let p = url.path().trim_end_matches('/').trim_end_matches("/v1");
        url.set_path(&format!("{p}/v1/tools/search"));
        let client = tuka_host::proxy::Pool::new(false, || {
            Client::builder()
                .redirect(redirect::Policy::none())
                .timeout(Duration::from_secs(20))
        });
        Ok(Self(Some(Backend::Native(DeepSeek {
            endpoint: url,
            token,
            client,
            slots: Semaphore::new(8),
        }))))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    query: String,
}
impl DeepSeek {
    async fn run(&self, raw: &str) -> Result<Value> {
        let input: Query = serde_json::from_str(raw).map_err(|_| "query required")?;
        let query = input.query.trim();
        if !(1..=128).contains(&query.chars().count()) || query.chars().any(char::is_control) {
            return Err("query must contain 1 to 128 characters");
        }
        let _slot = self
            .slots
            .acquire()
            .await
            .map_err(|_| "search unavailable")?;
        let r = self
            .client
            .client()
            .await
            .map_err(|_| "search unavailable")?
            .post(self.endpoint.clone())
            .bearer_auth(&self.token)
            .json(&json!({"query":query,"count":10,"need_content":false}))
            .send()
            .await
            .map_err(|_| "search unavailable")?;
        if !r.status().is_success() {
            return Err("search request rejected");
        }
        let id = header_text(
            r.headers(),
            reqwest::header::HeaderName::from_static("x-request-id"),
        )
        .chars()
        .take(128)
        .collect::<String>();
        let body: Value = serde_json::from_slice(&bounded(r, 2 << 20).await?)
            .map_err(|_| "invalid search response")?;
        let items = body["results"].as_array().ok_or("search results missing")?;
        let mut results = vec![];
        let mut seen = HashSet::new();
        let mut size = 0;
        for item in items {
            let Some(url) = item["url"].as_str().and_then(|s| validate(s, None).ok()) else {
                continue;
            };
            if !seen.insert(url.clone()) {
                continue;
            }
            let mut row = json!({"url":url.as_str(),"rank":results.len()+1});
            for (src, key, limit) in [
                ("title", "title", 512),
                ("snippet", "snippet", 1000),
                ("summary", "summary", 2000),
                ("site_name", "site", 256),
                ("date", "published_at", 128),
            ] {
                if let Some(s) = item[src].as_str() {
                    row[key] = json!(
                        s.split_whitespace()
                            .collect::<Vec<_>>()
                            .join(" ")
                            .chars()
                            .take(limit)
                            .collect::<String>()
                    )
                }
            }
            for k in ["rerank_score", "authority"] {
                if item[k].is_number() {
                    row[k] = item[k].clone()
                }
            }
            size += row.to_string().len();
            if size > 128 << 10 {
                break;
            }
            results.push(row);
            if results.len() == 10 {
                break;
            }
        }
        Ok(json!({"provider":"deepseek_search","results":results,"request_id":id}))
    }
}
#[async_trait]
impl Tool for WebSearch {
    async fn invoke(&self, ctx: &ToolContext<'_>) -> ToolResult {
        let Some(search) = &self.0 else {
            return ToolResult::error(
                "联网搜索未配置，请在设置中填写 DeepSeek API Key 或选择已配置模型的内置搜索",
            );
        };
        let task = async {
            match search {
                Backend::Native(provider) => {
                    tokio::time::timeout(Duration::from_secs(20), provider.run(&ctx.call.arguments))
                        .await
                        .unwrap_or(Err("search timeout"))
                }
                Backend::Hosted { model, slots } => tokio::time::timeout(
                    Duration::from_secs(120),
                    model_search(model.as_ref(), slots, ctx),
                )
                .await
                .unwrap_or(Err("search timeout")),
            }
        };
        let result = tokio::select! {biased;_=ctx.run.cancel.cancelled()=>Err("cancelled"), result=task=>result};
        result.map_or_else(ToolResult::error, ToolResult::json)
    }
}
async fn model_search(
    model: &dyn Model,
    slots: &Semaphore,
    ctx: &ToolContext<'_>,
) -> Result<Value> {
    let input: Query = serde_json::from_str(&ctx.call.arguments).map_err(|_| "query required")?;
    let query = input.query.trim();
    if !(1..=2000).contains(&query.chars().count()) {
        return Err("query must contain 1 to 2000 Unicode characters");
    }
    let _slot = slots.acquire().await.map_err(|_| "search closed")?;
    let prefix = Prefix {
        hosted: vec![json!({"type":"web_search"})],
        instruction: vec![include_str!("../../assets/model-search.txt").into()],
        ..Default::default()
    };
    let mut scope = ctx.run.scope.clone();
    scope.agent = "web_search".into();
    let key = scope
        .cache_key(&model.route().model)
        .map_err(|_| "invalid search context")?;
    let request = Request {
        route: model.route(),
        prefix: &prefix,
        cache_key: &key,
        history: vec![Message {
            role: Role::User,
            blocks: vec![Content::Text(query.into()).into()],
        }],
        tail: Default::default(),
        purpose: Purpose::Generate,
        max_output_tokens: None,
    };
    let result = model
        .generate(&request, &mut |_| Ok(()))
        .await
        .map_err(|_| "search model request failed")?;
    if result.finish != Finish::Answer {
        return Err("search model did not complete its answer");
    }
    let mut answer = String::new();
    let mut sources = vec![];
    let mut seen = HashSet::new();
    for block in result.blocks {
        match block.content {
            Content::Text(t) => answer.push_str(&t),
            Content::SourceNote(note) => {
                if let Some(items) = note
                    .strip_prefix(tuka_runtime::SEARCH_SOURCES_PREFIX)
                    .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
                {
                    for item in items {
                        if let Some(url) = item["url"].as_str()
                            && seen.insert(url.to_owned())
                        {
                            let mut src = json!({"url":url});
                            if item["title"].is_string() {
                                src["title"] = item["title"].clone();
                            }
                            sources.push(src)
                        }
                    }
                }
            }
            Content::Call(_) => return Err("search model requested an unsupported client tool"),
            _ => (),
        }
    }
    if answer.trim().is_empty() {
        return Err("search model returned no answer");
    }
    let output = json!({"summary":answer.trim(),"sources":sources});
    if output.to_string().len() > 128 << 10 {
        return Err("search result exceeded output limit");
    }
    Ok(output)
}
