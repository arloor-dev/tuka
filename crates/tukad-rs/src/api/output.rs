//! Session-owned command output. Cursor positions always count original
//! bytes, including on logs with invalid UTF-8 or ANSI sequences.
use super::*;
mod source;
use source::Source;
use tuka_agent::tasks::TaskOutput;
use tuka_runtime::message::TaskId;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Options {
    stream: String,
    invocation_id: String,
    call_id: String,
    cursor: Option<u64>,
    before: Option<u64>,
    limit: usize,
    align_line: Option<String>,
    strip_ansi: Option<String>,
    max_bytes: Option<usize>,
}
fn flag(raw: Option<&str>) -> Result<bool> {
    match raw {
        Some("1" | "true") => Ok(true),
        None | Some("0" | "false") => Ok(false),
        _ => Err(Error::Input),
    }
}

fn load(h: &Host, sid: &str, id: String, q: &Options) -> Reply<TaskOutput> {
    let out = h
        .profile(sid)?
        .tasks
        .output(&TaskId(id), &q.stream)
        .map_err(|e| {
            if e == Error::Denied {
                Failure::missing()
            } else {
                e.into()
            }
        })?;
    if out.view.output_expired {
        return Err(Failure(StatusCode::GONE, "output_expired"));
    }
    Ok(out)
}

pub(super) async fn raw(
    State(h): App,
    Path((sid, id)): Path<(String, String)>,
    Query(q): Query<Options>,
) -> Reply<Response> {
    let strip = flag(q.strip_ansi.as_deref())?;
    let mut out = load(&h, &sid, id, &q)?;
    if out.view.tool != "shell" || q.max_bytes.is_some_and(|n| n == 0 || n > 32 << 20) {
        return Err(Error::Input.into());
    }
    let source = Source::open(&mut out, h.store.task_logs(), q.stream == "stderr")?;
    let start = source.spans[0].from;
    let expired = source.expired;
    let truncated = source.truncated;
    let body = source.body(strip, q.max_bytes);
    Ok((
        [
            ("content-type", "text/plain; charset=utf-8".to_string()),
            ("cache-control", "no-store".to_string()),
            ("x-tuka-total-bytes", out.total.to_string()),
            ("x-tuka-from-bytes", start.to_string()),
            ("x-tuka-log-truncated", truncated.to_string()),
            ("x-tuka-logs-expired", expired.to_string()),
        ],
        body,
    )
        .into_response())
}

pub(super) async fn page(
    State(h): App,
    Path((sid, id)): Path<(String, String)>,
    Query(q): Query<Options>,
) -> Reply {
    let out = load(&h, &sid, id, &q)?;
    render(&h, out, q)
}
pub(super) async fn inline(
    State(h): App,
    Path(sid): Path<String>,
    Query(q): Query<Options>,
) -> Reply {
    let run = q.invocation_id.trim();
    let call = q.call_id.trim();
    if run.is_empty() || call.is_empty() || run.len() > 256 || call.len() > 256 || q.limit > 65536 {
        return Err(Error::Input.into());
    }
    let (out, promoted) = h
        .profile(&sid)?
        .tasks
        .inline_output(run, call, &q.stream)
        .map_err(|e| {
            if e == Error::Denied {
                Failure::missing()
            } else {
                e.into()
            }
        })?;
    let Json(mut page) = render(&h, out, q)?;
    page["promoted"] = json!(promoted);
    Ok(Json(page))
}

fn render(h: &Host, mut out: TaskOutput, q: Options) -> Reply {
    let align = flag(q.align_line.as_deref())?;
    if out.view.tool != "shell" {
        if q.cursor.is_some() || q.before.is_some() || q.limit != 0 || align {
            return Err(Error::Input.into());
        }
        return Ok(Json(json!({"task":out.view,"result":out.result})));
    }
    let limit = if q.limit == 0 { 4096 } else { q.limit };
    let total = out.total;
    let mut source = Source::open(&mut out, h.store.task_logs(), q.stream == "stderr")?;
    let base = source.spans[0].from;
    if !(4..=262144).contains(&limit)
        || q.cursor.is_some() && q.before.is_some()
        || q.cursor.is_some_and(|n| n > total)
        || q.before.is_some_and(|n| n <= base || n > total)
    {
        return Err(Error::Input.into());
    }
    let last = source.spans[source.spans.len() - 1];
    let span = if let Some(cursor) = q.cursor {
        source
            .spans
            .iter()
            .copied()
            .find(|s| cursor < s.end)
            .unwrap_or(last)
    } else if let Some(before) = q.before {
        source
            .spans
            .iter()
            .rev()
            .copied()
            .find(|s| s.from < before)
            .ok_or(Error::Input)?
    } else {
        last
    };
    let (mut from, end, mut gap) = if let Some(cursor) = q.cursor {
        let from = cursor.max(span.from);
        (
            from,
            span.end.min(from.saturating_add(limit as u64)),
            from != cursor || span.end < total && span.end - from < limit as u64,
        )
    } else {
        let end = q.before.unwrap_or(total).min(span.end);
        (
            span.from.max(end.saturating_sub(limit as u64)),
            end,
            q.before.is_some_and(|b| b != end)
                || span.from > base && end - span.from < limit as u64,
        )
    };
    let bytes = source
        .read(span, from, (end - from + (span.end - end).min(3)) as usize)
        .map_err(|_| Error::Storage)?;
    let mut start = 0;
    let bound = (end - from) as usize;
    if align
        && from > base
        && let Some(i) = bytes[..bound.min(4096.min(limit / 4))]
            .iter()
            .position(|b| *b == b'\n')
        && i + 1 < bound
    {
        start = i + 1
    }
    if from > 0 {
        while start < bound && bytes[start] & 0xc0 == 0x80 {
            start += 1;
            gap = true
        }
    }
    let mut n = start;
    while n < bound {
        let width = match bytes[n] {
            0xc2..=0xdf => 2,
            0xe0..=0xef => 3,
            0xf0..=0xf4 => 4,
            _ => 1,
        };
        if width > 1 && n + width > bound {
            if let Ok(_) = std::str::from_utf8(&bytes[n..bytes.len().min(n + width)]) {
                break;
            }
            if out.view.finished_at.is_none()
                && span.end == total
                && std::str::from_utf8(&bytes[n..]).is_err_and(|e| e.error_len().is_none())
            {
                break;
            }
        }
        n += 1;
    }
    let next = from + n as u64;
    if q.before.is_some() && (next != end || n == start) {
        return Err(Error::Input.into());
    }
    from += start as u64;
    let text = String::from_utf8_lossy(&bytes[start..n]).replace(
        |c: char| c.is_control() && !matches!(c, '\n' | '\r' | '\t' | '\x1b'),
        "\u{fffd}",
    );
    let mut page = json!({"task":out.view,"from":from,"next":next,"availableFrom":base,"totalBytes":total,
        "text":text,"gap":gap,"truncated":base>0||next<total||source.spans.len()>1});
    if source.truncated {
        page["logTruncated"] = json!(true)
    }
    if source.expired {
        page["logsExpired"] = json!(true)
    }
    Ok(Json(page))
}
