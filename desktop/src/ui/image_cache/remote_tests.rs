use super::*;
use crate::api::client::{ApiClient, connection::image_bytes};
use crate::targets::{Profile, Transport, id};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

async fn request(listener: &TcpListener) -> (TcpStream, reqwest::Url) {
    let (mut socket, _) = listener.accept().await.unwrap();
    let mut data = Vec::new();
    while !data.windows(4).any(|s| s == b"\r\n\r\n") {
        assert!(socket.read_buf(&mut data).await.unwrap() > 0);
    }
    let path = std::str::from_utf8(&data)
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap();
    (
        socket,
        reqwest::Url::parse(&format!("http://localhost{path}")).unwrap(),
    )
}

async fn remote(features: &str) -> (ApiClient, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let profile = Profile {
        id: id(),
        name: "image-test".into(),
        transport: Transport::Direct(format!("http://{}", listener.local_addr().unwrap())),
        background: Default::default(),
        expected: String::new(),
    };
    let server = async {
        let caps = format!(r#"{{"mode":"desktop","features":{features}}}"#);
        for body in [caps.as_str(), "{}"] {
            let (mut socket, _) = request(&listener).await;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
        }
    };
    let (api, ()) = tokio::join!(profile.connect(id()), server);
    (api.unwrap(), listener)
}

#[tokio::test]
async fn cancelling_remote_images_stops_partial_responses() {
    timeout(Duration::from_secs(10), async {
        let (api, listener) = remote(r#"{"imageThumbnailsV2":true}"#).await;
        let uri: SharedUri = api.authenticated_media_url("tuka-media://slow").into();
        let cache = RawBytesCache::new(RAW_URI_BYTES_BUDGET);
        for limit in [Some(960), None] {
            let mut sockets = Vec::new();
            let downloads = futures_util::future::join_all((0..4).map(|_| {
                load_and_decode_resource(
                    Resource::Uri(uri.clone()),
                    Arc::new(gpui::http_client::BlockedHttpClient::new()),
                    SvgRenderer::new(Arc::new(())),
                    Some(cache.clone()),
                    limit,
                )
            }));
            tokio::select! {
                _ = downloads => panic!("incomplete responses must remain pending"),
                _ = async {
                    for _ in 0..4 {
                        let (mut socket, _) = request(&listener).await;
                        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: 10000\r\n\r\npartial").await.unwrap();
                        sockets.push(socket);
                    }
                } => {}
            }
            for mut socket in sockets {
                match socket.read(&mut [0; 1]).await {
                    Ok(0) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => {}
                    other => panic!("expected cancelled HTTP response, got {other:?}"),
                }
            }
        }
        assert_eq!(cache.total_bytes(), 0);
        api.close_remote();
    }).await.expect("remote downloads outlived their callers");
}

async fn respond(listener: &TcpListener, body: &[u8], headers: &str) -> reqwest::Url {
    let (mut socket, url) = request(listener).await;
    let reply = format!(
        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: image/png\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    );
    socket.write_all(reply.as_bytes()).await.unwrap();
    socket.write_all(body).await.unwrap();
    url
}

#[tokio::test]
async fn thumbnail_buckets_preserve_original_urls_and_scope() {
    timeout(Duration::from_secs(10), async {
        let (api, listener) = remote(r#"{"imageThumbnailsV2":true}"#).await;
        api.remote.as_ref().unwrap().workspace.write().unwrap().0 = "session-1".into();
        let target = "https://example.com/img?w=77&sig=a%2Bb%3D";
        let path = "文档/图 + 1.png";
        let media = api.authenticated_media_url("tuka-media://abc");
        let proxy = api.authenticated_image_proxy_url(target);
        let file = api.authenticated_workspace_file_url(path);
        let png = super::tests::encode_solid_png(320, 180, [7, 0, 0, 255]);
        for uri in [&media, &proxy, &file] {
            for (edge, bucket) in [(960, "1024"), (480, "640"), (320, "320")] {
                let (result, url) = tokio::join!(
                    image_bytes(uri, Some(edge)),
                    respond(&listener, &png, "X-Image-Variant: thumbnail\r\n")
                );
                assert!(!result.unwrap().original);
                let query: HashMap<_, _> = url.query_pairs().collect();
                assert_eq!(query["w"], bucket);
                assert_eq!(query["thumbVersion"], "2");
                assert!(!query.contains_key("token"));
                if uri == &file {
                    assert_eq!(query["path"], path);
                    assert_eq!(query["sessionId"], "session-1");
                } else if uri == &proxy {
                    assert_eq!(query["url"], target);
                }
            }
            let (result, url) = tokio::join!(
                api.download_preview_image(uri),
                respond(&listener, &png, "")
            );
            assert_eq!(result.unwrap().bytes, png);
            assert!(
                !url.query_pairs()
                    .any(|(k, _)| k == "w" || k == "thumbVersion")
            );
        }
        api.close_remote();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn inline_never_reads_or_writes_original_cache() {
    timeout(Duration::from_secs(10), async {
        let (api, listener) = remote(r#"{"imageThumbnailsV2":true}"#).await;
        let uri: SharedUri = api.authenticated_media_url("tuka-media://abc").into();
        let cache = RawBytesCache::new(RAW_URI_BYTES_BUDGET);
        let load = |edge| {
            load_and_decode_resource(
                Resource::Uri(uri.clone()),
                Arc::new(gpui::http_client::BlockedHttpClient::new()),
                SvgRenderer::new(Arc::new(())),
                Some(cache.clone()),
                edge,
            )
        };
        let thumb = super::tests::encode_solid_png(320, 180, [7, 0, 0, 255]);
        for marker in ["thumbnail", "unknown", "original"] {
            let header = format!("X-Image-Variant: {marker}\r\n");
            let (result, _) = tokio::join!(load(Some(320)), respond(&listener, &thumb, &header));
            assert_eq!(result.unwrap().is_full_res, marker == "original");
            assert_eq!(cache.total_bytes(), 0);
        }
        let (failed, _) = tokio::join!(load(None), respond(&listener, b"broken", ""));
        assert!(failed.is_err());
        assert_eq!(cache.total_bytes(), 0);
        let original = super::tests::encode_solid_png(640, 360, [7, 0, 0, 255]);
        let (result, url) = tokio::join!(load(None), respond(&listener, &original, ""));
        assert!(url.query().is_none());
        assert!(result.unwrap().is_full_res);
        assert_eq!(cache.total_bytes(), original.len());
        // A second lightbox open must not need a server response.
        assert_eq!(load(None).await.unwrap().natural_dims, (640, 360));
        let (result, _) = tokio::join!(
            load(Some(320)),
            respond(
                &listener,
                &thumb,
                "X-Image-Variant: thumbnail\r\nX-Image-Width: 640\r\nX-Image-Height: 360\r\n"
            )
        );
        let decoded = result.unwrap();
        assert_eq!(decoded.natural_dims, (640, 360));
        assert!(!decoded.is_full_res);
        assert_eq!(render_image_max_edge(&decoded.image), 320);
        assert_eq!(cache.get(&uri).unwrap().as_ref(), original);
        api.close_remote();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn legacy_media_uses_original_and_unmarked_variants_cannot_be_borrowed() {
    timeout(Duration::from_secs(10), async {
        for features in [r#"{"mediaThumbnails":true,"workspaceFiles":true}"#, "{}"] {
            let (api, listener) = remote(features).await;
            let png = super::tests::encode_solid_png(32, 16, [7, 0, 0, 255]);
            for uri in [
                api.authenticated_media_url("tuka-media://abc"),
                api.authenticated_workspace_file_url("file.png"),
                api.authenticated_image_proxy_url("https://example.com/file.png"),
            ] {
                let (image, url) =
                    tokio::join!(image_bytes(&uri, Some(960)), respond(&listener, &png, ""));
                let scaled = features != "{}" && !url.path().contains("/media/");
                assert_eq!(url.query_pairs().any(|(k, _)| k == "w"), scaled);
                assert_eq!(image.unwrap().original, !scaled);
            }
            api.close_remote();
        }
    })
    .await
    .unwrap();
}

#[test]
fn lightbox_budget_is_shared_across_originals_and_rejects_oversized_entries() {
    let cache = RawBytesCache::new(usize::MAX);
    let a: SharedUri = "tuka-image://first/api/chat/media/abc".into();
    let b: SharedUri = "tuka-image://second/api/chat/media/abc".into();
    let mib = 1024 * 1024;
    cache.insert(a.clone(), vec![0; 5 * mib].into());
    cache.insert(b.clone(), vec![0; 8 * mib + 1].into());
    assert_eq!(cache.total_bytes(), 5 * mib);
    assert!(cache.get(&b).is_none());
    cache.insert(b.clone(), vec![1; 4 * mib].into());
    assert_eq!(cache.total_bytes(), 4 * mib);
    assert!(cache.get(&a).is_none());
    assert!(cache.get(&b).is_some());
}
