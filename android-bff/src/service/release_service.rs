use std::sync::Arc;

use async_trait::async_trait;
use axum::http::StatusCode;
use bytes::Bytes;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, AUTHORIZATION, USER_AGENT};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use url::Url;

use crate::app::error::{ApiError, AppResult};
use crate::domain::release::{
    compare_semver, extract_semver, pick_apk_asset, pick_apk_asset_api_url, pick_release_version,
    pick_release_version_code, AppReleaseCheckResult, GithubApiRelease, GithubReleaseAsset,
    ReleaseBinary,
};

#[async_trait]
pub trait ReleaseProvider: Send + Sync {
    async fn check_release(
        &self,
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
                .unwrap_or_else(|_| "arloor".to_string()),
            repo_name: std::env::var("RN_RELEASE_REPO_NAME")
                .unwrap_or_else(|_| "tuka".to_string()),
            tag_prefix: std::env::var("RN_RELEASE_TAG_PREFIX").unwrap_or_else(|_| "v".to_string()),
            target_apk_asset_name: std::env::var("RN_RELEASE_APK_ASSET_NAME")
                .unwrap_or_else(|_| "release.apk".to_string()),
            public_base_url: std::env::var("API_PUB_URL_BASE").ok(),
            github_token,
        }
    }

    fn releases_url(&self) -> String {
        format!(
            "https://api.github.com/repos/{}/{}/releases?per_page=20",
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
}

impl ReleaseService {
    pub fn new(config: ReleaseConfig) -> Self {
        Self {
            client: reqwest::Client::new(),
            config,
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

    async fn fetch_releases(&self) -> AppResult<Vec<GithubApiRelease>> {
        let releases_url = self.config.releases_url();
        info!(
            repo_owner = %self.config.repo_owner,
            repo_name = %self.config.repo_name,
            releases_url = %releases_url,
            has_github_token = self.config.github_token.is_some(),
            "release fetch started"
        );

        let response = self
            .client
            .get(&releases_url)
            .headers(self.build_headers("application/vnd.github+json")?)
            .send()
            .await?;
        let status = response.status();

        if !status.is_success() {
            warn!(
                repo_owner = %self.config.repo_owner,
                repo_name = %self.config.repo_name,
                status = %status,
                "release fetch failed"
            );

            let message = if status == StatusCode::NOT_FOUND {
                "GitHub release repository not found or unauthorized"
            } else {
                "GitHub release request failed"
            };
            return Err(ApiError::upstream_error(message));
        }

        let raw_releases = response
            .json::<Vec<GithubApiRelease>>()
            .await
            .map_err(|e| ApiError::upstream_error(format!("Invalid release response: {e}")))?;

        let total_releases = raw_releases.len();
        let releases: Vec<GithubApiRelease> = raw_releases
            .into_iter()
            .filter(|r| !r.draft.unwrap_or(false) && !r.prerelease.unwrap_or(false))
            .filter(|r| {
                r.tag_name
                    .as_deref()
                    .map(|t| {
                        t.to_lowercase()
                            .starts_with(&self.config.tag_prefix.to_lowercase())
                    })
                    .unwrap_or(false)
            })
            .collect();

        debug!(
            repo_owner = %self.config.repo_owner,
            repo_name = %self.config.repo_name,
            total_releases,
            filtered_releases = releases.len(),
            tag_prefix = %self.config.tag_prefix,
            "release fetch finished"
        );

        Ok(releases)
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
        &'a self,
        releases: &'a [GithubApiRelease],
    ) -> Option<&'a GithubApiRelease> {
        let candidates = releases
            .iter()
            .filter(|r| {
                pick_release_version(r)
                    .and_then(|v| pick_apk_asset(r, &self.config.target_apk_asset_name, &v))
                    .is_some()
            })
            .collect::<Vec<_>>();

        candidates
            .iter()
            .filter_map(|release| pick_release_version_code(release).map(|code| (*release, code)))
            .max_by_key(|(_, code)| *code)
            .map(|(release, _)| release)
            .or_else(|| candidates.first().copied())
            .or_else(|| releases.first())
    }
}

#[async_trait]
impl ReleaseProvider for ReleaseService {
    async fn check_release(
        &self,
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
        let releases = self.fetch_releases().await?;
        let release = self
            .select_release(&releases)
            .ok_or_else(|| ApiError::not_found("No matching release found"))?;
        let latest_version = pick_release_version(release)
            .ok_or_else(|| ApiError::server_error("Release does not contain semantic version"))?;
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
            release_count = releases.len(),
            has_update,
            has_apk_asset = apk_asset.is_some(),
            "release check success"
        );

        Ok(AppReleaseCheckResult {
            current_version: normalized_current,
            current_version_code,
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

        let releases = self.fetch_releases().await?;

        let release = if let Some(tag) = tag {
            releases.iter().find(|r| {
                r.tag_name
                    .as_deref()
                    .map(|value| value.eq_ignore_ascii_case(tag))
                    .unwrap_or(false)
            })
        } else {
            self.select_release(&releases)
        }
        .ok_or_else(|| ApiError::not_found("No matching release found"))?;

        let version = pick_release_version(release).unwrap_or_else(|| "0.0.0".to_string());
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

        let selected = service.select_release(&releases).expect("release");

        assert_eq!(selected.tag_name.as_deref(), Some("v1.0.0+code.120"));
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
        current_version: &str,
        current_version_code: Option<u64>,
        _request_url: &str,
    ) -> AppResult<AppReleaseCheckResult> {
        let mut data = self.check_result.read().await.clone();
        let Some(mut info) = data.take() else {
            return Err(ApiError::not_found("No matching release found"));
        };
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
