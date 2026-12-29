use super::*;
use axum::extract::RawQuery;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use std::fmt::Write;
use tuka_store::queue::catalog::{self, Navigation, Position};

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Filter {
    q: String,
    project_id: Option<String>,
    limit: Option<usize>,
    cursor: String,
    pinned: Option<bool>,
    archived: bool,
    unread: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Cursor {
    updated_at: DateTime<Utc>,
    id: String,
    #[serde(default)]
    pinned: bool,
}
fn decode(raw: &str) -> Result<Position> {
    if raw.len() > 512 {
        return Err(Error::Input);
    }
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| Error::Input)?;
    let cursor: Cursor = serde_json::from_slice(&bytes).map_err(|_| Error::Input)?;
    if cursor.id.is_empty()
        || cursor.id.len() > 128
        || !cursor
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(Error::Input);
    }
    Ok(Position {
        pinned: cursor.pinned,
        updated_ms: cursor
            .updated_at
            .timestamp_millis()
            .try_into()
            .map_err(|_| Error::Input)?,
        id: cursor.id,
    })
}

pub(super) async fn list(State(h): App, RawQuery(raw): RawQuery, Query(q): Query<Filter>) -> Reply {
    let legacy = raw.is_none_or(|v| v.is_empty());
    let limit = q.limit.unwrap_or(20);
    let after = if q.cursor.trim().is_empty() {
        None
    } else {
        Some(decode(q.cursor.trim())?)
    };
    let mut page = h.runs.queue.list(catalog::Query {
        project_id: q.project_id,
        legacy,
        title: q.q,
        after,
        limit,
        pinned: q.pinned,
        archived: q.archived,
        unread: q.unread,
    })?;
    let more = !legacy && page.len() > limit;
    let mut cursor = String::new();
    if more {
        page.truncate(limit);
        let p = &page.last().ok_or(Error::Input)?.position;
        let payload = json!({"updatedAt":view::stamp(p.updated_ms),"id":p.id,"pinned":p.pinned});
        cursor = URL_SAFE_NO_PAD.encode(payload.to_string());
    }
    let items=page.into_iter().map(|item|{
        let mut v=json!({"id":item.position.id,"model":item.connection.as_ref().unwrap_or(&h.profiles().default),"title":item.title,"running":item.running,"updatedAt":view::stamp(item.position.updated_ms)});
        if !item.source.is_empty(){v["source"]=json!(item.source)}
        if !item.project_id.is_empty(){v["projectId"]=json!(item.project_id)}
        if !legacy {
            v["pinned"]=json!(item.position.pinned);
            v["archived"]=json!(item.archived);
            v["unread"]=json!(item.unread);
        }
        v
    }).collect::<Vec<_>>();
    Ok(Json(if legacy {
        json!({"sessions":items})
    } else {
        json!({"sessions":items,"hasMore":more,"nextCursor":cursor})
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Rename {
    title: String,
}
pub(super) async fn rename(
    State(h): App,
    Path(sid): Path<String>,
    Json(input): Json<Rename>,
) -> Reply {
    h.lookup_lane(&sid)?;
    let title = h.runs.queue.rename(&sid, &input.title)?;
    h.runs.publish(
        "session_title_updated",
        json!({"sessionId":sid,"title":title}),
    );
    let summary = h.summary(&h.session(&sid)?, &sid, &h.connection_name(&sid)?)?;
    Ok(Json(json!({"session":summary})))
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Patch {
    pinned: Option<bool>,
    archived: Option<bool>,
    unread: Option<bool>,
    read_through: Option<DateTime<Utc>>,
}
pub(super) async fn navigate(
    State(h): App,
    Path(sid): Path<String>,
    Json(input): Json<Patch>,
) -> Reply<StatusCode> {
    h.lookup_lane(&sid)?;
    let changed = h.runs.queue.navigate(
        &sid,
        Navigation {
            pinned: input.pinned,
            archived: input.archived,
            unread: input.unread,
            read_through: input.read_through.map(|d| d.timestamp_millis()),
        },
    )?;
    // Refresh only lists. Reloading history would send readThrough again.
    if changed {
        let parent = h.runs.queue.inherited(&sid)?.map(|f| f.parent_session_id);
        h.runs.publish(
            "session_navigation_updated",
            json!({"sessionId":sid,"parentSessionId":parent}),
        );
    }
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn export(
    State(h): App,
    Path(sid): Path<String>,
    Query(filter): Query<sessions::Filter>,
) -> Reply<Response> {
    h.lookup_lane(&sid)?;
    let mut md = format!("# {}\n\n", h.runs.queue.title(&sid)?);
    let skip = if filter.include_inherited == 1 {
        0
    } else {
        h.runs
            .queue
            .inherited(&sid)?
            .map_or(0, |fork| fork.boundary)
    };
    for event in h
        .session(&sid)?
        .entries()
        .iter()
        .skip(skip)
        .filter_map(view::event)
    {
        let Some(parts) = event["parts"].as_array() else {
            continue;
        };
        let mut body = String::new();
        let mut author = if event["author"] == "user" {
            "用户"
        } else {
            "Tuka"
        };
        for part in parts {
            let text = part["text"].as_str().unwrap_or_default();
            let name = part["name"].as_str().unwrap_or_default();
            let block = match part["type"].as_str() {
                Some("text") => writeln!(&mut body, "{text}\n"),
                Some("thinking") => writeln!(
                    &mut body,
                    "<details><summary>思考过程</summary>\n\n{text}\n\n</details>\n"
                ),
                Some("tool_call") => writeln!(&mut body, "> 调用工具 `{name}`\n"),
                Some("tool_result") if name == "ask_user" => {
                    author = "用户";
                    let result = &part["result"];
                    if let Some(answers) = result["answers"].as_array() {
                        for answer in answers {
                            let question = answer["question"].as_str().unwrap_or_default();
                            let custom = answer
                                .get("custom_text")
                                .or_else(|| answer.get("customText"));
                            let reply = answer["selected"]
                                .as_array()
                                .into_iter()
                                .flatten()
                                .chain(custom)
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join("、");
                            writeln!(&mut body, "> {question}\n\n{reply}\n")
                                .map_err(|_| Error::Storage)?;
                        }
                    }
                    continue;
                }
                Some("image" | "file") => {
                    let image = part["type"] == "image";
                    let name = if name.is_empty() {
                        if image { "图片" } else { "附件" }
                    } else {
                        name
                    };
                    let label = name
                        .replace('\\', "\\\\")
                        .replace('[', "\\[")
                        .replace(']', "\\]");
                    if let Some(url) = part["url"].as_str() {
                        writeln!(
                            &mut body,
                            "{}[{label}]({url})\n",
                            if image { "!" } else { "" }
                        )
                    } else {
                        writeln!(&mut body, "{label}\n")
                    }
                }
                _ => continue,
            };
            block.map_err(|_| Error::Storage)?;
        }
        if !body.trim().is_empty() {
            write!(&mut md, "## {author}\n\n{body}").map_err(|_| Error::Storage)?;
        }
    }
    Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], md).into_response())
}
