use super::*;
use crate::remote::Lease;
use axum::{
    body::Body,
    http::{HeaderValue, Method},
};
use futures_util::StreamExt;

#[derive(Clone)]
pub(super) enum Source {
    Local,
    Lan,
    // Only constructed after the inner TLS handshake.
    Tunnel(Arc<str>),
}
#[derive(Clone)]
pub(super) struct Caller {
    pub local: bool,
    pub manager: bool,
    pub mcp: bool,
    pub lease: Option<Lease>,
    pub paired: bool,
    pub lan: bool,
}
impl Caller {
    pub fn direct(&self) -> bool {
        self.manager && !self.local
    }
    pub fn manages_product(&self, h: &Host) -> bool {
        self.manager && h.profiles().settings.is_some()
    }
    pub fn shares_lan(&self, h: &Host) -> bool {
        self.manages_product(h) && (self.local && h.local.managed || self.lan)
    }
    fn check(&self, path: &str, h: &Host) -> bool {
        let path = path.strip_prefix("/api/chat").unwrap_or(path);
        if path.starts_with("/mcp/") {
            return self.local && self.mcp;
        }
        if path == "/remote/token/reveal"
            || path.starts_with("/remote/devices")
            || path.ends_with("/artifacts/restore")
        {
            return self.local && h.local.managed;
        }
        if path == "/remote/token/rotate" {
            return self.shares_lan(h);
        }
        if path.starts_with("/remote/")
            || path.starts_with("/weixin/")
            || path.starts_with("/auth/openai/")
            || path == "/instance/restart"
        {
            return self.manages_product(h);
        }
        if path.starts_with("/terminals")
            || matches!(
                path,
                "/workspace/directories" | "/settings/models" | "/settings/opencode-go/usage"
            )
        {
            return self.manager;
        }
        true
    }
}
fn authorized(h: &Host, req: &Request, source: Source) -> Reply<Caller> {
    let remote = !matches!(source, Source::Local);
    // The primary headless listener has no local administrator scope.
    let client = remote || h.headless();
    let mut auth = req.headers().get_all(header::AUTHORIZATION).iter();
    let invalid = || Failure(StatusCode::UNAUTHORIZED, "unauthorized");
    let mut parts = auth
        .next()
        .map(|v| v.to_str().map_err(|_| invalid()))
        .transpose()?
        .unwrap_or_default()
        .split_whitespace();
    let scheme = parts.next().unwrap_or("");
    let token = parts.next().unwrap_or("");
    if auth.next().is_some() || parts.next().is_some() || (!scheme.is_empty() && token.is_empty()) {
        return Err(invalid());
    }
    let mut users = req.headers().get_all("x-tuka-user-id").iter();
    let user = users
        .next()
        .map(|s| s.to_str().map(str::trim).map_err(|_| Error::Denied))
        .transpose()?;
    if users.next().is_some() || !matches!(user, None | Some("" | "local")) {
        return Err(Error::Denied.into());
    }
    let plain = user.is_none()
        && !url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
            .any(|(k, _)| k == "token" || k == "ticket");
    if let Source::Tunnel(pin) = source {
        if !plain || scheme != "Bearer" || token.len() != 197 {
            return Err(invalid());
        }
        let profiles = h.profiles();
        let settings = profiles.settings.as_ref().ok_or_else(invalid)?;
        let label = req
            .headers()
            .get("x-tuka-client")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let lease = h
            .remote
            .device(&settings.dir, &pin, token, label)
            .map_err(|_| invalid())?;
        return Ok(Caller {
            local: false,
            manager: true,
            mcp: h.local.permissions.mcp,
            paired: true,
            lan: false,
            lease: Some(lease),
        });
    }
    let (key, lease) = if remote {
        let (key, lease) = h.remote.credential().ok_or_else(invalid)?;
        (key, Some(lease))
    } else {
        (h.secret, h.remote.primary.clone())
    };
    if scheme.is_empty() {
        let path = req.uri().path();
        if !matches!(req.method(), &Method::GET | &Method::HEAD)
            || !(path.starts_with("/api/chat/media/")
                || matches!(path, "/api/chat/workspace/file" | "/api/chat/image_proxy"))
        {
            return Err(invalid());
        }
        let query = url::form_urlencoded::parse(req.uri().query().unwrap_or("").as_bytes());
        let value = |key: &str| {
            query
                .clone()
                .find(|(k, _)| k == key)
                .map(|(_, v)| v)
                .unwrap_or_default()
        };
        let ticket = value("ticket");
        let allowed = if !ticket.trim().is_empty() {
            media::valid_ticket(&key, &h.ticket_salt, ticket.trim())
        } else {
            let raw = value("token");
            !raw.trim().is_empty()
                && bool::from(key.ct_eq(Sha256::digest(raw.trim().as_bytes()).as_slice()))
        };
        if !allowed {
            return Err(invalid());
        }
        return Ok(Caller {
            local: !client,
            manager: false,
            mcp: false,
            paired: false,
            lan: remote,
            lease,
        });
    }
    if !bool::from(key.ct_eq(Sha256::digest(token.as_bytes()).as_slice())) {
        return Err(invalid());
    }
    let manager = if client && plain && scheme.eq_ignore_ascii_case("Tuka-Instance") {
        true
    } else if scheme.eq_ignore_ascii_case("Bearer") {
        !client
    } else {
        return Err(invalid());
    };
    Ok(Caller {
        local: !client,
        manager,
        mcp: h.local.permissions.mcp && plain,
        lease,
        paired: false,
        lan: remote,
    })
}

async fn dispatch(h: Arc<Host>, mut req: Request, remote: Source, next: Next) -> Reply<Response> {
    if req.method() == Method::OPTIONS {
        return Ok(StatusCode::NO_CONTENT.into_response());
    }
    if h.runs.shared.shutdown.is_cancelled() {
        return Err(Failure(StatusCode::SERVICE_UNAVAILABLE, "shutdown"));
    }
    if req.uri().path() == "/healthz" {
        return Ok(next.run(req).await);
    }
    let caller = authorized(&h, &req, remote)?;
    if let Some(v) = req.headers().get("tuka-expected-instance")
        && v != h.instance.as_str()
    {
        return Err(Failure(StatusCode::CONFLICT, "instance_changed"));
    }
    let path = req.uri().path();
    if !caller.check(path, &h) {
        return Err(Failure(StatusCode::FORBIDDEN, "forbidden"));
    }
    let reading = matches!(req.method(), &Method::GET | &Method::HEAD);
    let _write = if !reading && path != "/api/chat/instance/restart" {
        if h.restarting.load(Ordering::Acquire) {
            return Err(Failure(StatusCode::CONFLICT, "instance_busy"));
        }
        Some(
            h.writes
                .try_read()
                .map_err(|_| Failure(StatusCode::CONFLICT, "instance_busy"))?,
        )
    } else {
        None
    };
    if !reading && h.restarting.load(Ordering::Acquire) {
        return Err(Failure(StatusCode::CONFLICT, "instance_busy"));
    }
    let lease = caller.lease.clone();
    req.extensions_mut().insert(caller);
    let response = next.run(req).await;
    if let Some(lease) = lease
        && response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| {
                v.as_bytes().starts_with(b"text/event-stream")
                    || v == "application/vnd.tuka.terminal-stream"
            })
    {
        let (parts, body) = response.into_parts();
        let stream = body
            .into_data_stream()
            .take_until(lease.cancel.cancelled_owned());
        return Ok(Response::from_parts(parts, Body::from_stream(stream)));
    }
    Ok(response)
}
pub(super) async fn authorize(
    State((h, remote)): State<(Arc<Host>, Source)>,
    req: Request,
    next: Next,
) -> Response {
    let origin = req
        .headers()
        .get(header::ORIGIN)
        .filter(|v| v.to_str().is_ok_and(|s| h.remote.allowed(s)))
        .cloned();
    let private = req
        .headers()
        .get("access-control-request-private-network")
        .is_some_and(|v| v == "true");
    let mut response = dispatch(h, req, remote, next)
        .await
        .unwrap_or_else(IntoResponse::into_response);
    let headers = response.headers_mut();
    headers
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("private, no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    if let Some(origin) = origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        headers.append(header::VARY, HeaderValue::from_static("Origin"));
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Authorization, Content-Type, If-None-Match, X-Tuka-User-ID"),
        );
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, POST, PUT, PATCH, DELETE, OPTIONS"),
        );
        headers.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Content-Disposition, ETag"),
        );
        if private {
            headers.insert(
                "access-control-allow-private-network",
                HeaderValue::from_static("true"),
            );
        }
    }
    response
}
