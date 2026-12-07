use anyhow::{Context as _, anyhow};
use futures_util::AsyncReadExt as _;
use gpui::http_client::{
    AsyncBody, HttpClient, RedirectPolicy, Request, RequestTimeout, Response, Url,
    http::{HeaderName, HeaderValue, StatusCode},
};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context as TaskContext, Poll};
use std::time::Duration;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Aborts the underlying Tokio task if the caller drops the bridged GPUI HTTP future.
struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl<T> Future for AbortOnDrop<T> {
    type Output = Result<T, tokio::task::JoinError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

/// Bridges GPUI's `HttpClient` trait onto `reqwest` running on Tuka's Tokio runtime.
///
/// Loopback requests (such as `tukad`'s `/api/chat/media/...` and
/// `/api/chat/image_proxy`) always bypass system HTTP proxies so local proxy/MITM
/// tools cannot hijack or break image loading.
pub struct ReqwestHttpClient {
    rt: tokio::runtime::Handle,
    loopback_client: reqwest::Client,
    default_client: reqwest::Client,
    user_agent: HeaderValue,
}

impl ReqwestHttpClient {
    pub fn new(rt: tokio::runtime::Handle) -> Self {
        let loopback_client = reqwest::Client::builder()
            .no_proxy()
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .expect("build loopback reqwest client");
        let default_client = reqwest::Client::builder()
            .timeout(DEFAULT_TIMEOUT)
            .build()
            .expect("build default reqwest client");
        Self {
            rt,
            loopback_client,
            default_client,
            user_agent: HeaderValue::from_static("TukaDesktop/0.1"),
        }
    }
}

fn is_loopback_uri(uri: &str) -> bool {
    let Ok(parsed) = Url::parse(uri) else {
        return false;
    };
    match parsed.host_str() {
        Some(host) => {
            host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "::1"
                || host == "[::1]"
        }
        None => false,
    }
}

impl HttpClient for ReqwestHttpClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        req: Request<AsyncBody>,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Response<AsyncBody>>> + Send + 'static>> {
        let rt = self.rt.clone();
        let uri = req.uri().to_string();
        let loopback = is_loopback_uri(&uri);
        let base_client = if loopback {
            self.loopback_client.clone()
        } else {
            self.default_client.clone()
        };
        let redirect_policy = req.extensions().get::<RedirectPolicy>().cloned();
        let timeout = req.extensions().get::<RequestTimeout>().map(|t| t.0);

        Box::pin(async move {
            let (parts, mut body) = req.into_parts();
            let mut body_bytes = Vec::new();
            body.read_to_end(&mut body_bytes)
                .await
                .context("read GPUI HTTP request body")?;

            let join = AbortOnDrop(rt.spawn(async move {
                let client = match redirect_policy {
                    Some(RedirectPolicy::NoFollow) => {
                        let mut b = reqwest::Client::builder()
                            .redirect(reqwest::redirect::Policy::none())
                            .timeout(timeout.unwrap_or(DEFAULT_TIMEOUT));
                        if loopback {
                            b = b.no_proxy();
                        }
                        b.build().context("build no-redirect reqwest client")?
                    }
                    Some(RedirectPolicy::FollowLimit(limit)) => {
                        let mut b = reqwest::Client::builder()
                            .redirect(reqwest::redirect::Policy::limited(limit as usize))
                            .timeout(timeout.unwrap_or(DEFAULT_TIMEOUT));
                        if loopback {
                            b = b.no_proxy();
                        }
                        b.build().context("build limited-redirect reqwest client")?
                    }
                    _ => base_client,
                };

                let method = reqwest::Method::from_bytes(parts.method.as_str().as_bytes())
                    .context("parse HTTP method")?;
                let mut builder = client.request(method, &uri);
                if let Some(t) = timeout {
                    builder = builder.timeout(t);
                }
                let mut has_user_header = false;
                for (name, value) in &parts.headers {
                    if name.as_str().eq_ignore_ascii_case("x-tuke-user-id") {
                        has_user_header = true;
                    }
                    builder = builder.header(name.as_str(), value.as_bytes());
                }
                if loopback && !has_user_header {
                    builder = builder.header("X-Tuke-User-ID", "local");
                }
                if !body_bytes.is_empty() {
                    builder = builder.body(body_bytes);
                }

                let resp = builder
                    .send()
                    .await
                    .with_context(|| format!("send HTTP request to {uri}"))?;
                let status = StatusCode::from_u16(resp.status().as_u16())
                    .map_err(|err| anyhow!("invalid HTTP status: {err}"))?;
                let resp_headers = resp.headers().clone();
                let resp_bytes = resp
                    .bytes()
                    .await
                    .with_context(|| format!("read HTTP response body from {uri}"))?;

                let mut out = Response::builder().status(status);
                if let Some(headers_mut) = out.headers_mut() {
                    for (name, value) in &resp_headers {
                        if let (Ok(h_name), Ok(h_val)) = (
                            HeaderName::from_bytes(name.as_str().as_bytes()),
                            HeaderValue::from_bytes(value.as_bytes()),
                        ) {
                            headers_mut.append(h_name, h_val);
                        }
                    }
                }
                out.body(AsyncBody::from_bytes(resp_bytes))
                    .context("construct GPUI HTTP response")
            }));

            join.await.context("join HTTP client task")?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn detects_loopback_hosts() {
        assert!(is_loopback_uri("http://127.0.0.1:51603/api/chat/media/abc"));
        assert!(is_loopback_uri("http://localhost:8080/test"));
        assert!(is_loopback_uri("http://[::1]:8080/test"));
        assert!(!is_loopback_uri("https://example.com/image.png"));
    }

    #[test]
    fn fetches_loopback_image_bytes_via_gpui_http_client() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = ReqwestHttpClient::new(rt.handle().clone());

        let (url, server_task) = rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 2048];
                let n = socket.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = b"\x89PNG\r\n\x1a\nTEST";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(header.as_bytes()).await.unwrap();
                socket.write_all(body).await.unwrap();
                req_str
            });
            (format!("http://{addr}/api/chat/media/deadbeef?token=abc"), task)
        });

        let resp = rt.block_on(async {
            let mut resp = client.get(&url, AsyncBody::empty(), true).await.unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            assert_eq!(
                resp.headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok()),
                Some("image/png")
            );
            let mut body = Vec::new();
            resp.body_mut().read_to_end(&mut body).await.unwrap();
            body
        });

        let received_req = rt.block_on(server_task).unwrap();
        assert_eq!(resp, b"\x89PNG\r\n\x1a\nTEST");
        assert!(
            received_req
                .to_ascii_lowercase()
                .contains("x-tuke-user-id: local"),
            "expected X-Tuke-User-ID header, got: {received_req}"
        );
    }

    #[test]
    fn dropping_http_future_aborts_underlying_request() {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let client = ReqwestHttpClient::new(rt.handle().clone());

        rt.block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
            let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();

            let server = tokio::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = accepted_tx.send(());
                // Wait for client disconnect without sending a response.
                let mut drain = [0u8; 64];
                let n = socket.read(&mut drain).await.unwrap_or(0);
                let _ = closed_tx.send(n == 0);
            });

            let url = format!("http://{addr}/slow-image.png");
            let mut req_fut = client.get(&url, AsyncBody::empty(), true);
            tokio::select! {
                _ = &mut req_fut => panic!("request should not complete without server response"),
                _ = accepted_rx => {}
            }
            drop(req_fut);

            let eof = tokio::time::timeout(Duration::from_secs(2), closed_rx)
                .await
                .expect("dropping GPUI HTTP future should close underlying TCP connection")
                .unwrap();
            assert!(eof, "expected EOF on server socket after abort");
            server.await.unwrap();
        });
    }
}
