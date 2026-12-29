use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::http::StatusCode;
use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, USER_AGENT};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use url::Url;

use crate::app::error::{ApiError, AppResult};
use crate::domain::release::{
    android_version, compare_semver, extract_semver, is_android_release_tag, pick_apk_asset,
    pick_apk_asset_api_url, pick_release_version_code, AppReleaseCheckResult, GithubApiRelease,
    GithubReleaseAsset, ReleaseBinary, UpdateChannel,
};

#[async_trait]
pub trait ReleaseProvider: Send + Sync {
    async fn check_release(
        &self,
        channel: UpdateChannel,
        current_version: &str,
        current_version_code: Option<u64>,
        request_url: &str,
    ) -> AppResult<AppReleaseCheckResult>;
    async fn fetch_apk(&self, tag: Option<&str>) -> AppResult<ReleaseBinary>;
}

#[derive(Debug, Clone)]
pub struct ReleaseConfig {
    pub repo_owner: String,
    pub repo_name: String,
    pub tag_prefix: String,
    pub target_apk_asset_name: String,
    pub public_base_url: Option<String>,
    pub github_token: Option<String>,
}

impl ReleaseConfig {
    pub fn from_env() -> Self {
        let github_token = std::env::var("GITHUB_RELEASES_PAT")
            .ok()
            .or_else(|| std::env::var("GITHUB_TOKEN").ok())
            .or_else(|| std::env::var("GH_TOKEN").ok());

        Self {
            repo_owner: std::env::var("RN_RELEASE_REPO_OWNER")
                .unwrap_or_else(|_| "arloor-dev".to_string()),
            repo_name: std::env::var("RN_RELEASE_REPO_NAME").unwrap_or_else(|_| "tuka".to_string()),
            tag_prefix: std::env::var("RN_RELEASE_TAG_PREFIX").unwrap_or_else(|_| "v".to_string()),
            target_apk_asset_name: std::env::var("RN_RELEASE_APK_ASSET_NAME")
                .unwrap_or_else(|_| "release.apk".to_string()),
            public_base_url: std::env::var("API_PUB_URL_BASE").ok(),
            github_token,
        }
    }

    fn releases_url(&self) -> String {
        format!(
            "https://api.github.com/repos/{}/{}/releases",
            self.repo_owner, self.repo_name
        )
    }

    fn release_page_url(&self) -> String {
        format!(
            "https://github.com/{}/{}/releases",
            self.repo_owner, self.repo_name
        )
    }
}

#[derive(Clone)]
pub struct ReleaseService {
    client: reqwest::Client,
    config: ReleaseConfig,
    releases_url: String,
    cache: Arc<RwLock<Option<ReleaseCache>>>,
}

struct ReleaseCache {
    fetched_at: Instant,
    releases: Vec<GithubApiRelease>,
}

impl ReleaseService {
    pub fn new(config: ReleaseConfig) -> Self {
        Self {
            client: reqwest::Client::new(),
            releases_url: config.releases_url(),
            config,
            cache: Default::default(),
        }
    }

    fn build_headers(&self, accept: &'static str) -> AppResult<HeaderMap> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static(accept));
        headers.insert(
            USER_AGENT,
            HeaderValue::from_static("android-bff-release-proxy"),
        );
        if let Some(token) = self.config.github_token.as_ref() {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|e| ApiError::server_error(format!("Invalid token header: {e}")))?;
            headers.insert(AUTHORIZATION, value);
        }
        Ok(headers)
    }

    fn build_download_headers(&self) -> AppResult<HeaderMap> {
        let mut headers = self.build_headers("application/octet-stream")?;
        if let Some(token) = self.config.github_token.as_ref() {
            let value = HeaderValue::from_str(&format!("token {token}"))
                .map_err(|e| ApiError::server_error(format!("Invalid token header: {e}")))?;
            headers.insert(AUTHORIZATION, value);
        }
        Ok(headers)
    }

    async fn github_release_json<T: serde::de::DeserializeOwned>(&self, url: &str) -> AppResult<T> {
        let response = self
            .client
            .get(url)
            .headers(self.build_headers("application/vnd.github+json")?)
            .timeout(Duration::from_secs(20))
            .send()
            .await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Err(ApiError::not_found("Release not found"));
        }
        if !response.status().is_success() {
            return Err(ApiError::upstream_error("GitHub release request failed"));
        }
        response
            .json()
            .await
            .map_err(|e| ApiError::upstream_error(format!("Invalid release response: {e}")))
    }

    // Cache candidates, never a channel-specific decision or the caller's hasUpdate result.
    async fn latest(&self, channel: UpdateChannel) -> AppResult<GithubApiRelease> {
        let missing = || ApiError::not_found("No matching release found");
        if let Some(cache) = self
            .cache
            .read()
            .await
            .as_ref()
            .filter(|c| c.fetched_at.elapsed() < Duration::from_secs(60))
        {
            return self
                .select_release(&cache.releases, channel)
                .cloned()
                .ok_or_else(missing);
        }
        let fetched_at = Instant::now();
        let mut releases = Vec::new();
        for page in 1.. {
            let url = format!("{}?per_page=100&page={page}", self.releases_url);
            let batch: Vec<GithubApiRelease> = self.github_release_json(&url).await?;
            let last = batch.len() < 100;
            let mut has_stable = false;
            for release in batch {
                if let Some((kind, _)) = self.candidate(&release) {
                    has_stable |= kind == UpdateChannel::Stable;
                    releases.push(release);
                }
            }
            // Codes increase across both channels. Once a Stable APK is present both
            // channels have a candidate; an Alpha-only page must not hide Stable.
            if last || has_stable {
                break;
            }
        }
        let selected = self.select_release(&releases, channel).cloned();
        let mut cache = self.cache.write().await;
        if cache.as_ref().is_none_or(|c| c.fetched_at < fetched_at) {
            *cache = Some(ReleaseCache {
                fetched_at,
                releases,
            });
        }
        selected.ok_or_else(missing)
    }

    fn candidate(&self, release: &GithubApiRelease) -> Option<(UpdateChannel, u64)> {
        let version = android_version(release.tag_name.as_deref()?, &self.config.tag_prefix)?;
        let channel = UpdateChannel::from_version(&version)?;
        if release.draft != Some(false)
            || release.prerelease != Some(channel == UpdateChannel::Alpha)
        {
            return None;
        }
        pick_apk_asset_api_url(release, &self.config.target_apk_asset_name, &version)?;
        Some((channel, pick_release_version_code(release)?))
    }

    fn resolve_public_base_url(&self, request_url: &str) -> AppResult<Url> {
        if let Some(base) = self.config.public_base_url.as_deref() {
            return Url::parse(base)
                .map_err(|e| ApiError::server_error(format!("Invalid public base url: {e}")));
        }
        Url::parse(request_url)
            .map_err(|e| ApiError::server_error(format!("Invalid request url: {e}")))
    }

    fn select_release<'a>(
        &self,
        releases: &'a [GithubApiRelease],
        channel: UpdateChannel,
    ) -> Option<&'a GithubApiRelease> {
        releases
            .iter()
            .filter_map(|r| {
                let (kind, code) = self.candidate(r)?;
                (channel == UpdateChannel::Alpha || kind == UpdateChannel::Stable)
                    .then_some((r, code))
            })
            .max_by_key(|(_, code)| *code)
            .map(|(r, _)| r)
    }
}

#[async_trait]
impl ReleaseProvider for ReleaseService {
    async fn check_release(
        &self,
        channel: UpdateChannel,
        current_version: &str,
        current_version_code: Option<u64>,
        request_url: &str,
    ) -> AppResult<AppReleaseCheckResult> {
        info!(
            current_version,
            current_version_code, request_url, "release check started"
        );

        let normalized_current =
            extract_semver(current_version).unwrap_or_else(|| "0.0.0".to_string());
        let release = &self.latest(channel).await?;
        let latest_version = android_version(
            release.tag_name.as_deref().unwrap_or_default(),
            &self.config.tag_prefix,
        )
        .ok_or_else(|| ApiError::server_error("Invalid Android release"))?;
        let latest_channel = UpdateChannel::from_version(&latest_version)
            .ok_or_else(|| ApiError::server_error("Invalid Android channel"))?;
        let latest_version_code = pick_release_version_code(release);

        let has_update = match (latest_version_code, current_version_code) {
            (Some(latest), Some(current)) => latest > current,
            _ => compare_semver(&latest_version, &normalized_current).is_gt(),
        };
        let mut apk_asset =
            pick_apk_asset(release, &self.config.target_apk_asset_name, &latest_version);

        if let Some(asset) = apk_asset.as_mut() {
            let mut download_url = self.resolve_public_base_url(request_url)?;
            let base_path = download_url.path().trim_end_matches('/').to_string();
            download_url.set_path(&format!("{base_path}/api/mobile/app-release-apk"));
            download_url.set_query(None);
            download_url.query_pairs_mut().append_pair(
                "tag",
                release
                    .tag_name
                    .as_deref()
                    .unwrap_or(&format!("{}{}", self.config.tag_prefix, latest_version)),
            );
            asset.browser_download_url = download_url.to_string();
            debug!(
                asset_name = %asset.name,
                apk_download_url = %asset.browser_download_url,
                "release check apk asset resolved"
            );
        }

        info!(
            current_version = %normalized_current,
            current_version_code,
            latest_version,
            latest_version_code,
            latest_tag_name = %release.tag_name.clone().unwrap_or_default(),
            ?channel,
            has_update,
            has_apk_asset = apk_asset.is_some(),
            "release check success"
        );

        Ok(AppReleaseCheckResult {
            current_version: normalized_current,
            current_version_code,
            latest_channel,
            latest_version: latest_version.clone(),
            latest_version_code,
            latest_tag_name: release
                .tag_name
                .clone()
                .unwrap_or_else(|| format!("{}{}", self.config.tag_prefix, latest_version)),
            release_name: release
                .name
                .clone()
                .unwrap_or_else(|| format!("{}{}", self.config.tag_prefix, latest_version)),
            release_page_url: release
                .html_url
                .clone()
                .unwrap_or_else(|| self.config.release_page_url()),
            published_at: release.published_at.clone(),
            body: release.body.clone().unwrap_or_default(),
            has_update,
            apk_asset,
        })
    }

    async fn fetch_apk(&self, tag: Option<&str>) -> AppResult<ReleaseBinary> {
        info!(
            requested_tag = tag.unwrap_or("<latest>"),
            "apk fetch started"
        );

        let release = &if let Some(tag) = tag {
            if !is_android_release_tag(tag, &self.config.tag_prefix) {
                return Err(ApiError::not_found("Invalid Android tag"));
            }
            let mut url = Url::parse(&self.releases_url)
                .map_err(|_| ApiError::server_error("Invalid releases URL"))?;
            url.path_segments_mut().unwrap().extend(["tags", tag]);
            let item: GithubApiRelease = self.github_release_json(url.as_str()).await?;
            if item.tag_name.as_deref() != Some(tag) || self.candidate(&item).is_none() {
                return Err(ApiError::not_found("No matching release found"));
            }
            item
        } else {
            self.latest(UpdateChannel::Stable).await?
        };
        let version = android_version(
            release.tag_name.as_deref().unwrap_or_default(),
            &self.config.tag_prefix,
        )
        .ok_or_else(|| ApiError::not_found("Invalid Android release"))?;
        let asset: GithubReleaseAsset =
            pick_apk_asset(release, &self.config.target_apk_asset_name, &version)
                .ok_or_else(|| ApiError::not_found("APK asset not found"))?;
        let asset_api_url =
            pick_apk_asset_api_url(release, &self.config.target_apk_asset_name, &version)
                .ok_or_else(|| ApiError::upstream_error("APK asset API url not found"))?;

        let response = self
            .client
            .get(&asset_api_url)
            .headers(self.build_download_headers()?)
            .send()
            .await?;
        let status = response.status();

        if !status.is_success() {
            warn!(
                requested_tag = tag.unwrap_or("<latest>"),
                selected_tag = %release.tag_name.clone().unwrap_or_default(),
                asset_name = %asset.name,
                status = %status,
                "apk fetch download failed"
            );
            return Err(ApiError::upstream_error(format!(
                "APK download failed ({})",
                status
            )));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/vnd.android.package-archive")
            .to_string();

        let bytes = response
            .bytes()
            .await
            .map_err(|e| ApiError::upstream_error(format!("APK stream read failed: {e}")))?;

        info!(
            requested_tag = tag.unwrap_or("<latest>"),
            selected_tag = %release.tag_name.clone().unwrap_or_default(),
            asset_name = %asset.name,
            content_type = %content_type,
            bytes_len = bytes.len(),
            "apk fetch success"
        );

        Ok(ReleaseBinary {
            filename: asset.name,
            content_type,
            bytes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::release::GithubApiReleaseAsset;

    fn release(tag: &str) -> GithubApiRelease {
        GithubApiRelease {
            tag_name: Some(tag.to_string()),
            name: Some(tag.to_string()),
            html_url: None,
            body: None,
            published_at: None,
            draft: Some(false),
            prerelease: Some(false),
            assets: Some(vec![GithubApiReleaseAsset {
                url: Some("https://api.example/release.apk".to_string()),
                name: Some("release.apk".to_string()),
                browser_download_url: Some("https://example/release.apk".to_string()),
                size: Some(1),
                content_type: Some("application/vnd.android.package-archive".to_string()),
            }]),
        }
    }

    #[test]
    fn release_selection_prefers_highest_version_code() {
        let service = ReleaseService::new(ReleaseConfig {
            repo_owner: "owner".to_string(),
            repo_name: "repo".to_string(),
            tag_prefix: "v".to_string(),
            target_apk_asset_name: "release.apk".to_string(),
            public_base_url: None,
            github_token: None,
        });
        let releases = vec![
            release("v9.9.9+code.110"),
            release("v1.0.0+code.120"),
            release("v10.0.0"),
        ];

        let selected = service
            .select_release(&releases, UpdateChannel::Stable)
            .expect("release");

        assert_eq!(selected.tag_name.as_deref(), Some("v1.0.0+code.120"));
    }
    #[tokio::test]
    async fn paged_check_and_tag_pinned_apk_download() {
        use axum::{routing::get, Json, Router};
        use serde_json::json;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let item = |tag: &str, alpha: bool, asset: &str| {
            json!({
                "tag_name": tag, "draft": false, "prerelease": alpha,
                "assets": [{"name":"release.apk", "url":format!("{base}/{asset}"),
                             "browser_download_url":format!("{base}/{asset}")}]
            })
        };
        let tag = "v0.1.57-alpha.1+android.code.259";
        let pinned = item(tag, true, "alpha");
        let latest = item("v0.1.57-alpha.2+android.code.260", true, "alpha");
        let stable = item("v0.1.56+android.code.258", false, "stable");
        let app = Router::new()
            .route(
                "/releases",
                get(move |uri: axum::http::Uri| async move {
                    match uri.query() {
                        Some("per_page=100&page=1") => Json(vec![latest; 100]),
                        Some("per_page=100&page=2") => Json(vec![stable]),
                        _ => Json(vec![]),
                    }
                }),
            )
            .route(
                "/releases/tags/:tag",
                get(
                    move |axum::extract::Path(requested): axum::extract::Path<String>| async move {
                        assert_eq!(requested, tag);
                        Json(pinned)
                    },
                ),
            )
            .route("/alpha", get(|| async { "alpha-apk" }))
            .route("/stable", get(|| async { "stable-apk" }));
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut service = ReleaseService::new(ReleaseConfig {
            repo_owner: "owner".into(),
            repo_name: "repo".into(),
            tag_prefix: "v".into(),
            target_apk_asset_name: "release.apk".into(),
            public_base_url: None,
            github_token: None,
        });
        service.releases_url = format!("{base}/releases");
        let result = service
            .check_release(UpdateChannel::Stable, "0.1.55", Some(257), &base)
            .await
            .unwrap();
        assert_eq!(result.latest_version_code, Some(258));
        assert_eq!(service.fetch_apk(None).await.unwrap().bytes, "stable-apk");
        assert_eq!(
            service.fetch_apk(Some(tag)).await.unwrap().bytes,
            "alpha-apk"
        );
        assert!(service.fetch_apk(Some("v0.1.57+windows")).await.is_err());
        server.abort();
    }

    #[tokio::test]
    async fn channels_share_candidates_not_results() {
        let service = ReleaseService::new(ReleaseConfig {
            repo_owner: "owner".into(),
            repo_name: "repo".into(),
            tag_prefix: "v".into(),
            target_apk_asset_name: "release.apk".into(),
            public_base_url: None,
            github_token: None,
        });
        let mut alpha = release("v0.1.57-alpha.10+android.code.260");
        alpha.prerelease = Some(true);
        let mut beta = release("v0.1.57-beta.1+android.code.261");
        beta.prerelease = Some(true);
        let mut draft = release("v0.1.57+android.code.263");
        draft.draft = Some(true);
        let mut missing = release("v0.1.58+android.code.264");
        missing.assets = None;
        let mut mismatched = release("v0.1.59+android.code.265");
        mismatched.prerelease = Some(true);
        let releases = vec![
            alpha,
            beta,
            draft,
            missing,
            mismatched,
            release("v0.1.57-alpha.12+android.code.262"),
            release("v0.1.56+android.code.258"),
        ];
        *service.cache.write().await = Some(ReleaseCache {
            fetched_at: Instant::now(),
            releases,
        });
        let url = "https://example.org";
        let (stable, alpha) = tokio::join!(
            service.check_release(UpdateChannel::Stable, "0.1.57-alpha.2", Some(259), url),
            service.check_release(UpdateChannel::Alpha, "0.1.57-alpha.2", Some(259), url)
        );
        let (stable, alpha) = (stable.unwrap(), alpha.unwrap());
        assert!(!stable.has_update);
        assert_eq!(stable.latest_version_code, Some(258));
        assert!(alpha.has_update);
        assert_eq!(alpha.latest_version, "0.1.57-alpha.10");
        assert_eq!(alpha.latest_channel, UpdateChannel::Alpha);
        assert!(alpha
            .apk_asset
            .unwrap()
            .browser_download_url
            .ends_with("?tag=v0.1.57-alpha.10%2Bandroid.code.260"));
        service
            .cache
            .write()
            .await
            .as_mut()
            .unwrap()
            .releases
            .push(release("v0.1.57+android.code.270"));
        let promoted = service
            .check_release(UpdateChannel::Alpha, "0.1.57-alpha.10", None, url)
            .await
            .unwrap();
        assert!(promoted.has_update);
        assert_eq!(promoted.latest_channel, UpdateChannel::Stable);
    }
}

#[derive(Clone)]
pub struct MockReleaseProvider {
    check_result: Arc<RwLock<Option<AppReleaseCheckResult>>>,
    binary_result: Arc<RwLock<Option<ReleaseBinary>>>,
}

impl MockReleaseProvider {
    pub fn new_default() -> Self {
        Self {
            check_result: Arc::new(RwLock::new(Some(AppReleaseCheckResult {
                current_version: "1.0.0".to_string(),
                current_version_code: Some(100),
                latest_channel: UpdateChannel::Stable,
                latest_version: "1.1.0".to_string(),
                latest_version_code: Some(110),
                latest_tag_name: "v1.1.0+code.110".to_string(),
                release_name: "v1.1.0".to_string(),
                release_page_url: "https://github.com/arloor/tuka/releases".to_string(),
                published_at: Some("2026-01-01T00:00:00Z".to_string()),
                body: "mock release".to_string(),
                has_update: true,
                apk_asset: Some(GithubReleaseAsset {
                    name: "release.apk".to_string(),
                    browser_download_url:
                        "http://localhost/api/mobile/app-release-apk?tag=v1.1.0%2Bcode.110"
                            .to_string(),
                    size: 10,
                    content_type: Some("application/vnd.android.package-archive".to_string()),
                }),
            }))),
            binary_result: Arc::new(RwLock::new(Some(ReleaseBinary {
                filename: "release.apk".to_string(),
                content_type: "application/vnd.android.package-archive".to_string(),
                bytes: Bytes::from_static(b"APK"),
            }))),
        }
    }

    pub async fn set_check_result(&self, value: Option<AppReleaseCheckResult>) {
        *self.check_result.write().await = value;
    }

    pub async fn set_binary_result(&self, value: Option<ReleaseBinary>) {
        *self.binary_result.write().await = value;
    }
}

#[async_trait]
impl ReleaseProvider for MockReleaseProvider {
    async fn check_release(
        &self,
        channel: UpdateChannel,
        current_version: &str,
        current_version_code: Option<u64>,
        _request_url: &str,
    ) -> AppResult<AppReleaseCheckResult> {
        let mut data = self.check_result.read().await.clone();
        let Some(mut info) = data.take() else {
            return Err(ApiError::not_found("No matching release found"));
        };
        if channel == UpdateChannel::Stable && info.latest_channel == UpdateChannel::Alpha {
            return Err(ApiError::not_found("No matching release found"));
        }
        info.current_version =
            extract_semver(current_version).unwrap_or_else(|| current_version.to_string());
        info.current_version_code = current_version_code;
        info.has_update = match (info.latest_version_code, current_version_code) {
            (Some(latest), Some(current)) => latest > current,
            _ => compare_semver(&info.latest_version, &info.current_version).is_gt(),
        };
        Ok(info)
    }

    async fn fetch_apk(&self, _tag: Option<&str>) -> AppResult<ReleaseBinary> {
        self.binary_result
            .read()
            .await
            .clone()
            .ok_or_else(|| ApiError::not_found("APK asset not found"))
    }
}
