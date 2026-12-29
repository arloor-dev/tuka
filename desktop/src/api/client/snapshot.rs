use super::*;
use reqwest::StatusCode;
use std::time::Duration;

impl ApiClient {
    // Only buffered GETs opt in. Streams, probes, cursor recovery and writes have
    // their own semantics and must never be replayed by this helper.
    pub(super) async fn read_body(
        &self,
        path: &str,
        timeout: Option<Duration>,
        mut trace: Option<(&str, &mut SessionHttpTiming)>,
    ) -> Result<(StatusCode, impl AsRef<[u8]> + use<>)> {
        let generation = self.read_generation();
        let mut retried = false;
        loop {
            let mut request = self.request(Method::GET, path).await?;
            if let Some(timeout) = timeout {
                request = request.timeout(timeout);
            }
            if let Some((id, timing)) = trace.as_mut() {
                request = request.header("X-Tuka-Session-Load-ID", *id);
                timing.started_at.get_or_insert_with(Instant::now);
            }
            if self.remote.is_some() {
                anyhow::ensure!(generation == self.read_generation(), "连接已变更，请刷新");
            }
            let mut status = None;
            let result = match request.send().await {
                Ok(response) => {
                    let code = response.status();
                    status = Some(code);
                    response.bytes().await.map(|body| (code, body))
                }
                Err(err) => Err(err),
            };
            if let Some((_, timing)) = trace.as_mut() {
                timing.finished_at = Some(Instant::now());
                timing.status = status.map(|s| s.as_u16());
                timing.response_bytes = result.as_ref().ok().map(|(_, b)| b.len());
            }
            if let Some(remote) = &self.remote {
                let network = result.as_ref().err();
                let transient = status.is_some_and(|s| s.is_server_error())
                    || (status.is_none_or(|s| s.is_success())
                        && network
                            .is_some_and(|e| !e.is_builder() && !connection::certificate_error(e)));
                let again =
                    !retried && transient && self.online() && generation == self.read_generation();
                if transient || network.is_some() {
                    let body_error = status.is_some() && network.is_some();
                    tracing::warn!(target: "tuka::relay",
                        resource = path.trim_start_matches("/api/chat/").split(['/', '?']).next().unwrap_or_default(),
                        request_id = trace.as_ref().map(|(id, _)| *id),
                        ?status, ?generation, retry = again, timeout = network.is_some_and(|e| e.is_timeout()),
                        connect = network.is_some_and(|e| e.is_connect()), body_error, "snapshot read failed");
                }
                if again {
                    retried = true;
                    drop(result);
                    tokio::time::sleep(Duration::from_millis(350)).await;
                    anyhow::ensure!(
                        self.online() && generation == self.read_generation(),
                        "连接已变更，请刷新"
                    );
                    continue;
                }
                if status.is_some_and(|s| s.is_success()) {
                    anyhow::ensure!(generation == self.read_generation(), "连接已变更，请刷新");
                }
                if let Err(err) = &result {
                    return Err(anyhow!(connection::format_probe_transport_error(
                        err,
                        remote.relay.is_some(),
                        matches!(
                            remote.profile.transport,
                            crate::targets::Transport::Ssh { .. }
                        )
                    )));
                }
            }
            return Ok(result?);
        }
    }

    pub(super) async fn read_json<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        timeout: Option<Duration>,
    ) -> Result<T> {
        let (status, body) = self.read_body(path, timeout, None).await?;
        Self::decode_json(status, body.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::targets::{Profile, Transport, id};
    use std::time::Duration;
    use tokio::{
        io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
        net::{TcpListener, TcpStream},
    };

    async fn read(listener: &TcpListener) -> Result<(TcpStream, reqwest::Url)> {
        let mut reader = BufReader::new(listener.accept().await?.0);
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let path = line
            .strip_prefix("GET ")
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        let url = reqwest::Url::parse(&format!("http://localhost{path}"))?;
        let mut traced = false;
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
            traced |= line
                .trim()
                .eq_ignore_ascii_case("X-Tuka-Session-Load-ID: read-test");
        }
        if url.path() == "/api/chat/sessions/traced" {
            assert!(traced);
        }
        Ok((reader.into_inner(), url))
    }

    async fn respond(mut socket: TcpStream, body: Value) -> Result<()> {
        let body = body.to_string();
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
        Ok(())
    }

    async fn remote(listener: &TcpListener) -> Result<ApiClient> {
        let profile = Profile {
            id: id(),
            name: "test".into(),
            transport: Transport::Direct(format!("http://{}", listener.local_addr()?)),
            background: Default::default(),
            expected: String::new(),
        };
        let client = tokio::spawn(async move { profile.connect(id()).await });
        respond(
            read(listener).await?.0,
            json!({"mode":"desktop","features":{}}),
        )
        .await?;
        respond(read(listener).await?.0, json!({})).await?;
        client.await?
    }

    #[tokio::test]
    async fn detail_recovers_truncated_body_without_blocking_another_session() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(6), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let api = remote(&listener).await?;
            let first = api.clone();
            let task = tokio::spawn(async move {
                let mut timing = SessionHttpTiming::default();
                let detail = first.get_session("traced", Some(("read-test", &mut timing))).await?;
                Ok::<_, anyhow::Error>((detail.session.id, timing))
            });
            let (mut socket, initial) = read(&listener).await?;
            assert_eq!(initial.path(), "/api/chat/sessions/traced");
            let body = |id: &str| json!({"session":{"id":id,"title":"t","updatedAt":""},"events":[],"running":false});
            let other = tokio::spawn(async move { api.get_subagent_session("main", "other").await });
            let (second, url) = read(&listener).await?;
            assert_eq!(url.path(), "/api/chat/sessions/main/subagent-sessions/other");
            respond(second, body("other")).await?;
            assert_eq!(other.await??.session.id, "other");
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 99\r\n\r\n{").await?;
            drop(socket);
            let (retry, url) = read(&listener).await?;
            assert_eq!(url, initial);
            respond(retry, body("traced")).await?;
            let (id, timing) = task.await??;
            assert_eq!(id, "traced");
            assert_eq!(timing.status, Some(200));
            assert_eq!(timing.response_bytes, Some(body("traced").to_string().len()));
            assert!(timing.finished_at.unwrap() - timing.started_at.unwrap() >= Duration::from_millis(350));
            Ok::<_, anyhow::Error>(())
        }).await?
    }

    #[tokio::test]
    async fn snapshot_retry_is_bounded_and_does_not_cross_generation() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(6), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let api = remote(&listener).await?;
            let server_api = api.clone();
            let server = tokio::spawn(async move {
                for (index, status) in [503, 503, 403, 200, 503].into_iter().enumerate() {
                    let (mut socket, url) = read(&listener).await?;
                    assert_eq!(url.path(), "/api/chat/sessions/main/side-chats");
                    if index == 4 {
                        server_api.endpoint_epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    socket.write_all(format!("HTTP/1.1 {status} test\r\nConnection: close\r\nContent-Length: 1\r\n\r\n{{").as_bytes()).await?;
                }
                Ok::<_, anyhow::Error>(())
            });
            for expected in ["503", "403", "响应格式错误", "503"] {
                let error = api.list_side_chats("main").await.err().unwrap().to_string();
                assert!(error.contains(expected), "{error}");
            }
            server.await??;
            Ok::<_, anyhow::Error>(())
        }).await?
    }

    #[tokio::test]
    async fn failed_detail_hides_adapter_url_and_does_not_retry_forever() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let api = remote(&listener).await?;
            let server = tokio::spawn(async move {
                for _ in 0..2 {
                    let (socket, url) = read(&listener).await?;
                    assert_eq!(url.path(), "/api/chat/sessions/offline");
                    drop(socket);
                }
                Ok::<_, anyhow::Error>(())
            });
            let err = api.get_session("offline", None).await.err().unwrap();
            assert!(!err.to_string().contains("/api/chat/"));
            assert!(!err.to_string().contains("127.0.0.1"));
            server.await??;
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[tokio::test]
    async fn retries_disconnected_page_and_continues_its_cursor() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let api = remote(&listener).await?;
            let server = tokio::spawn(async move {
                let (socket, initial) = read(&listener).await?;
                drop(socket);
                let (socket, url) = read(&listener).await?;
                assert_eq!(url, initial);
                assert_eq!(url.path(), "/api/chat/sessions");
                assert_eq!(
                    url.query(),
                    Some("unread=true&archived=false&pinned=false&limit=100")
                );
                respond(
                    socket,
                    json!({"sessions":[{"id":"0","title":"t","updatedAt":""}],"nextCursor":"more"}),
                )
                .await?;
                let (socket, url) = read(&listener).await?;
                assert_eq!(url.path(), "/api/chat/sessions");
                assert!(
                    url.query()
                        .unwrap()
                        .contains("unread=true&archived=false&pinned=false&limit=100&cursor=more")
                );
                let page = json!({"sessions":[
                    {"id":"0","title":"t","updatedAt":""},
                    {"id":"new","title":"t","updatedAt":""}
                ]});
                respond(socket, page).await
            });
            let query = SessionListQuery {
                expanded: true,
                unread: true,
                pinned: Some(false),
                ..Default::default()
            };
            let page = api.list_sessions(query).await?;
            let ids = page
                .sessions
                .iter()
                .map(|s| s.id.as_str())
                .collect::<Vec<_>>();
            assert_eq!(ids, ["0", "new"]);
            server.await??;
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[tokio::test]
    async fn overlapping_projects_do_not_share_results_or_cancellation() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let api = ApiClient::new(DaemonEndpoint {
                base_url: format!("http://{}", listener.local_addr()?),
                token: String::new(),
                data_dir: String::new(),
                managed: false,
            });
            let start = |project: &'static str| {
                let api = api.clone();
                crate::http::AbortOnDrop(tokio::spawn(async move {
                    api.list_sessions(SessionListQuery {
                        project: Some(project),
                        ..Default::default()
                    })
                    .await
                }))
            };
            let a = start("p&1");
            let (mut first, u1) = read(&listener).await?;
            let b = start("");
            let (second, u2) = read(&listener).await?;
            assert!(
                u1.query_pairs()
                    .any(|(k, v)| k == "projectId" && v == "p&1")
            );
            assert!(
                u2.query_pairs()
                    .any(|(k, v)| k == "projectId" && v.is_empty())
            );
            drop(a);
            assert_eq!(first.read(&mut [0]).await?, 0);
            respond(
                second,
                json!({"sessions":[{"id":"b","title":"t","updatedAt":""}]}),
            )
            .await?;
            assert_eq!(b.await??.sessions[0].id, "b");
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }
}
