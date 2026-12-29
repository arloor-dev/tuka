use super::*;
use tuka_tools::control::Device;

pub(super) async fn runs(State(h): App) -> Reply {
    let registry = h
        .local
        .controllers
        .runs()
        .ok_or(Failure(StatusCode::SERVICE_UNAVAILABLE, "unavailable"))?;
    let mut snapshot = registry.snapshot("local");
    if let Some(connected) = h.local.controllers.bridge_connected() {
        snapshot["browserBridgeConnected"] = json!(connected)
    }
    Ok(Json(snapshot))
}
pub(super) async fn browser(
    State(h): App,
    Extension(c): Extension<Caller>,
    Json(input): Json<Value>,
) -> Reply {
    task(h, c, Device::Browser, input).await
}
pub(super) async fn computer(
    State(h): App,
    Extension(c): Extension<Caller>,
    Json(input): Json<Value>,
) -> Reply {
    task(h, c, Device::Computer, input).await
}
async fn task(h: Arc<Host>, caller: Caller, device: Device, mut input: Value) -> Reply {
    let invalid = Failure(StatusCode::BAD_REQUEST, "invalid_request");
    let unavailable = || Failure(StatusCode::SERVICE_UNAVAILABLE, "unavailable");
    if !input["task"]
        .as_str()
        .is_some_and(|s| (1..=8000).contains(&s.trim().chars().count()))
        || (input["require_live"] == true
            && input["profile"]
                .as_str()
                .is_some_and(|s| !s.trim().is_empty()))
    {
        return Err(invalid);
    }
    if !h.local.controllers.supports(device) {
        return Err(unavailable());
    }
    let profiles = h.profiles();
    let model = input
        .as_object_mut()
        .ok_or(invalid)?
        .remove("model")
        .unwrap_or_else(|| json!(""));
    let model = model
        .as_str()
        .ok_or(Failure(StatusCode::BAD_REQUEST, "invalid_request"))?
        .trim();
    let mut selection = profiles
        .select(if model.is_empty() {
            &profiles.default
        } else {
            model
        })
        .map_err(|_| unavailable())?;
    if !model.is_empty() {
        selection.local.computer = None;
        selection.local.browser = None;
    }
    let _permit = h
        .runs
        .shared
        .capacity
        .try_acquire()
        .map_err(|_| Failure(StatusCode::TOO_MANY_REQUESTS, "busy"))?;
    let cancel = caller.lease.map_or_else(
        || h.runs.shared.shutdown.child_token(),
        |lease| lease.cancel.child_token(),
    );
    let _guard = cancel.clone().drop_guard();
    let body = tuka_agent::control_task(
        &selection.local,
        selection.model,
        h.store.clone(),
        device,
        &input,
        cancel,
    )
    .await
    .map_err(|err| match err {
        Error::Input => Failure(StatusCode::BAD_REQUEST, "invalid_request"),
        Error::Unsupported => unavailable(),
        other => other.into(),
    })?;
    Ok(Json(body))
}
