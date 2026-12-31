use super::*;
use std::path::PathBuf;
use tuka_store::queue::projects::Project;
use tuka_tools::{skills::Sources, workspace::ReferenceKind};

pub(super) fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/projects", get(projects).post(create))
        .route(
            "/projects/{project}",
            axum::routing::put(update).delete(delete),
        )
        .route("/workspace", get(context))
        .route("/workspace/git", get(git))
        .route("/workspace/diff", get(diff))
        .route("/workspace/files", get(files))
        .route("/workspace/directories", get(directories))
        .route("/workspace/file", get(file))
}

fn item(p: Project) -> Value {
    json!({"id":p.id,"name":p.name,"roots":p.roots,"updatedAt":view::stamp(p.updated)})
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Selection {
    session_id: String,
    project_id: String,
    q: String,
    limit: usize,
    markdown_only: String,
    repo: String,
    path: String,
    cursor: String,
    w: u32,
    download: u8,
}

async fn git(State(h): App, Query(q): Query<Selection>) -> Reply {
    let reader = h.local.git.as_ref().ok_or(Error::Unsupported)?;
    Ok(Json(reader.view(&h.sources(&q)?, "", None).await?))
}
async fn diff(State(h): App, Query(q): Query<Selection>) -> Reply {
    let reader = h.local.git.as_ref().ok_or(Error::Unsupported)?;
    Ok(Json(
        reader.view(&h.sources(&q)?, &q.repo, Some(&q.path)).await?,
    ))
}

impl Host {
    pub(super) fn terminal_sources(
        &self,
        project_id: String,
        session_id: String,
    ) -> Reply<Sources> {
        self.sources(&Selection {
            session_id,
            project_id,
            ..Default::default()
        })
    }
    fn sources(&self, q: &Selection) -> Reply<Sources> {
        if !q.session_id.is_empty() {
            self.lookup_lane(&q.session_id)?;
            if let Some(binding) = self.runs.queue.workspace(&q.session_id)? {
                if !q.project_id.is_empty() && q.project_id != binding.project {
                    return Err(Error::Conflict.into());
                }
                return Ok(self.live_local().sources.bound_project(&binding.roots)?);
            }
            if !q.project_id.is_empty() {
                return Err(Error::Conflict.into());
            }
        } else if !q.project_id.is_empty() {
            let p = self
                .runs
                .queue
                .project(&q.project_id)?
                .ok_or_else(Failure::missing)?;
            return Ok(self.live_local().sources.bound_project(&p.roots)?);
        }
        Ok(self.live_local().sources.clone())
    }

    pub(super) fn summary(
        &self,
        session: &Session,
        bound_sid: &str,
        connection: &str,
    ) -> Result<Value> {
        let mut summary = if let Some(binding) = self.runs.queue.workspace(bound_sid)? {
            let mut summary = view::summary(session, connection, &binding.roots);
            summary["projectId"] = json!(binding.project);
            summary
        } else {
            view::summary(session, connection, &self.live_local().sources.roots)
        };
        // A subagent shares the workspace only. Its own identity and activity
        // must not be replaced by the parent's sidebar record.
        if session.scope() == &self.runs.queue.scope(bound_sid) {
            let item = self.runs.queue.listing(bound_sid)?;
            summary["title"] = json!(item.title);
            summary["updatedAt"] = json!(view::stamp(item.position.updated_ms));
            summary["pinned"] = json!(item.position.pinned);
            summary["archived"] = json!(item.archived);
            summary["unread"] = json!(item.unread);
            summary["running"] = json!(item.running);
            if !item.source.is_empty() {
                summary["source"] = json!(item.source);
            }
        }
        Ok(summary)
    }
}

async fn projects(State(h): App) -> Reply {
    Ok(Json(
        json!({"projects":h.runs.queue.projects()?.into_iter().map(item).collect::<Vec<_>>()}),
    ))
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectInput {
    #[serde(default)]
    name: String,
    roots: Vec<PathBuf>,
}
fn save(h: &Host, id: Option<&str>, input: ProjectInput) -> Reply {
    if !h.local.managed && !h.headless() {
        return Err(Error::Denied.into());
    }
    if let Some(id) = id
        && h.runs.queue.project(id)?.is_none()
    {
        return Err(Failure::missing());
    }
    let selected = h.live_local().sources.project(&input.roots)?;
    let p = h.runs.queue.save_project(id, &input.name, selected.roots)?;
    Ok(Json(json!({"project":item(p)})))
}
async fn update(State(h): App, Path(id): Path<String>, Json(input): Json<ProjectInput>) -> Reply {
    save(&h, Some(&id), input)
}
async fn create(State(h): App, Json(input): Json<ProjectInput>) -> Reply {
    save(&h, None, input)
}
async fn delete(State(h): App, Path(id): Path<String>) -> Reply {
    if !h.local.managed && !h.headless() {
        return Err(Error::Denied.into());
    }
    if !h.runs.queue.delete_project(&id)? {
        return Err(Failure::missing());
    }
    Ok(Json(json!({"deleted":true})))
}

async fn context(State(h): App, Query(q): Query<Selection>) -> Reply {
    let sources = h.sources(&q)?;
    let frozen = if q.session_id.is_empty() {
        None
    } else {
        h.runs
            .slot(&q.session_id)?
            .current()?
            .map(|a| a.snapshot.context())
    };
    if let Some(ctx) = frozen {
        return Ok(Json(ctx));
    }
    let value = tokio::task::spawn_blocking(move || {
        if !q.session_id.is_empty() {
            let session = h.session(&q.session_id)?;
            if session.prefix().is_some() {
                return Ok(sources.persisted(&session, h.store.as_ref())?.context());
            }
        }
        sources.freeze(None, "").map(|s| s.context())
    })
    .await
    .map_err(|_| Error::Storage)??;
    Ok(Json(value))
}

async fn directories(State(h): App, Query(q): Query<Selection>) -> Reply {
    if !h.local.managed && !h.headless() {
        return Err(Error::Denied.into());
    }
    let sources = h.live_local().sources.clone();
    let page =
        tokio::task::spawn_blocking(move || sources.directories(&q.path, &q.cursor, q.limit))
            .await
            .map_err(|_| Error::Storage)??;
    Ok(Json(page))
}
async fn files(State(h): App, Query(q): Query<Selection>) -> Reply {
    let sources = h.sources(&q)?;
    let markdown = q.markdown_only == "1" || q.markdown_only.eq_ignore_ascii_case("true");
    let files = tokio::task::spawn_blocking(move || sources.files(&q.q, markdown, q.limit))
        .await
        .map_err(|_| Error::Storage)??;
    Ok(Json(json!({"files":files})))
}
async fn file(
    State(h): App,
    Extension(c): Extension<Caller>,
    uri: axum::http::Uri,
    Query(q): Query<Selection>,
    headers: axum::http::HeaderMap,
) -> Reply<Response> {
    let sources = h.sources(&q)?;
    if q.path.is_empty() {
        return Err(Error::Input.into());
    }
    let authenticated = headers.contains_key(header::AUTHORIZATION)
        && !url::form_urlencoded::parse(uri.query().unwrap_or("").as_bytes())
            .any(|(k, _)| k == "token" || k == "ticket");
    let evidence = h.local.controllers.evidence(&q.path);
    if let Some(shot) = &evidence {
        if q.session_id.is_empty() {
            let scope = h
                .runs
                .queue
                .sessions()?
                .into_iter()
                .find(|s| shot.belongs_to(s))
                .ok_or_else(Failure::missing)?;
            let job = h
                .session_tasks(&scope.session)?
                .child(&tuka_runtime::message::TaskId(shot.run.clone()))
                .map_err(|_| Failure::missing())?;
            if job.tool != shot.device.parent() {
                return Err(Failure::missing());
            }
        } else if !shot.belongs_to(&h.runs.queue.scope(&q.session_id)) {
            return Err(Failure::missing());
        }
    }
    // Android uses a normal Authorization header (not manager rights) for both
    // variants. Never extend the scope of query-string credentials or tickets.
    let path = q.path;
    let external_markdown = authenticated && c.manager;
    let requested = std::path::Path::new(&path);
    let kind = ReferenceKind::for_path(requested);
    let referenced = if authenticated
        && h.local.managed
        && sources.desktop
        && evidence.is_none()
        && !q.session_id.is_empty()
        && (path.starts_with("~/") || requested.is_absolute())
        && !sources.roots.iter().any(|root| requested.starts_with(root))
        && kind.is_some()
        && !(external_markdown && requested.is_absolute() && kind == Some(ReferenceKind::Markdown))
    {
        // Do the history lookup outside the decoder permit and the async executor.
        let sid = q.session_id;
        let target = path.clone();
        tokio::task::spawn_blocking(move || h.references_file(&sid, &target))
            .await
            .map_err(|_| Error::Storage)??
    } else {
        false
    };
    media::workspace_file(
        move || match evidence {
            Some(shot) => shot.read(),
            None if referenced => sources.referenced_file(&path),
            None => sources.preview_file(&path, external_markdown),
        },
        q.w,
        q.download == 1,
        headers,
    )
    .await
}

impl Host {
    fn references_file(&self, sid: &str, target: &str) -> Result<bool> {
        use tuka_runtime::{
            Change,
            message::{Content, Role},
        };
        let after = self
            .runs
            .queue
            .inherited(sid)?
            .map_or(0, |fork| fork.boundary as u64);
        let scope = self.runs.queue.scope(sid);
        self.store.any_after(&scope, after, |entry| {
            let message = match &entry.change {
                Change::Model { message, .. } => message,
                Change::Saved(record)
                    if record.visible
                        && !record.input
                        && record.snapshot.is_none()
                        && record.checkpoint.is_none() =>
                {
                    let Some(message) = record.message.as_ref() else {
                        return false;
                    };
                    message
                }
                _ => return false,
            };
            message.role == Role::Assistant && message.blocks.iter().any(|block| {
                matches!(&block.content, Content::Text(text) if links_file(text, target))
            })
        })
    }
}

/// Compare the actual Markdown destination, never a substring, caption, code
/// example, tool result or client-supplied user message. Android decodes once.
fn links_file(markdown: &str, target: &str) -> bool {
    use pulldown_cmark::{Event, Parser, Tag};
    if !markdown.contains('[') {
        return false;
    }
    // Android wraps unquoted local image paths containing spaces in angle brackets.
    let normalized;
    let markdown = if target.contains(' ') && !target.contains(['<', '>', '\r', '\n']) {
        normalized = markdown.replace(&format!("]({target})"), &format!("](<{target}>)"));
        &normalized
    } else {
        markdown
    };
    let image = ReferenceKind::for_path(std::path::Path::new(target)) == Some(ReferenceKind::Image);
    Parser::new(markdown).any(|event| {
        let destination = match event {
            Event::Start(Tag::Link { dest_url, .. }) => dest_url,
            Event::Start(Tag::Image { dest_url, .. }) if image => dest_url,
            _ => return false,
        };
        let mut path = destination.as_ref();
        if path
            .get(..7)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file://"))
        {
            path = &path[7..];
            if cfg!(windows) && path.starts_with('/') && path.as_bytes().get(2) == Some(&b':') {
                path = &path[1..];
            }
        }
        percent_encoding::percent_decode_str(path)
            .decode_utf8()
            .is_ok_and(|decoded| decoded == target)
    })
}

#[cfg(test)]
mod tests;
