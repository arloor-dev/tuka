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
    let mut page = h.queue.list(catalog::Query {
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
    let title = h.queue.rename(&sid, &input.title)?;
    h.publish(
        "session_title_updated",
        json!({"sessionId":sid,"title":title}),
    );
    let mut summary = h.summary(&h.session(&sid)?, &sid, &h.connection_name(&sid)?)?;
    summary["title"] = json!(title);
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
    h.queue.navigate(
        &sid,
        Navigation {
            pinned: input.pinned,
            archived: input.archived,
            unread: input.unread,
            read_through: input.read_through.map(|d| d.timestamp_millis()),
        },
    )?;
    // Navigation changes only the sidebar. A session_updated notification
    // replays history, which makes the desktop send readThrough again.
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn export(State(h): App, Path(sid): Path<String>) -> Reply<Response> {
    h.lookup_lane(&sid)?;
    let mut md = format!("# {}\n\n", h.queue.title(&sid)?);
    for event in h.session(&sid)?.entries().iter().filter_map(view::event) {
        let Some(parts) = event["parts"].as_array() else {
            continue;
        };
        md.push_str(if event["author"] == "user" {
            "## 用户\n\n"
        } else {
            "## Tuka\n\n"
        });
        for part in parts {
            let text = part["text"].as_str().unwrap_or_default();
            let name = part["name"].as_str().unwrap_or_default();
            let block = match part["type"].as_str() {
                Some("text") => writeln!(&mut md, "{text}\n"),
                Some("thinking") => writeln!(
                    &mut md,
                    "<details><summary>思考过程</summary>\n\n{text}\n\n</details>\n"
                ),
                Some("tool_call") => writeln!(&mut md, "> 调用工具: `{name}`\n"),
                Some("image") => writeln!(
                    &mut md,
                    "![{name}]({})\n",
                    part["url"].as_str().unwrap_or_default()
                ),
                _ => continue,
            };
            block.map_err(|_| Error::Storage)?;
        }
    }
    Ok(([(header::CONTENT_TYPE, "text/markdown; charset=utf-8")], md).into_response())
}
