use super::*;

impl ApiClient {
    // Only the read-only sidebar endpoints use this retry. Never replay a
    // mutation, a stream, or a request against a new connection generation.
    pub(super) async fn catalog_get<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
    ) -> Result<T> {
        let generation = self.read_generation();
        let mut retry = self.remote.is_some();
        loop {
            let response = self
                .request(Method::GET, path)
                .await?
                .timeout(SESSION_RPC_TIMEOUT)
                .send()
                .await;
            let status = response.as_ref().ok().map(|r| r.status());
            let result = match response {
                Ok(resp) => Self::check_json::<T>(resp, None).await,
                Err(err) => Err(err.into()),
            };
            let err = match result {
                Ok(body) => return Ok(body),
                Err(err) => err,
            };
            let network = err.downcast_ref::<reqwest::Error>();
            let transient = status.is_some_and(|s| s.is_server_error())
                || (status.is_none_or(|s| s.is_success())
                    && network.is_some_and(|e| !e.is_builder()));
            let again = retry && transient && self.online() && generation == self.read_generation();
            if self.remote.is_some() && transient {
                tracing::warn!(target: "tuka::relay", route = path.split('?').next().unwrap_or_default(),
                    ?status, ?generation, retry = again, timeout = network.is_some_and(|e| e.is_timeout()),
                    connect = network.is_some_and(|e| e.is_connect()), "catalog read failed");
            }
            if !again {
                if let Some(err) = network
                    && let Some(remote) = &self.remote
                {
                    if remote.relay.is_some() && !err.is_timeout() && !err.is_connect() {
                        return Err(anyhow!("中继连接中断，请稍后刷新"));
                    }
                    return Err(anyhow!(connection::format_probe_transport_error(
                        err,
                        remote.relay.is_some(),
                        matches!(
                            remote.profile.transport,
                            crate::targets::Transport::Ssh { .. }
                        )
                    )));
                }
                return Err(err);
            }
            retry = false;
            tokio::time::sleep(std::time::Duration::from_millis(350)).await;
            anyhow::ensure!(generation == self.read_generation(), "连接已变更，请刷新");
        }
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
        loop {
            line.clear();
            if reader.read_line(&mut line).await? == 0 || line == "\r\n" {
                break;
            }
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

    #[tokio::test]
    async fn retries_disconnected_page_and_continues_its_cursor() -> Result<()> {
        tokio::time::timeout(Duration::from_secs(8), async {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let profile = Profile {
                id: id(),
                name: "test".into(),
                transport: Transport::Direct(format!("http://{}", listener.local_addr()?)),
                background: Default::default(),
                expected: String::new(),
            };
            let server = tokio::spawn(async move {
                let (socket, _) = read(&listener).await?;
                let caps = json!({"mode":"desktop","features":{}});
                respond(socket, caps).await?;
                let (socket, _) = read(&listener).await?;
                respond(socket, json!({})).await?;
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
            let api = profile.connect(id()).await?;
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
