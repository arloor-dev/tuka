use super::*;
use tuka_agent::memory::Memory;

#[derive(Deserialize, Default)]
#[serde(default)]
pub(super) struct Filter {
    offset: usize,
    limit: Option<usize>,
    cursor: Option<String>,
    q: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Edit {
    content: Option<String>,
    #[serde(default)]
    expected_revision: String,
}

fn error(e: Error) -> Failure {
    match e {
        Error::Denied => Failure::missing(),
        Error::Conflict => Failure(StatusCode::CONFLICT, "revision_conflict"),
        Error::Input => Failure(StatusCode::BAD_REQUEST, "invalid_request"),
        Error::OutputLimit => Failure(StatusCode::PAYLOAD_TOO_LARGE, "memory_limit"),
        _ => e.into(),
    }
}

impl Host {
    fn memories(&self) -> Reply<Memory> {
        let local = self.live_local();
        if local.notebook.is_some() && !local.permissions.memory {
            return Err(Failure(StatusCode::SERVICE_UNAVAILABLE, "unavailable"));
        }
        Ok(
            Memory::new(&self.runs.queue.scope("notes"), self.store.clone())
                .with_directory(local.notebook, local.permissions.memory),
        )
    }
    fn edit_note(&self, path: &str, expected: &str, content: Option<&str>) -> Reply {
        let m = self.memories()?;
        if !self.live_local().permissions.memory {
            return Err(Error::Denied.into());
        }
        let v = m.edit(path, expected, content).map_err(error)?;
        Ok(Json(v))
    }
}

pub(super) async fn catalog(State(h): App, Query(q): Query<Filter>) -> Reply {
    let m = h.memories()?;
    let data = if q.cursor.is_some() || q.limit.is_some() {
        m.page(
            q.cursor.as_deref().unwrap_or_default(),
            q.limit.unwrap_or_default(),
        )
    } else {
        m.list()
    };
    Ok(Json(data.map_err(error)?))
}
pub(super) async fn search(State(h): App, Query(q): Query<Filter>) -> Reply {
    Ok(Json(h.memories()?.search(&q.q).map_err(error)?))
}
pub(super) async fn read(
    State(h): App,
    Path(path): Path<String>,
    Query(q): Query<Filter>,
) -> Reply {
    Ok(Json(
        h.memories()?
            .read(&path, q.offset, q.limit.unwrap_or_default())
            .map_err(error)?,
    ))
}
pub(super) async fn write(
    State(h): App,
    Path(path): Path<String>,
    Json(input): Json<Edit>,
) -> Reply {
    let content = input.content.ok_or(Error::Input)?;
    h.edit_note(&path, &input.expected_revision, Some(&content))
}
pub(super) async fn delete(
    State(h): App,
    Path(path): Path<String>,
    Json(input): Json<Edit>,
) -> Reply<StatusCode> {
    let _ = h.edit_note(&path, &input.expected_revision, None)?;
    Ok(StatusCode::NO_CONTENT)
}
