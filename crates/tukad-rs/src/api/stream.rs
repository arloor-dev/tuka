use super::*;
use axum::response::sse::{Event, KeepAlive, Sse};
use std::{convert::Infallible, time::Duration};

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Position {
    boot_id: String,
    run_id: String,
    cursor: u64,
}

fn frame(kind: &str, data: &Value) -> std::result::Result<Event, Infallible> {
    Ok(Event::default().event(kind).data(data.to_string()))
}
fn sse(
    s: impl futures_util::Stream<Item = std::result::Result<Event, Infallible>> + Send + 'static,
) -> Response {
    Sse::new(s)
        .keep_alive(
            KeepAlive::new()
                .interval(Duration::from_secs(20))
                .text("ping"),
        )
        .into_response()
}
pub(super) async fn global(State(h): App, Extension(c): Extension<Caller>) -> Response {
    let mut updates = h.updates.subscribe();
    sse(async_stream::stream! {
        yield frame("feishu_status",&json!({"type":"feishu_status","timestamp":view::stamp(tuka_store::queue::now_ms()),"payload":h.feishu_status()}));
        loop{
            let next=tokio::select!{biased;_=h.shutdown.cancelled()=>break,v=updates.recv()=>v};
            // Disconnect slow subscribers so the next connection repairs its
            // initial snapshot instead of silently missing invalidations.
            let Ok(item)=next else{break};
            if !c.local&&matches!(item.kind,"remote_status"|"oauth_callback"|"mcp_servers_changed"|"weixin_login_updated"|"weixin_status"){continue}
            yield frame(item.kind,&json!({"type":item.kind,"timestamp":view::stamp(tuka_store::queue::now_ms()),"payload":item.value}));
        }
    })
}
impl Host {
    fn page(&self, sid: &str, pos: &Position, local: bool) -> Reply<Value> {
        let lane = self.lookup_lane(sid)?;
        let slot = self.slot(sid)?;
        let mut page = slot
            .tape
            .page(&lane, &pos.run_id, &self.boot, &pos.boot_id, pos.cursor)?;
        if let Some(events) = page["events"].as_array_mut() {
            images::local_dimensions(&self.store, events);
        }
        if !local && let Some(events) = page["events"].as_array_mut() {
            for event in events {
                view::hide_work_paths(event)
            }
        }
        if page["resetRequired"] != true {
            page["earlyToolResults"] = json!([]);
            page["pendingSteers"] = json!([]);
            if lane.active.as_ref().is_some_and(|f| f.run.0 == pos.run_id) {
                page["pendingSteers"] = json!(
                    slot.current()?
                        .map(|p| p.steering.pending())
                        .transpose()?
                        .unwrap_or_default()
                );
            }
            page["pendingQuestion"] = if lane.question().is_some() {
                json!(
                    view::question(&self.session(sid)?).filter(|q| q["invocationId"] == pos.run_id)
                )
            } else {
                Value::Null
            };
        }
        Ok(page)
    }
}
pub(super) async fn page(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Query(pos): Query<Position>,
) -> Reply {
    Ok(Json(h.page(&sid, &pos, caller.local)?))
}
pub(super) async fn live(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Path(sid): Path<String>,
    Query(pos): Query<Position>,
) -> Reply<Response> {
    stream(h, sid, pos, caller.local, None)
}
fn stream(
    h: Arc<Host>,
    sid: String,
    mut pos: Position,
    local: bool,
    legacy: Option<(bool, String, String)>,
) -> Reply<Response> {
    let tape = h.slot(&sid)?.tape.clone();
    let mut updates = tape.subscribe();
    Ok(sse(async_stream::stream! {
        let mut announced=false;
        let mut title_pending=legacy.as_ref().is_some_and(|(new,..)|*new);
        let mut committed=false;
        loop{
            updates.borrow_and_update();
            let Ok(mut page)=h.page(&sid,&pos,local)else{yield frame("error",&json!({"code":"unavailable"}));break};
            if page["resetRequired"]==true{
                yield frame("reset",&page);
                break
            }
            if !announced{
                announced=true;
                let mut session=json!({"runId":pos.run_id,"sessionId":sid,"bootId":h.boot,"historyEpoch":page["historyEpoch"]});
                if let Some((is_new,title,model))=&legacy{
                    session["isNew"]=json!(is_new);
                    session["title"]=json!(title);
                    session["model"]=json!(model);
                }
                yield frame("session",&session);
            }
            if title_pending && let Some(title)=tape.title(&pos.run_id){
                title_pending=false;
                yield frame("session",&json!({"sessionId":sid,"title":title,"isNew":false}));
            }
            if !committed && !page["eventId"].is_null(){
                committed=true;
                yield frame("input_committed",&json!({"runId":pos.run_id,"eventId":page["eventId"],"revision":page["revision"]}));
            }
            if let Some(events)=page["events"].as_array(){
                for event in events{yield frame("event",event)}
            }
            pos.cursor=page["nextCursor"].as_u64().unwrap_or(pos.cursor);
            if page["hasMore"]==true{continue}
            if page["running"]!=true{
                page["events"]=json!([]);
                let kind=if page["status"]=="error"||page["status"]=="needs_review"{"error"}else{"done"};
                if legacy.is_some(){
                    if !page["error"].is_null(){
                        yield frame("error",&page["error"]);
                        break
                    }
                    page["sessionId"]=json!(sid);
                }
                yield frame(kind,&page);
                break
            }
            yield frame("cursor",&json!({"nextCursor":pos.cursor,"revision":page["revision"],"earlyToolResults":page["earlyToolResults"],
                "pendingSteers":page["pendingSteers"],"pendingQuestion":page["pendingQuestion"]}));
            tokio::select!{biased;_=h.shutdown.cancelled()=>break,r=updates.changed()=>if r.is_err(){break}}
        }
    }))
}
pub(super) async fn legacy(
    State(h): App,
    Extension(caller): Extension<Caller>,
    Json(input): Json<Value>,
) -> Reply<Response> {
    let new = input["sessionId"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .is_empty();
    let title = tuka_store::queue::catalog::input_title(
        input["message"].as_str().unwrap_or_default(),
        input["files"].as_array().is_some_and(|v| !v.is_empty()),
    );
    let receipt = h.admit(input, true, &caller).await?;
    let title = if new {
        title
    } else {
        h.queue.title(&receipt.session_id)?
    };
    let slot = h.slot(&receipt.session_id)?;
    let mut updates = slot.tape.subscribe();
    h.start_legacy(&receipt.session_id, slot.clone(), &receipt.run_id)?;
    loop {
        updates.borrow_and_update();
        let lane = h.queue.lane(&receipt.session_id)?;
        if slot.tape.matches(&receipt.run_id)
            || lane
                .active
                .as_ref()
                .is_none_or(|f| f.run.0 != receipt.run_id)
        {
            let pos = Position {
                run_id: receipt.run_id,
                boot_id: h.boot.clone(),
                cursor: 0,
            };
            let model = h.connection_name(&receipt.session_id)?;
            return stream(
                h,
                receipt.session_id,
                pos,
                caller.local,
                Some((new, title, model)),
            );
        }
        tokio::select! {biased;_=h.shutdown.cancelled()=>return Err(Error::Cancelled.into()),r=updates.changed()=>r.map_err(|_|Error::Storage)?}
    }
}
